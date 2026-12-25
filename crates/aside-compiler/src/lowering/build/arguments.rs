//! Source-order calls using B02 windows or a private ordered argument builder.
use super::*;

impl FunctionBuilder<'_, '_> {
    pub(super) fn resume_nominal_guard(
        &mut self,
        value: bc::Reg,
        typed: h::NodeId,
        source: h::NodeId,
    ) -> Result<(), Box<Error>> {
        let summary = self.l.m.source_types().value(typed).cloned();
        if let Some(summary) = summary
            && let Some(ty) = self.resume_hint_type(&summary.ty)?
        {
            self.op(bc::Opcode::CheckType, value.operand(), ty.0, 0, source)?;
            return Ok(());
        }
        let ty = self.l.m.facts()[typed.0 as usize].ty;
        let nominal = match &self.l.m.types()[ty.0 as usize] {
            h::Type::Named(_) | h::Type::Instance(_) => true,
            h::Type::Union(types) => {
                self.l.b.work(types.len() as u64)?;
                types.iter().all(|id| {
                    matches!(
                        self.l.m.types()[id.0 as usize],
                        h::Type::Named(_) | h::Type::Instance(_) | h::Type::Null
                    )
                })
            }
            _ => false,
        };
        if nominal {
            let ty = self.l.ty(ty, 0)?;
            self.op(bc::Opcode::CheckType, value.operand(), ty.0, 0, source)?;
        }
        Ok(())
    }
    fn resume_hint_type(
        &mut self,
        hint: &crate::semantic::TypeHint,
    ) -> Result<Option<bc::TypeId>, Box<Error>> {
        use crate::semantic::TypeHint;
        match hint {
            TypeHint::Named(name) if name == "class" => {
                self.l.builtin(bc::BuiltinType::Class).map(Some)
            }
            TypeHint::Named(canonical) => {
                self.l.b.work(self.l.m.types().len() as u64)?;
                if let Some(index) = self.l.m.types().iter().position(
                    |ty| matches!(ty,h::Type::Named(name) if self.l.m.hir().name(*name)==canonical),
                ) {
                    return self.l.ty(h::TypeId(index as u32), 0).map(Some);
                }
                let Some((module, name)) = canonical.rsplit_once("::") else {
                    return Ok(None);
                };
                self.l.b.work(self.l.package.types.len() as u64)?;
                Ok(self.l.package.types.iter().position(|ty|matches!(ty,bc::TypeDef::Named{module:owner,name:field,..}
                    if self.l.package.symbols[self.l.package.modules[owner.index()].path.index()]==module && self.l.package.symbols[field.index()]==name)).map(|index|bc::TypeId(index as u32)))
            }
            TypeHint::Union(types) if types.iter().any(|ty| matches!(ty, TypeHint::Named(_))) => {
                self.l.b.work(types.len() as u64)?;
                if !types
                    .iter()
                    .all(|ty| matches!(ty, TypeHint::Named(_) | TypeHint::Null))
                {
                    return Ok(None);
                }
                let mut members = Vec::new();
                for hint in types {
                    let ty = if matches!(hint, TypeHint::Null) {
                        Some(self.l.builtin(bc::BuiltinType::Null)?)
                    } else {
                        self.resume_hint_type(hint)?
                    };
                    let Some(ty) = ty else {
                        self.l.b.release(members);
                        return Ok(None);
                    };
                    self.l.b.push(&mut members, ty)?;
                }
                self.l.b.work(self.l.package.types.len() as u64)?;
                if let Some(index) =
                    self.l.package.types.iter().position(
                        |ty| matches!(ty,bc::TypeDef::Union(current) if *current==members),
                    )
                {
                    self.l.b.release(members);
                    return Ok(Some(bc::TypeId(index as u32)));
                }
                let ty = bc::TypeId(self.l.package.types.len() as u32);
                self.l
                    .b
                    .push(&mut self.l.package.types, bc::TypeDef::Union(members))?;
                Ok(Some(ty))
            }
            _ => Ok(None),
        }
    }
    fn call_contract(&mut self, node: h::NodeId) -> Result<Option<bc::TypeId>, Box<Error>> {
        let Form::Call { callee, .. } = self.l.m.hir().node(node).form else {
            return Ok(None);
        };
        let mut ty = self.l.m.facts()[callee.0 as usize].ty;
        if let h::Type::Union(types) = &self.l.m.types()[ty.0 as usize] {
            let mut callable = types
                .iter()
                .copied()
                .filter(|id| !matches!(self.l.m.types()[id.0 as usize], h::Type::Null));
            if let Some(inner) = callable.next().filter(|_| callable.next().is_none()) {
                ty = inner;
            }
        }
        if matches!(self.l.m.types()[ty.0 as usize], h::Type::Callable(..)) {
            self.l.ty(ty, 0).map(Some)
        } else {
            Ok(None)
        }
    }

    fn check_call_result(
        &mut self,
        node: h::NodeId,
        value: bc::Reg,
        contract: Option<bc::TypeId>,
    ) -> Result<(), Box<Error>> {
        if let Some(contract) = contract {
            let bc::TypeDef::Function { return_type, .. } = self.l.package.types[contract.index()]
            else {
                unreachable!()
            };
            if self.l.package.types[return_type.index()]
                != bc::TypeDef::Builtin(bc::BuiltinType::Any)
            {
                self.op(
                    bc::Opcode::CheckType,
                    value.operand(),
                    return_type.0,
                    0,
                    node,
                )?;
            }
        }
        Ok(())
    }
    pub(super) fn emit_call(
        &mut self,
        node: h::NodeId,
        out: bc::Reg,
        call: bc::CallDesc,
    ) -> Result<(), Box<Error>> {
        let opcode = if self.no_wait {
            bc::Opcode::CallNoWait
        } else if matches!(call.arguments, bc::Arguments::Packed(_)) {
            bc::Opcode::Call
        } else if !call.names.is_empty() {
            bc::Opcode::CallNamed
        } else if matches!(call.target, bc::CallTarget::Register(_))
            && let Form::Call { callee, .. } = self.l.m.hir().node(node).form
            && self.l.m.hir().node(callee).kind == H::Member
        {
            bc::Opcode::CallMethodIC
        } else if call.contract.is_none() {
            bc::Opcode::CallFast
        } else {
            bc::Opcode::Call
        };
        let descriptor = self.descriptor(bc::Descriptor::Call(call))?;
        self.op(opcode, out.operand(), descriptor.0, 0, node)
    }

    /// The caller owns the callee register across every source-order argument.
    pub(super) fn call_with_target(
        &mut self,
        n: h::NodeId,
        arguments: Option<h::NodeId>,
        children: Option<h::NodeId>,
        target: bc::CallTarget,
        depth: usize,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        if self.l.resume_calls[n.0 as usize]
            && let bc::CallTarget::Register(value) = target
            && let Form::Call { callee, .. } = self.l.m.hir().node(n).form
        {
            self.resume_nominal_guard(value, callee, n)?;
        }
        if let Some(expansion) = self.expansion(n)? {
            return self.expanded_call(n, expansion, target, depth, demand);
        }
        let (count, named_tail) = if let Some(arguments) = arguments {
            let hir = self.l.m.hir();
            let Form::Arguments(layout) = hir.node(arguments).form else {
                return Err(self
                    .l
                    .b
                    .error(ErrorKind::InvalidIr, "invalid analyzed argument list"));
            };
            let h::ArgumentLayout::Direct { count, named_tail } = layout else {
                return self.packed_call(n, arguments, children, target, depth, demand);
            };
            self.l.b.work(hir.elements(arguments).len() as u64)?;
            if let Some(object) = named_tail {
                self.l.b.work(hir.elements(object).len() as u64)?;
            }
            (count as usize, named_tail)
        } else {
            (0, None)
        };
        let count = count + usize::from(children.is_some());
        self.l.b.work(count as u64)?;
        let len = u32::try_from(count).map_err(|_| {
            self.l
                .b
                .error(ErrorKind::Limit, "call window length overflow")
        })?;
        let window = self.registers.get(len, &mut self.l.b)?;
        let mut values = Vec::new();
        self.l.b.reserve(&mut values, count)?;
        let mut names = Vec::new();
        if let Some(arguments) = arguments {
            let hir = self.l.m.hir();
            let ordinary = hir
                .children(arguments)
                .take_while(|&arg| hir.node(arg).kind != H::Spread);
            let fields = named_tail
                .into_iter()
                .flat_map(|object| hir.children(object));
            for (offset, arg) in ordinary.chain(fields).enumerate() {
                let (name, value) = match hir.node(arg).form {
                    Form::Argument { name, value } => (name, value),
                    Form::Field {
                        key: h::FieldKey::Name(name),
                        value,
                    } => (Some(name), value),
                    _ => unreachable!("admitted call argument"),
                };
                values.push((value, offset as u8));
                if let Some(name) = name {
                    let name = self.l.name(hir.name(name.name.expect("argument name")))?;
                    self.l.b.push(
                        &mut names,
                        bc::NamedArg {
                            name,
                            offset: offset as u32,
                        },
                    )?;
                }
            }
        }
        if let Some(children) = children {
            let offset = count as u32 - 1;
            values.push((children, offset as u8));
            let name = self.l.name("children")?;
            self.l.b.push(&mut names, bc::NamedArg { name, offset })?;
        }
        // The source sequence stays fixed. Only the destination of each expression changes.
        if !names.is_empty()
            && let bc::CallTarget::Function(id) = target
        {
            let function = &self.l.package.functions[id.index()];
            let signature = &self.l.package.signatures[function.signature.index()];
            let prefix = count - names.len();
            if signature.property_bag_tail.is_none() {
                self.l
                    .b
                    .work((names.len() * signature.parameters.len()) as u64)?;
                let mut next = 0;
                for param in signature.parameters.iter().skip(prefix) {
                    if let Some(delta) = names[next..].iter().position(|arg| arg.name == param.name)
                    {
                        names.swap(next, next + delta);
                        next += 1;
                    }
                }
                for (i, arg) in names.iter_mut().enumerate() {
                    let offset = prefix + i;
                    values[arg.offset as usize].1 = offset as u8;
                    arg.offset = offset as u32;
                }
            }
        }
        for &(node, slot) in &values {
            let dest = bc::Reg(window.start.0 + slot);
            let falls = if Some(node) == children {
                self.children_value(node, depth, Demand::Into(dest))?
                    .is_some()
            } else {
                self.value_into(node, depth, dest)?
            };
            if !falls {
                self.l.b.release(names);
                self.l.b.release(values);
                self.release_window(window, n)?;
                return Ok(None);
            }
        }
        self.l.b.release(values);
        let contract = self.call_contract(n)?;
        let out = match demand {
            Demand::Into(dest) => dest,
            _ if len != 0 => window.start,
            _ => self.temp()?,
        };
        self.emit_call(
            n,
            out,
            bc::CallDesc {
                contract,
                target,
                arguments: bc::Arguments::Window(window),
                names,
            },
        )?;
        self.check_call_result(n, out, contract)?;
        if matches!(demand, Demand::Into(_)) {
            self.release_window(window, n)?;
        } else if len > 1 {
            self.release_window(
                bc::RegWindow {
                    start: bc::Reg(out.0 + 1),
                    len: len - 1,
                },
                n,
            )?;
        }
        Ok(Some(out))
    }

    fn packed_call(
        &mut self,
        n: h::NodeId,
        arguments: h::NodeId,
        children: Option<h::NodeId>,
        target: bc::CallTarget,
        depth: usize,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        self.l.b.span = self.span(n);
        let builder = self.temp()?;
        self.op(bc::Opcode::ArgsNew, builder.operand(), 0, 0, n)?;
        self.l
            .b
            .work(self.l.m.hir().elements(arguments).len() as u64)?;
        for arg in self.l.m.hir().children(arguments) {
            let (value, name, spread) = match self.l.m.hir().node(arg).form {
                Form::Argument { name, value } => (value, name, false),
                Form::Spread { value } => (value, None, true),
                _ => {
                    return Err(self
                        .l
                        .b
                        .error(ErrorKind::InvalidIr, "invalid analyzed argument"));
                }
            };
            let Some(value) = self.value(value, depth)? else {
                self.release(builder)?;
                return Ok(None);
            };
            let (opcode, symbol) = if spread {
                (bc::Opcode::ArgsSpread, 0)
            } else if let Some(name) = name {
                let symbol = self
                    .l
                    .name(self.l.m.hir().name(name.name.expect("argument name")))?;
                (bc::Opcode::ArgsNamed, symbol.0)
            } else {
                (bc::Opcode::ArgsPush, 0)
            };
            self.op(opcode, builder.operand(), value.operand(), symbol, arg)?;
            self.release(value)?;
        }
        if let Some(children) = children {
            let Some(value) = self.children_value(children, depth, Demand::Value)? else {
                self.release(builder)?;
                return Ok(None);
            };
            let name = self.l.name("children")?;
            self.op(
                bc::Opcode::ArgsNamed,
                builder.operand(),
                value.operand(),
                name.0,
                children,
            )?;
            self.release(value)?;
        }
        self.l.b.span = self.span(n);
        let contract = self.call_contract(n)?;
        let out = self.destination(demand)?;
        self.emit_call(
            n,
            out,
            bc::CallDesc {
                contract,
                target,
                arguments: bc::Arguments::Packed(builder),
                names: Vec::new(),
            },
        )?;
        self.check_call_result(n, out, contract)?;
        self.release(builder)?;
        Ok(Some(out))
    }
}
