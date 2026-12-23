//! Callable expectations flow into direct lambdas before binding their bodies.
use super::*;

impl Binder<'_> {
    pub(super) fn contextual_array(&self, ty: TypeId) -> Option<(TypeId, TypeId)> {
        match &self.out.types[ty.0 as usize] {
            Type::TypedArray(item) => Some((ty, *item)),
            Type::Union(types) => {
                let mut members = types.iter().copied().filter(|&ty| ty != NULL);
                let only = members.next()?;
                if members.next().is_none()
                    && let Type::TypedArray(item) = self.out.types[only.0 as usize]
                {
                    Some((only, item))
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn direct_contextual_argument(&mut self, mut node: NodeId) -> bool {
        loop {
            if !self.budget(node) {
                return false;
            }
            if matches!(self.kind(node), HirKind::Closure | HirKind::Array) {
                return true;
            }
            node = match self.out.hir.node(node).form {
                Form::Argument { value, .. } => value,
                Form::Single { child } if self.kind(node) == HirKind::Group => child,
                Form::Statement {
                    expression,
                    terminated: false,
                } => expression,
                Form::Block { tail: Some(tail) } => tail,
                _ => return false,
            };
        }
    }
    // A nullable function has a usable positional signature only when the
    // union contains exactly one non-null alternative.
    pub(super) fn callable_type(&self, ty: TypeId) -> Option<TypeId> {
        let candidate = if let Type::Union(types) = &self.out.types[ty.0 as usize] {
            let mut candidates = types.iter().copied().filter(|&ty| ty != NULL);
            candidates.next().filter(|_| candidates.next().is_none())?
        } else {
            ty
        };
        matches!(self.out.types[candidate.0 as usize], Type::Callable(..)).then_some(candidate)
    }

    fn contextual_callable(&mut self, node: NodeId, ty: TypeId) -> Option<TypeId> {
        if let Type::Union(types) = &self.out.types[ty.0 as usize]
            && !self.charge_work(node, types.len())
        {
            return None;
        }
        self.callable_type(ty)
    }

    pub(super) fn contextual_signature(
        &mut self,
        node: NodeId,
        function: FunctionId,
        expected: TypeId,
    ) {
        let Some(callable) = self.contextual_callable(node, expected) else {
            return;
        };
        let count = self.out.functions[function.0 as usize].parameters.len();
        if !self.charge_work(node, count) {
            return;
        }
        for index in 0..count {
            let Type::Callable(parameters, _) = &self.out.types[callable.0 as usize] else {
                unreachable!()
            };
            let Some(&ty) = parameters.get(index) else {
                break;
            };
            let parameter = &mut self.out.functions[function.0 as usize].parameters[index];
            if parameter.annotation.is_none() && !parameter.rest {
                parameter.annotation = Some(ty);
                let symbol = parameter.symbol;
                self.out.symbols[symbol.0 as usize].ty = ty;
                self.annotations.insert(symbol);
            }
        }
        if self.out.functions[function.0 as usize].kind == FunctionKind::Plain
            && matches!(
                self.out.hir.node(node).form,
                Form::Function { result: None, .. }
            )
        {
            let Type::Callable(_, result) = &self.out.types[callable.0 as usize] else {
                unreachable!()
            };
            self.out.functions[function.0 as usize].return_type = *result;
        }
    }

    pub(super) fn bind_arguments(&mut self, call: &CallSite, ty: TypeId, ctx: &Context) {
        let Form::Call {
            callee,
            arguments,
            children: trailing,
            ..
        } = self.out.hir.node(call.node).form
        else {
            unreachable!()
        };
        if let Some(arguments) = arguments {
            if !self.budget(arguments) {
                return;
            }
            self.out.facts[arguments.0 as usize].scope = Some(self.scope);
            let entries = self.children(arguments);
            let contextual = entries
                .iter()
                .any(|&arg| self.direct_contextual_argument(arg));
            let (signature, callable) = if contextual {
                (
                    self.checked_signature(call, callee),
                    self.contextual_callable(call.node, ty),
                )
            } else {
                (None, None)
            };
            let mut slots = ArgumentSlots::default();
            let mut direct = true;
            for &argument in &entries {
                let form = self.out.hir.node(argument).form;
                let expected = if let Form::Argument { name, .. } = form {
                    let slot = slots.argument(name);
                    if let Some(signature) = &signature {
                        signature.index(slot).and_then(|index| {
                            let parameter = &signature.parameters[index];
                            (!parameter.rest).then_some(parameter.ty)
                        })
                    } else if let (Some(callable), ArgumentSlot::Positional(index)) =
                        (callable, slot)
                    {
                        let Type::Callable(parameters, _) = &self.out.types[callable.0 as usize]
                        else {
                            unreachable!()
                        };
                        parameters.get(index).copied()
                    } else {
                        None
                    }
                } else {
                    None
                };
                let actual = self.visit_expected(argument, ctx, expected.unwrap_or(ANY));
                match form {
                    Form::Argument { value, .. } if self.kind(value) != HirKind::Error => {}
                    Form::Spread { .. } => {
                        direct = false;
                        self.check_argument_spread(argument);
                        let _ = slots.spread(&self.out.types[actual.0 as usize]);
                    }
                    _ => direct = false,
                }
                if self.exhausted {
                    return;
                }
            }
            if direct {
                self.out.hir.nodes[arguments.0 as usize].form =
                    Form::Arguments(ArgumentLayout::Direct {
                        count: entries.len() as u32,
                        named_tail: None,
                    });
            }
            self.set_ty(arguments, ANY);
        }
        if let Some(trailing) = trailing {
            self.visit(trailing, ctx);
        }
    }
}
