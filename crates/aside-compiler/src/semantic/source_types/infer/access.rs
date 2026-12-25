//! Source-level object access. Resolve an assignment target before its RHS
//! and retain live identities for both property and subscript reads.
use super::*;
use crate::semantic::{builtin_catalog, forms::integer_literal};
use std::borrow::Cow;

enum Key<'a> {
    Field(Cow<'a, str>),
    Index(Option<usize>),
}

enum Location<'a> {
    Symbol(SymbolId),
    Slot { receiver: Value, key: Key<'a> },
    Unknown,
}

impl<'a> Inference<'a> {
    pub(super) fn static_key(&mut self, m: usize, node: NodeId) -> Option<String> {
        let hir = &self.modules[m].hir;
        let token = hir.node(node);
        if token.kind != HirKind::String || !self.charge(hir.text(token.span).len()) {
            return None;
        }
        crate::strings::static_text(hir, node)
    }

    fn index_key(&mut self, m: usize, index: NodeId) -> Key<'a> {
        if let Some(key) = self.static_key(m, index) {
            return Key::Field(Cow::Owned(key));
        }
        let hir = &self.modules[m].hir;
        let position = match hir.node(index).form {
            Form::Literal { token } if token.kind == K::Number => {
                let text = hir.text(token.span);
                if !self.charge(text.len()) {
                    return Key::Index(None);
                }
                integer_literal(text).and_then(|value| usize::try_from(value).ok())
            }
            _ => None,
        };
        Key::Index(position)
    }

    fn location(
        &mut self,
        m: usize,
        node: NodeId,
        state: &mut State,
        depth: usize,
    ) -> Location<'a> {
        let module = &self.modules[m];
        match module.hir.node(node).form {
            Form::Name { .. } => module.facts[node.0 as usize]
                .symbol
                .map_or(Location::Unknown, Location::Symbol),
            Form::Member { object, key, .. } => Location::Slot {
                receiver: self.visit(m, object, state, depth),
                key: Key::Field(Cow::Borrowed(module.hir.text(key.span))),
            },
            Form::Index { object, index, .. } => {
                let receiver = self.visit(m, object, state, depth);
                self.visit(m, index, state, depth);
                Location::Slot {
                    receiver,
                    key: self.index_key(m, index),
                }
            }
            _ => Location::Unknown,
        }
    }

    pub(super) fn read_access(
        &mut self,
        m: usize,
        n: NodeId,
        state: &mut State,
        depth: usize,
        base: Arc<SourceType>,
    ) -> Value {
        let Location::Slot { receiver, key } = self.location(m, n, state, depth) else {
            return Value::plain(base);
        };
        let info = self.snapshot(&receiver, state);
        let mut result = Value::plain(base);
        match key {
            Key::Field(name) => {
                if let Some(field) = self.field_info(&info, &name) {
                    self.facts[m].definitions.insert(n, field.definition);
                    return self
                        .member_value(&receiver, &name, state, 0)
                        .unwrap_or_else(|| self.materialize(field.value, state));
                }
                // Dictionary subscripts read entries, including names that happen
                // to coincide with builtin methods.
                if !matches!(self.modules[m].hir.node(n).form, Form::Member { .. }) {
                    return result;
                }
                if let Some(symbol) = self.member_symbol(m, n, &info.ty, &name) {
                    result = self.external_value(&symbol, state);
                    if receiver.object.is_some()
                        && symbol.signature.is_some()
                        && !Self::preserves_aliases(&symbol)
                    {
                        // A bound method carries its receiver just as a closure
                        // carries its captured values. Reading it does not call it.
                        result.captures = Some(Arc::new([receiver]));
                    }
                }
                if name == "next"
                    && let Some(SourceShape::Generator {
                        element,
                        result: returned,
                    }) = &info.shape
                {
                    let item = self.join(element.clone(), returned.clone());
                    let item = self.join(item, self.leaf(TypeHint::Null));
                    let done = self.leaf(TypeHint::Bool);
                    let pair = Arc::new(SourceType {
                        ty: TypeHint::Tuple(vec![TypeHint::Bool, item.ty.clone()]),
                        shape: Some(SourceShape::Tuple(vec![done, item].into())),
                        ..SourceType::new(TypeHint::Any)
                    });
                    result.info = Arc::new(SourceType {
                        call_result: Some(pair),
                        ..(*result.info).clone()
                    });
                    if let Some(external) = self.facts[m]
                        .external
                        .get(&n)
                        .cloned()
                        .or_else(|| self.external(m, n))
                    {
                        let mut external = (*external).clone();
                        external.source_type = Some(result.info.clone());
                        self.facts[m].external.insert(n, Arc::new(external));
                    }
                }
            }
            Key::Index(_) if matches!(&info.ty, TypeHint::Named(name) if name == crate::type_names::BYTES) =>
            {
                result = Value::plain(self.leaf(TypeHint::Int));
            }
            Key::Index(index)
                if matches!(info.shape, Some(SourceShape::Tuple(_)))
                    || info.element().is_some() =>
            {
                result = self.subscript(&receiver, index, state).unwrap_or_else(|| {
                    self.materialize(
                        info.element()
                            .cloned()
                            .unwrap_or_else(|| self.unknown.clone()),
                        state,
                    )
                });
            }
            Key::Index(_) => {}
        }
        result
    }

    fn member_symbol(
        &mut self,
        m: usize,
        node: NodeId,
        ty: &TypeHint,
        key: &str,
    ) -> Option<Arc<ExternalSymbol>> {
        let symbol = if let TypeHint::Named(name) = ty
            && let Some(member) = self.resolver.resolve_type_member(name, key)
        {
            member.symbol
        } else if let Some(symbol) = self.external(m, node) {
            return Some(symbol);
        } else {
            builtin_catalog()
                .exact_members(ty)?
                .members
                .iter()
                .find(|member| member.symbol.name == key)?
                .symbol
                .clone()
        };
        let symbol = Arc::new(symbol);
        self.facts[m].external.insert(node, symbol.clone());
        Some(symbol)
    }
    fn field_info(&mut self, info: &SourceType, key: &str) -> Option<SourceMember> {
        if let Some(SourceShape::Record(fields)) = &info.shape {
            if !self.charge(fields.len()) {
                return None;
            }
            return fields.iter().find(|field| field.name == key).cloned();
        }
        None
    }
    pub(super) fn member_value(
        &mut self,
        value: &Value,
        key: &str,
        state: &mut State,
        depth: usize,
    ) -> Option<Value> {
        if depth >= self.limits.max_depth || !self.charge(1) {
            return None;
        }
        let id = value.object?;
        if let Object::Record(fields) = &state.objects[id] {
            if !self.charge(fields.len()) {
                return None;
            }
            return fields
                .iter()
                .find(|field| field.name == key)
                .map(|field| field.value.clone());
        }
        let Object::Alternatives(values) = &state.objects[id] else {
            return None;
        };
        if !self.charge(values.len()) {
            return None;
        }
        let values = values.clone();
        let mut candidates = Vec::new();
        for value in values {
            if let Some(value) = self.member_value(&value, key, state, depth + 1) {
                candidates.push(value);
            }
        }
        (!candidates.is_empty())
            .then(|| state.object(self.unknown.clone(), Object::Alternatives(candidates)))
    }
    pub(super) fn subscript(
        &mut self,
        value: &Value,
        index: Option<usize>,
        state: &mut State,
    ) -> Option<Value> {
        let id = value.object?;
        let Object::Array { values, exact } = &state.objects[id] else {
            return None;
        };
        if *exact && let Some(index) = index {
            return values.get(index).cloned();
        }
        if !self.charge(values.len()) {
            return None;
        }
        let values = values.clone();
        Some(state.object(self.unknown.clone(), Object::Alternatives(values)))
    }

    pub(super) fn assign(
        &mut self,
        m: usize,
        target: NodeId,
        operator: K,
        right: NodeId,
        state: &mut State,
        depth: usize,
    ) {
        let location = self.location(m, target, state, depth);
        let previous = (operator != K::Eq).then(|| {
            let value = match &location {
                Location::Symbol(id) => Some(self.symbol(m, *id, state)),
                Location::Slot {
                    receiver,
                    key: Key::Field(name),
                } => self.member_value(receiver, name, state, 0),
                Location::Slot {
                    receiver,
                    key: Key::Index(index),
                } => self.subscript(receiver, *index, state),
                Location::Unknown => None,
            };
            value
                .map(|value| self.snapshot(&value, state))
                .unwrap_or_else(|| self.unknown.clone())
        });
        let mut value = self.visit(m, right, state, depth);
        if let Some(previous) = previous {
            let rhs = self.snapshot(&value, state);
            value = Value::plain(self.compound(operator, &previous, &rhs));
        }
        match location {
            Location::Symbol(id) => {
                state.bindings.insert(id, value);
            }
            Location::Slot { receiver, key } => {
                self.write_slot(m, target, receiver, key, value, state)
            }
            Location::Unknown => {}
        }
    }

    fn write_slot(
        &mut self,
        m: usize,
        target: NodeId,
        receiver: Value,
        key: Key<'_>,
        value: Value,
        state: &mut State,
    ) {
        let Some(id) = receiver.object else {
            return;
        };
        if state.opaque.contains(&id) {
            self.invalidated(&value, state);
            return;
        }
        match (&mut state.objects[id], key) {
            (Object::Record(fields), Key::Field(name)) => {
                if !self.charge(fields.len()) {
                    return;
                }
                if let Some(field) = fields.iter_mut().find(|field| field.name == name.as_ref()) {
                    field.value = value;
                } else {
                    let node = self.modules[m].hir.node(target);
                    let range = match node.form {
                        Form::Member { key, .. } => key.span,
                        _ => node.span,
                    };
                    fields.push(Field {
                        name: name.into_owned(),
                        value,
                        definition: SourceDefinition {
                            module: self.module_names[m].clone(),
                            range,
                        },
                    });
                }
            }
            (
                Object::Array {
                    values,
                    exact: true,
                },
                Key::Index(Some(index)),
            ) if index < values.len() => {
                values[index] = value;
            }
            _ => {
                self.invalidated(&receiver, state);
                return;
            }
        }
        self.changed(state);
    }
}
