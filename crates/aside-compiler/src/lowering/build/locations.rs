//! Prepared positions keep receiver values live until the final read/write.
use super::*;

#[derive(Clone, Copy)]
enum PreparedLocation {
    Name {
        symbol: h::SymbolId,
        node: h::NodeId,
    },
    Index {
        object: bc::Reg,
        key: bc::Reg,
        node: h::NodeId,
    },
    Member {
        object: bc::Reg,
        symbol: bc::SymbolId,
        node: h::NodeId,
    },
}

impl FunctionBuilder<'_, '_> {
    // Only borrow a local when the next operation consumes the value. A call
    // or another expression can change a mutable local before the next read.
    pub(super) fn local_operand(&mut self, n: h::NodeId) -> Result<Option<bc::Reg>, Box<Error>> {
        if self.l.m.hir().node(n).kind == H::Name
            && let Some(symbol) = self.l.m.facts()[n.0 as usize].symbol
            && let Some(id) = self.local(symbol)?
            && let bc::BindingStorage::Value(reg) = self.def.bindings[id.index()].storage
        {
            return Ok(Some(reg));
        }
        Ok(None)
    }
    pub(super) fn operand(
        &mut self,
        n: h::NodeId,
        depth: usize,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        if let Some(reg) = self.local_operand(n)? {
            self.expression_depth(n, depth)?;
            return Ok(Some(reg));
        }
        self.value(n, depth)
    }
    // Look through a straight arithmetic chain. A block, call, or other
    // expression can change the left operand before it is consumed.
    pub(super) fn plain_operand(&mut self, mut n: h::NodeId) -> Result<bool, Box<Error>> {
        let hir = self.l.m.hir();
        loop {
            let node = hir.node(n);
            self.l.b.work(1)?;
            match (node.kind, node.form) {
                (H::Group, Form::Single { child }) => n = child,
                (H::Binary, Form::Binary { left, right, .. })
                    if hir.node(right).kind == H::Literal =>
                {
                    n = left
                }
                (H::Literal, _) => return Ok(true),
                _ => return Ok(self.local_operand(n)?.is_some()),
            }
        }
    }
    /// True when evaluating `n` cannot fault and has no observable side effects,
    /// allowing a direct `CallTarget::Member` call to defer member resolution
    /// until after argument evaluation while preserving exact source order.
    pub(super) fn pure_method_arg(&mut self, mut n: h::NodeId) -> Result<bool, Box<Error>> {
        let hir = self.l.m.hir();
        loop {
            let node = hir.node(n);
            self.l.b.work(1)?;
            match (node.kind, node.form) {
                (H::Group, Form::Single { child }) => n = child,
                (H::Literal, _) => return Ok(true),
                _ => return Ok(self.local_operand(n)?.is_some()),
            }
        }
    }

    pub(super) fn record_member_type_check(&self, node: h::NodeId) -> bool {
        self.record_member_type(node).is_some()
    }

    pub(super) fn read_member(
        &mut self,
        out: bc::Reg,
        receiver: bc::Reg,
        name: bc::SymbolId,
        node: h::NodeId,
    ) -> Result<(), Box<Error>> {
        if let Some(literal) = self.literal_field(node)? {
            self.constant_to(literal, node, Demand::Into(out))?;
            return Ok(());
        }
        if let Some((ty, optional)) = self.record_member_type(node) {
            let key = self.l.b.string(&self.l.package.symbols[name.index()])?;
            let key = self.constant(bc::Const::Utf8(key.into()), node)?;
            if optional {
                self.op(
                    bc::Opcode::PatternField,
                    key.operand(),
                    receiver.operand(),
                    out.operand(),
                    node,
                )?;
                if self.l.m.types()[ty.0 as usize] != h::Type::Any {
                    let present = self.block()?;
                    let join = self.block()?;
                    self.terminate(
                        Terminator::BranchBool {
                            value: key,
                            yes: present,
                            no: join,
                        },
                        node,
                    )?;
                    self.release(key);
                    self.start(present)?;
                    self.check_member_value(out, ty, node)?;
                    self.terminate(Terminator::Jump(join), node)?;
                    self.start(join)?;
                } else {
                    self.release(key);
                }
                Ok(())
            } else {
                self.op(
                    bc::Opcode::IndexGet,
                    out.operand(),
                    receiver.operand(),
                    key.operand(),
                    node,
                )?;
                self.release(key);
                self.check_member_value(out, ty, node)
            }
        } else {
            self.op(
                bc::Opcode::GetFieldIC,
                out.operand(),
                receiver.operand(),
                name.0,
                node,
            )
        }
    }

    fn record_member_type(&self, node: h::NodeId) -> Option<(h::TypeId, bool)> {
        let m = self.l.m;
        if m.facts()[node.0 as usize].checks.0 & h::RuntimeChecks::RECORD_FIELD == 0 {
            return None;
        }
        let Form::Member { object, key, .. } = m.hir().node(node).form else {
            unreachable!("bound record field");
        };
        let fields = h::record_fields(m.types(), m.facts()[object.0 as usize].ty)?;
        let name = key.name?;
        fields
            .binary_search_by_key(&name, |&(key, _)| key)
            .ok()
            .map(|i| h::field_contract(m.types(), fields[i].1))
    }

    fn check_member_value(
        &mut self,
        value: bc::Reg,
        ty: h::TypeId,
        node: h::NodeId,
    ) -> Result<(), Box<Error>> {
        if self.l.m.types()[ty.0 as usize] != h::Type::Any {
            let ty = self.l.ty(ty, 0)?;
            self.op(bc::Opcode::CheckType, value.operand(), ty.0, 0, node)?;
        }
        Ok(())
    }
    pub(super) fn value_of(
        &mut self,
        node: h::NodeId,
        arguments: Option<h::NodeId>,
        children: Option<h::NodeId>,
        depth: usize,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        let argument = arguments.and_then(|arguments| {
            let mut arguments = self.l.m.hir().children(arguments);
            let argument = arguments.next()?;
            (arguments.next().is_none()).then_some(argument)
        });
        let Some(Form::Argument { value, .. }) = argument
            .map(|id| self.l.m.hir().node(id).form)
            .filter(|_| children.is_none())
        else {
            return Err(self
                .l
                .b
                .error(ErrorKind::Unsupported, "value_of requires one value"));
        };
        let Some(value) = self.value(value, depth + 1)? else {
            return Ok(None);
        };
        let out = self.temp()?;
        self.op(bc::Opcode::Move, out.operand(), value.operand(), 0, node)?;
        let check = self.temp()?;
        let binding = self.l.builtin(bc::BuiltinType::PropertyRef)?;
        self.op(
            bc::Opcode::Is,
            check.operand(),
            value.operand(),
            binding.0,
            node,
        )?;
        let read = self.block()?;
        let join = self.block()?;
        self.terminate(
            Terminator::BranchBool {
                value: check,
                yes: read,
                no: join,
            },
            node,
        )?;
        self.release(check);
        self.start(read)?;
        let name = self.l.name("value")?;
        self.op(
            bc::Opcode::GetFieldIC,
            out.operand(),
            value.operand(),
            name.0,
            node,
        )?;
        self.terminate(Terminator::Jump(join), node)?;
        self.start(join)?;
        self.release(value);
        Ok(Some(out))
    }

    pub(super) fn property_reference(
        &mut self,
        node: h::NodeId,
        arguments: Option<h::NodeId>,
        children: Option<h::NodeId>,
        depth: usize,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        let hir = self.l.m.hir();
        let mut args = arguments.into_iter().flat_map(|a| hir.children(a));
        let argument = args.next();
        let value = match argument.map(|a| self.l.m.hir().node(a).form) {
            Some(Form::Argument { name: None, value }) if children.is_none() => value,
            _ => {
                return Err(self.l.b.error(
                    ErrorKind::Unsupported,
                    "bind requires one positional property location",
                ));
            }
        };
        let Some(location) = self.prepare_location(value, depth + 1)? else {
            return Ok(None);
        };
        let (object, key) = match location {
            PreparedLocation::Index { object, key, .. } => (object, key),
            PreparedLocation::Member { object, symbol, .. } => {
                let name = self.l.package.symbols[symbol.index()].clone();
                (object, self.constant(bc::Const::Utf8(name.into()), node)?)
            }
            PreparedLocation::Name { .. } => {
                return Err(self
                    .l
                    .b
                    .error(ErrorKind::Unsupported, "bind requires a property location"));
            }
        };
        let mut scale = None;
        let mut offset = None;
        for argument in args {
            let Form::Argument {
                name: Some(name),
                value,
            } = hir.node(argument).form
            else {
                return Err(self
                    .l
                    .b
                    .error(ErrorKind::Unsupported, "expected named bind coefficient"));
            };
            let Some(input) = self.value(value, depth + 1)? else {
                return Ok(None);
            };
            match hir.name(name.name.expect("argument name")) {
                "scale" => scale = Some(input),
                "offset" => offset = Some(input),
                _ => {
                    return Err(self
                        .l
                        .b
                        .error(ErrorKind::Unsupported, "unknown bind coefficient"));
                }
            }
        }
        let coefficients = if scale.is_none() && offset.is_none() {
            None
        } else {
            let scale = match scale {
                Some(reg) => reg,
                None => self.constant(bc::Const::Int(1), node)?,
            };
            let offset = match offset {
                Some(reg) => reg,
                None => self.constant(bc::Const::Int(0), node)?,
            };
            Some((scale, offset))
        };
        let descriptor_id = self.descriptor(match coefficients {
            Some((scale, offset)) => bc::Descriptor::NumericProperty { key, scale, offset },
            None => bc::Descriptor::Property {
                key,
                writable: true,
            },
        })?;
        let out = self.temp()?;
        self.op(
            bc::Opcode::PropertyRef,
            out.operand(),
            object.operand(),
            descriptor_id.0,
            node,
        )?;
        if let Some((scale, offset)) = coefficients {
            self.release(scale);
            self.release(offset);
        }
        self.release(object);
        self.release(key);
        Ok(Some(out))
    }

    fn prepare_location(
        &mut self,
        mut n: h::NodeId,
        mut depth: usize,
    ) -> Result<Option<PreparedLocation>, Box<Error>> {
        loop {
            self.l.b.span = self.span(n);
            self.l.b.work(1)?;
            if depth >= self.l.b.limits.max_depth {
                return Err(self
                    .l
                    .b
                    .error(ErrorKind::Limit, "location lowering depth exceeded"));
            }
            match (self.l.m.hir().node(n).kind, self.l.m.hir().node(n).form) {
                (H::Group, Form::Single { child }) => {
                    n = child;
                    depth += 1;
                }
                (H::Name, _) => {
                    let symbol = self.l.m.facts()[n.0 as usize].symbol.ok_or_else(|| {
                        self.l
                            .b
                            .error(ErrorKind::InvalidIr, "assignment target identity")
                    })?;
                    return Ok(Some(PreparedLocation::Name { symbol, node: n }));
                }
                (
                    H::Index,
                    Form::Index {
                        object,
                        index,
                        optional: false,
                        chain: false,
                    },
                ) => {
                    let Some(object) = self.value(object, depth + 1)? else {
                        return Ok(None);
                    };
                    let Some(key) = self.value(index, depth + 1)? else {
                        self.release(object);
                        return Ok(None);
                    };
                    return Ok(Some(PreparedLocation::Index {
                        object,
                        key,
                        node: n,
                    }));
                }
                (H::Index, _) => {
                    return Err(self.l.b.error(
                        ErrorKind::Unsupported,
                        "optional chain assignment target is unsupported",
                    ));
                }
                (
                    H::Member,
                    Form::Member {
                        object,
                        key,
                        optional: false,
                        chain: false,
                    },
                ) => {
                    let symbol =
                        self.l.name(self.l.m.hir().name(key.name.ok_or_else(|| {
                            self.l.b.error(ErrorKind::InvalidIr, "member name identity")
                        })?))?;
                    let Some(object) = self.value(object, depth + 1)? else {
                        return Ok(None);
                    };
                    // Capture the object value and name, never a slot or setter.
                    return Ok(Some(PreparedLocation::Member {
                        object,
                        symbol,
                        node: n,
                    }));
                }
                (H::Member, _) => {
                    return Err(self.l.b.error(
                        ErrorKind::Unsupported,
                        "optional chain assignment target is unsupported",
                    ));
                }
                _ => {
                    return Err(self.l.b.error(
                        ErrorKind::Unsupported,
                        "destructuring assignment is not supported; assign to each target separately",
                    ));
                }
            }
        }
    }
    fn read_location(&mut self, location: PreparedLocation) -> Result<bc::Reg, Box<Error>> {
        match location {
            PreparedLocation::Name { symbol, node } => {
                self.l.b.span = self.span(node);
                self.read(symbol, node, Demand::Value)
            }
            PreparedLocation::Index { object, key, node } => {
                self.l.b.span = self.span(node);
                let out = self.temp()?;
                self.op(
                    bc::Opcode::IndexGet,
                    out.operand(),
                    object.operand(),
                    key.operand(),
                    node,
                )?;
                Ok(out)
            }
            PreparedLocation::Member {
                object,
                symbol,
                node,
            } => {
                self.l.b.span = self.span(node);
                let out = self.temp()?;
                // B01 binds class methods only; callable values are not rewritten.
                self.read_member(out, object, symbol, node)?;
                Ok(out)
            }
        }
    }
    fn write_location(
        &mut self,
        location: PreparedLocation,
        value: bc::Reg,
        value_ty: Option<h::TypeId>,
    ) -> Result<(), Box<Error>> {
        match location {
            PreparedLocation::Name { symbol, node } => {
                self.l.b.span = self.span(node);
                self.write(symbol, value, false, node)
            }
            PreparedLocation::Index { object, key, node } => self.op(
                bc::Opcode::IndexSet,
                object.operand(),
                key.operand(),
                value.operand(),
                node,
            ),
            PreparedLocation::Member {
                object,
                symbol,
                node,
            } => {
                if let Some((ty, _)) = self.record_member_type(node)
                    && !value_ty.is_some_and(|actual| self.type_satisfies(actual, ty))
                {
                    self.check_member_value(value, ty, node)?;
                }
                self.op(
                    bc::Opcode::SetFieldIC,
                    object.operand(),
                    value.operand(),
                    symbol.0,
                    node,
                )
            }
        }
    }
    fn release_location(&mut self, location: PreparedLocation) -> Result<(), Box<Error>> {
        match location {
            PreparedLocation::Index { object, key, node } => {
                self.l.b.span = self.span(node);
                self.release(object);
                self.release(key);
            }
            PreparedLocation::Member { object, node, .. } => {
                self.l.b.span = self.span(node);
                self.release(object);
            }
            PreparedLocation::Name { .. } => (),
        }
        Ok(())
    }
    fn release_locations(&mut self, locations: Vec<PreparedLocation>) -> Result<(), Box<Error>> {
        self.l.b.work(locations.len() as u64)?;
        for &location in &locations {
            self.release_location(location)?;
        }
        self.l.b.release(locations);
        Ok(())
    }
    pub(super) fn assignment(&mut self, n: h::NodeId, depth: usize) -> Result<(), Box<Error>> {
        let mut targets = Vec::new();
        let mut current = n;
        let (rhs, compound) = loop {
            self.l.b.span = self.span(current);
            self.l.b.work(1)?;
            let Form::Binary {
                left,
                operator,
                right,
            } = self.l.m.hir().node(current).form
            else {
                return Err(self.l.b.error(ErrorKind::InvalidIr, "assignment form"));
            };
            let Some(location) = self.prepare_location(left, depth)? else {
                self.release_locations(targets)?;
                return Ok(());
            };
            self.l.b.span = self.span(left);
            self.l.b.push(&mut targets, location)?;
            if operator.kind == K::Eq && self.l.m.hir().node(right).kind == H::Assignment {
                current = right;
                continue;
            }
            break (right, (operator.kind != K::Eq).then_some(operator.kind));
        };
        let value = if let Some(operator) = compound {
            self.l.b.span = self.span(current);
            let opcode = binary(operator)
                .ok_or_else(|| self.l.b.error(ErrorKind::Unsupported, "compound operator"))?;
            let location = *targets.last().unwrap();
            let (slot, binding_id) = if let PreparedLocation::Name { symbol, .. } = location {
                if let Some(id) = self.local(symbol)?
                    && let bc::BindingStorage::Value(reg) = self.def.bindings[id.index()].storage
                {
                    (Some(reg), Some(id))
                } else {
                    (None, None)
                }
            } else {
                (None, None)
            };
            let left = if let Some(reg) = slot
                && self.plain_operand(rhs)?
            {
                reg
            } else {
                self.read_location(location)?
            };
            let Some(right) = self.operand(rhs, depth)? else {
                self.release(left);
                self.release_locations(targets)?;
                return Ok(());
            };
            // A private, untyped mutable local already had its initialization
            // checked by the read. Store the arithmetic result in its register.
            let dest = if let (Some(reg), Some(id)) = (slot, binding_id)
                && self.def.bindings[id.index()].mutable
                && self.l.package.types[self.def.bindings[id.index()].ty.index()]
                    == bc::TypeDef::Builtin(bc::BuiltinType::Any)
            {
                targets.pop();
                Demand::Into(reg)
            } else {
                Demand::Value
            };
            self.binary_op(opcode, left, right, current, dest)?
        } else {
            let Some(value) =
                (if targets.len() == 1 && matches!(targets[0], PreparedLocation::Name { .. }) {
                    self.operand(rhs, depth)?
                } else {
                    self.value(rhs, depth)?
                })
            else {
                self.release_locations(targets)?;
                return Ok(());
            };
            value
        };
        let value_ty = compound
            .is_none()
            .then(|| self.l.m.facts()[rhs.0 as usize].ty);
        self.l.b.work(targets.len() as u64)?;
        for &location in targets.iter().rev() {
            self.write_location(location, value, value_ty)?;
        }
        self.release(value);
        self.release_locations(targets)?;
        Ok(())
    }
}
