//! Call effects on shared objects and source-only shapes for host callbacks.
use super::*;
use crate::semantic::{ExternalSignature, SequenceCallbackArgument, SequenceCallbackContext};

impl Inference<'_> {
    pub(super) fn preserves_aliases(symbol: &ExternalSymbol) -> bool {
        symbol
            .signature
            .as_ref()
            .is_some_and(|signature| signature.derived_safe == Some(true))
    }

    pub(super) fn apply_call(
        &mut self,
        m: usize,
        callee: NodeId,
        arguments: Option<NodeId>,
        callable: Value,
        mut supplied: Vec<Value>,
        state: &mut State,
    ) {
        let descriptor = self.facts[m]
            .external
            .get(&callee)
            .cloned()
            .or_else(|| self.external(m, callee));
        if let Some(symbol) = &descriptor
            && let (Some(context), Some(signature), Some(arguments)) =
                (symbol.sequence_callbacks, &symbol.signature, arguments)
        {
            self.contextualize_callbacks(m, arguments, context, signature, &supplied, state);
        }
        if descriptor.as_deref().is_some_and(Self::preserves_aliases)
            || !self.charge(state.imports.len() + state.bindings.len())
        {
            return;
        }

        // Unknown code may reach the same object through several parameters,
        // the callable's captures, and globals. Walk those aliases together.
        supplied.retain(Value::can_alias);
        if callable.can_alias() {
            supplied.push(callable);
        }
        supplied.extend(
            state
                .imports
                .values()
                .filter(|value| value.can_alias())
                .cloned(),
        );
        let module = &self.modules[m];
        for (id, value) in &state.bindings {
            if value.can_alias()
                && module.symbols[id.0 as usize].origin == BindingOrigin::ModuleGlobal
            {
                supplied.push(value.clone());
            }
        }
        self.invalidate_aliases(supplied, state);
        state.globals_dirty = true;
    }

    fn contextualize_callbacks(
        &mut self,
        m: usize,
        arguments: NodeId,
        context: SequenceCallbackContext,
        signature: &ExternalSignature,
        supplied: &[Value],
        state: &mut State,
    ) {
        let module = &self.modules[m];
        let mut bound = HashMap::new();
        let mut slots = ArgumentSlots::default();
        for (argument, supplied) in module.hir.children(arguments).zip(supplied) {
            if !self.charge(1) {
                return;
            }
            let (name, value) = match module.hir.node(argument).form {
                Form::Argument { name, value } => (name, value),
                Form::Spread { .. } => {
                    let ty = module.facts[argument.0 as usize].ty;
                    if slots.spread(&module.types[ty.0 as usize]).is_none() {
                        return;
                    }
                    continue;
                }
                _ => return,
            };
            let name = match slots.argument(name) {
                ArgumentSlot::Named(name) => module.hir.name(name),
                ArgumentSlot::Positional(index) => {
                    let Some(parameter) = signature.parameters.get(index) else {
                        return;
                    };
                    parameter.name.as_str()
                }
                ArgumentSlot::Unknown => return,
            };
            if bound.insert(name, (value, supplied)).is_some() {
                return;
            }
        }

        let Some(&(provider, supplied)) = bound.get(context.provider) else {
            return;
        };
        let source = self
            .captured_provider(m, provider, state)
            .or_else(|| supplied.info.call_result.clone());
        let element = source
            .and_then(|source| match &source.ty {
                TypeHint::Array => source.element().cloned(),
                TypeHint::TypedArray(element) => Some(self.leaf((**element).clone())),
                _ => None,
            })
            .unwrap_or_else(|| self.unknown.clone());
        for callback in context.callbacks {
            let Some(&(node, _)) = bound.get(callback.parameter) else {
                continue;
            };
            let Some(function) = self.inline_closure(m, node) else {
                continue;
            };
            let definition = &module.functions[function.0 as usize];
            let Some(parameter) = definition.parameters.first() else {
                continue;
            };
            if parameter.annotation.is_some() || parameter.rest {
                continue;
            }
            let symbol = parameter.symbol;
            let ty = match callback.argument {
                SequenceCallbackArgument::Element => element.clone(),
                SequenceCallbackArgument::Record {
                    element: value,
                    index,
                } => {
                    let origin = SourceDefinition {
                        module: self.module_names[m].clone(),
                        range: module.symbols[symbol.0 as usize].declaration,
                    };
                    let fields = [(value, element.clone()), (index, self.leaf(TypeHint::Int))];
                    Arc::new(SourceType {
                        shape: Some(SourceShape::Record(
                            fields
                                .into_iter()
                                .map(|(name, value)| SourceMember {
                                    name: name.into(),
                                    value,
                                    definition: origin.clone(),
                                })
                                .collect(),
                        )),
                        ..SourceType::new(TypeHint::Dict)
                    })
                }
            };
            if ty.ty == TypeHint::Any
                || self.exhausted
                || self.active.len() + self.active_globals.len() >= self.limits.max_depth
                || !self.active.insert((m, function))
            {
                continue;
            }
            let mut local = State::new();
            let value = self.materialize(ty.clone(), &mut local);
            local.bindings.insert(symbol, value);
            self.facts[m].symbols[symbol.0 as usize] = Some(ty);
            let declared = self.type_info[m][definition.return_type.0 as usize].clone();
            self.infer_function_body(
                m,
                definition.body,
                definition.kind == FunctionKind::Generator,
                declared,
                &mut local,
            );
            self.active.remove(&(m, function));
        }
    }

    fn inline_closure(&self, m: usize, node: NodeId) -> Option<FunctionId> {
        let module = &self.modules[m];
        if module.hir.node(node).kind != HirKind::Closure {
            return None;
        }
        module.facts[node.0 as usize].function
    }

    fn captured_provider(
        &mut self,
        m: usize,
        node: NodeId,
        state: &mut State,
    ) -> Option<Arc<SourceType>> {
        let id = self.inline_closure(m, node)?;
        let module = &self.modules[m];
        let body = module.functions[id.0 as usize].body;
        if !matches!(module.hir.node(body).form, Form::Name { .. }) {
            return None;
        }
        let symbol = module.facts[body.0 as usize].symbol?;
        let value = state.bindings.get(&symbol)?.clone();
        (!module.symbols[symbol.0 as usize].mutable).then(|| self.snapshot(&value, state))
    }
}
