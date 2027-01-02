//! One null exit per continuous postfix chain; Group remains a value boundary.
use super::*;

impl FunctionBuilder<'_, '_> {
    /// An immutable function declaration without a lexical environment has
    /// a fixed code identity. A variable holding a function remains dynamic.
    fn module_function(&self, node: h::NodeId) -> Option<(h::FunctionId, bc::FunctionId)> {
        let module = self.l.m;
        if module.hir().node(node).kind != H::Name {
            return None;
        }
        let fact = &module.facts()[node.0 as usize];
        let symbol = &module.symbols()[fact.symbol?.0 as usize];
        if symbol.origin != h::BindingOrigin::ModuleGlobal
            || symbol.kind != h::SymbolKind::Function
            || symbol.mutable
        {
            return None;
        }
        let h::Type::Function(id) = module.types()[symbol.ty.0 as usize] else {
            return None;
        };
        let output = self.l.outputs[id.0 as usize]?;
        self.l.package.functions[output.index()]
            .captures
            .is_empty()
            .then_some((id, output))
    }

    /// Traverse the completed left side without growing the Rust stack. New
    /// operands and argument bodies keep their ordinary lexical depth.
    pub(super) fn flat_chain(
        &mut self,
        root: h::NodeId,
        depth: usize,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        let mut segments = Vec::new();
        let mut base = root;
        let value = loop {
            self.l.b.span = self.span(base);
            self.l.b.work(1)?;
            if let Some(constant) = self.l.external_constant(base)? {
                break Some(self.constant(constant, base)?);
            }
            if let Some(native) = self.l.native(base)? {
                break Some(self.native_reference(native, base, Demand::Value)?);
            }
            if let Some(global) = self.l.global(base)? {
                break Some(self.global_reference(global, base, Demand::Value)?);
            }
            let receiver = match self.l.m.hir().node(base).form {
                Form::Binary { left, .. } if self.l.m.hir().node(base).kind == H::Binary => left,
                Form::Member {
                    object,
                    chain: false,
                    ..
                }
                | Form::Index {
                    object,
                    chain: false,
                    ..
                } => object,
                Form::Call {
                    callee,
                    arguments,
                    children,
                    chain: false,
                    ..
                } => {
                    match self.l.m.facts()[base.0 as usize].intrinsic {
                        Some(crate::semantic::Intrinsic::Bind) => {
                            break self.property_reference(base, arguments, children, depth)?;
                        }
                        Some(crate::semantic::Intrinsic::ValueOf) => {
                            break self.value_of(base, arguments, children, depth)?;
                        }
                        _ => {}
                    }
                    let dest = if base == root { demand } else { Demand::Value };
                    let direct = self.module_function(callee);
                    if children.is_none()
                        && !self.preserve_expressions
                        && let Some(args) = arguments
                        && let Some(out) =
                            self.inline_leaf(base, callee, args, direct.map(|p| p.0), dest)?
                    {
                        break Some(out);
                    }
                    let target = self
                        .l
                        .native(callee)?
                        .map(bc::CallTarget::Native)
                        .or_else(|| direct.map(|(_, id)| bc::CallTarget::Function(id)));
                    if let Some(target) = target {
                        break self
                            .call_with_target(base, arguments, children, target, depth, dest)?;
                    }
                    callee
                }
                _ => {
                    let borrow = match segments
                        .last()
                        .copied()
                        .map(|id| self.l.m.hir().node(id).form)
                    {
                        Some(Form::Member { .. }) => true,
                        Some(Form::Binary {
                            operator, right, ..
                        }) => {
                            !matches!(operator.kind, K::AndAnd | K::OrOr | K::QuestionQuestion)
                                && self.plain_operand(right)?
                        }
                        Some(Form::Index { index, .. }) => self.plain_operand(index)?,
                        _ => false,
                    };
                    break if borrow {
                        self.operand(base, depth)?
                    } else {
                        self.value(base, depth)?
                    };
                }
            };
            self.l.b.push(&mut segments, base)?;
            base = receiver;
        };
        let Some(mut value) = value else {
            self.l.b.release(segments);
            return Ok(None);
        };
        let mut index = segments.len();
        while index > 0 {
            index -= 1;
            let node = segments[index];
            let dest = if node == root { demand } else { Demand::Value };
            self.l.b.span = self.span(node);
            let next = match self.l.m.hir().node(node).form {
                Form::Binary {
                    operator, right, ..
                } => self.binary_value(node, value, operator, right, depth, dest)?,
                Form::Member {
                    key, chain: false, ..
                } if index > 0
                    && !self.preserve_expressions
                    && !self.record_member_type_check(node)
                    && self.literal_field(node)?.is_none()
                    && let call_node = segments[index - 1]
                    && let Form::Call {
                        callee,
                        arguments,
                        children: None,
                        chain: false,
                        ..
                    } = self.l.m.hir().node(call_node).form
                    && callee == node
                    && self.direct_member_call_args_pure(arguments)? =>
                {
                    index -= 1;
                    let call_dest = if call_node == root {
                        demand
                    } else {
                        Demand::Value
                    };
                    self.l.b.span = self.span(call_node);
                    let name = self
                        .l
                        .name(self.l.m.hir().name(key.name.expect("member name")))?;
                    let out = self.call_with_target(
                        call_node,
                        arguments,
                        None,
                        bc::CallTarget::Member {
                            receiver: value,
                            name,
                        },
                        depth,
                        call_dest,
                    )?;
                    self.release(value);
                    out
                }
                Form::Member { key, .. } => {
                    let name = self
                        .l
                        .name(self.l.m.hir().name(key.name.expect("member name")))?;
                    let out = self.destination(dest)?;
                    self.read_member(out, value, name, node)?;
                    self.release(value);
                    Some(out)
                }
                Form::Index { index, .. } => {
                    if let Some(key) = self.operand(index, depth)? {
                        let out = self.destination(dest)?;
                        self.op(
                            bc::Opcode::IndexGet,
                            out.operand(),
                            value.operand(),
                            key.operand(),
                            node,
                        )?;
                        self.release(key);
                        self.release(value);
                        Some(out)
                    } else {
                        self.release(value);
                        None
                    }
                }
                Form::Call {
                    arguments,
                    children,
                    ..
                } => {
                    let out = self.call_with_target(
                        node,
                        arguments,
                        children,
                        bc::CallTarget::Register(value),
                        depth,
                        dest,
                    )?;
                    self.release(value);
                    out
                }
                _ => unreachable!(),
            };
            let Some(next) = next else {
                self.l.b.release(segments);
                return Ok(None);
            };
            value = next;
        }
        self.l.b.release(segments);
        Ok(Some(value))
    }

    fn direct_member_call_args_pure(
        &mut self,
        arguments: Option<h::NodeId>,
    ) -> Result<bool, Box<Error>> {
        let Some(arguments) = arguments else {
            return Ok(true);
        };
        let hir = self.l.m.hir();
        let Form::Arguments(h::ArgumentLayout::Direct {
            named_tail: None, ..
        }) = hir.node(arguments).form
        else {
            return Ok(false);
        };
        for arg in hir.children(arguments) {
            let Form::Argument { value, .. } = hir.node(arg).form else {
                return Ok(false);
            };
            if !self.pure_method_arg(value)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub(super) fn optional_chain(
        &mut self,
        root: h::NodeId,
        depth: usize,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        let mut segments = Vec::new();
        let mut base = root;
        loop {
            self.l.b.span = self.span(base);
            self.l.b.work(1)?;
            if self.l.native(base)?.is_some() || self.l.global(base)?.is_some() {
                break;
            }
            let receiver = match self.l.m.hir().node(base).form {
                Form::Member {
                    object,
                    chain: true,
                    ..
                }
                | Form::Index {
                    object,
                    chain: true,
                    ..
                } => object,
                Form::Call {
                    callee,
                    chain: true,
                    ..
                } => callee,
                _ => break,
            };
            self.l.b.push(&mut segments, base)?;
            base = receiver;
        }
        // Each short circuit leaves the null receiver in the result slot.
        let receiver = self.destination(demand)?;
        if !self.value_into(base, depth, receiver)? {
            if !matches!(demand, Demand::Into(_)) {
                self.release(receiver);
            }
            self.l.b.release(segments);
            return Ok(None);
        }
        let join = self.block()?;
        self.l.b.work(segments.len() as u64)?;
        for &node in segments.iter().rev() {
            self.l.b.span = self.span(node);
            let form = self.l.m.hir().node(node).form;
            let optional = match form {
                Form::Member { optional, .. }
                | Form::Index { optional, .. }
                | Form::Call { optional, .. } => optional,
                _ => {
                    return Err(self
                        .l
                        .b
                        .error(ErrorKind::InvalidIr, "optional chain segment"));
                }
            };
            if optional {
                let next = self.block()?;
                self.terminate(
                    Terminator::BranchNull {
                        value: receiver,
                        null: join,
                        value_block: next,
                    },
                    node,
                )?;
                self.start(next)?;
            }
            let next = match form {
                Form::Member { key, .. } => {
                    let name = key.name.ok_or_else(|| {
                        self.l.b.error(ErrorKind::InvalidIr, "member name identity")
                    })?;
                    let symbol = self.l.name(self.l.m.hir().name(name))?;
                    self.read_member(receiver, receiver, symbol, node)?;
                    Some(receiver)
                }
                Form::Index { index, .. } => {
                    if let Some(key) = self.value(index, depth + 1)? {
                        self.op(
                            bc::Opcode::IndexGet,
                            receiver.operand(),
                            receiver.operand(),
                            key.operand(),
                            node,
                        )?;
                        self.release(key);
                        Some(receiver)
                    } else {
                        None
                    }
                }
                Form::Call {
                    arguments,
                    children,
                    ..
                } => self.call_with_target(
                    node,
                    arguments,
                    children,
                    bc::CallTarget::Register(receiver),
                    depth + 1,
                    Demand::Into(receiver),
                )?,
                _ => {
                    return Err(self.l.b.error(
                        ErrorKind::Unsupported,
                        "optional chaining ('?.') cannot be combined with a children block",
                    ));
                }
            };
            if next.is_none() {
                break;
            }
        }
        self.l.b.release(segments);
        if self.current.is_some() {
            self.terminate(Terminator::Jump(join), root)?;
        }
        self.start(join)?;
        Ok(Some(receiver))
    }
}
