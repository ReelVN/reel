//! Expression evaluation for source type inference.
use super::*;

impl Inference<'_> {
    pub(super) fn visit(&mut self, m: usize, n: NodeId, state: &mut State, depth: usize) -> Value {
        if self.visiting >= self.limits.max_depth {
            return Value::plain(self.unknown.clone());
        }
        self.visiting += 1;
        let result = self.visit_inner(m, n, state, depth);
        self.visiting -= 1;
        result
    }
    fn visit_inner(&mut self, m: usize, n: NodeId, state: &mut State, depth: usize) -> Value {
        if !state.live || !self.charge(1) || depth >= self.limits.max_depth {
            return Value::plain(self.unknown.clone());
        }
        let module = &self.modules[m];
        let form = module.hir.node(n).form;
        let kind = module.hir.node(n).kind;
        let base = self.base(m, n);
        if !self.charge(module.hir.elements(n).len()) {
            return Value::plain(self.unknown.clone());
        }
        let mut result = Value::plain(base.clone());
        match form {
            Form::Function { .. } => {
                if kind == HirKind::Closure
                    && let Some(function) = module.facts[n.0 as usize].function
                {
                    result = Value {
                        info: self.callable(m, function),
                        object: None,
                        captures: self.captured(m, function, state),
                    };
                }
            }
            Form::Name { .. } => {
                if let Some(external) = self.external(m, n) {
                    result = self.external_value(&external, state);
                } else if let Some(id) = module.facts[n.0 as usize].symbol {
                    result = self.symbol(m, id, state);
                    if module.facts[n.0 as usize].ty != module.symbols[id.0 as usize].ty
                        && result.object.is_none()
                        && base.ty != TypeHint::Any
                    {
                        result.info = base;
                    }
                }
            }
            Form::Binding {
                pattern,
                initializer,
                ..
            } => {
                let value = initializer
                    .map(|node| self.visit(m, node, state, depth + 1))
                    .unwrap_or_else(|| Value::plain(self.unknown.clone()));
                self.bind_pattern(m, pattern, value, state);
            }
            Form::Block { tail } => {
                for child in module.hir.children(n) {
                    if self.exhausted {
                        return Value::plain(self.unknown.clone());
                    }
                    let value = self.visit(m, child, state, depth + 1);
                    if Some(child) == tail {
                        result = value;
                    }
                    if !state.live {
                        break;
                    }
                }
            }
            Form::Statement {
                expression,
                terminated,
            } => {
                let value = self.visit(m, expression, state, depth + 1);
                if !terminated {
                    result = value;
                }
            }
            Form::Single { child } if kind == HirKind::Loop => {
                let Some(before) = self.clone_state(state) else {
                    return Value::plain(self.unknown.clone());
                };
                self.visit(m, child, state, depth + 1);
                let changes = self.loop_changes(&before, state);
                state.live = self.has_break(m, n);
                self.widen_loop(m, child, changes, state);
            }
            Form::Single { child }
            | Form::Spread { value: child }
            | Form::Argument { value: child, .. } => {
                result = self.visit(m, child, state, depth + 1);
            }
            Form::Modified { declaration, .. } => {
                result = self.visit(m, declaration, state, depth + 1);
            }
            Form::Member { .. } | Form::Index { .. } => {
                result = self.read_access(m, n, state, depth + 1, base);
            }
            Form::Call {
                callee,
                arguments,
                children: trailing,
                ..
            } => {
                let callable = self.visit(m, callee, state, depth + 1);
                let mut supplied = Vec::new();
                for argument in arguments
                    .into_iter()
                    .flat_map(|node| module.hir.children(node))
                    .chain(trailing)
                {
                    supplied.push(self.visit(m, argument, state, depth + 1));
                }
                if let Some(info) = &callable.info.call_result {
                    result = self.materialize(info.clone(), state);
                }
                self.apply_call(m, callee, arguments, callable, supplied, state);
                if base.ty != TypeHint::Any
                    && result.info.ty != base.ty
                    && !matches!(result.info.shape, Some(SourceShape::Tuple(_)))
                {
                    result.info = Arc::new(SourceType {
                        ty: base.ty.clone(),
                        ..(*result.info).clone()
                    });
                }
            }
            Form::Transfer { value, .. } => {
                let value = value
                    .map(|node| self.visit(m, node, state, depth + 1))
                    .unwrap_or_else(|| Value::plain(self.leaf(TypeHint::Null)));
                if kind == HirKind::Return {
                    let value = self.snapshot(&value, state);
                    state.returns.push(value);
                }
                if kind == HirKind::Yield {
                    let info = self.snapshot(&value, state);
                    state.yields.push(info);
                    self.invalidated(&value, state);
                    result = Value::plain(self.leaf(TypeHint::Null));
                } else {
                    state.live = false;
                }
            }
            Form::Binary {
                left,
                operator,
                right,
            } if kind == HirKind::Assignment => {
                self.assign(m, left, operator.kind, right, state, depth + 1);
            }
            Form::Binary {
                left,
                operator,
                right,
            } => {
                let a = self.visit(m, left, state, depth + 1);
                let b = self.visit(m, right, state, depth + 1);
                if result.info.ty == TypeHint::Any
                    && matches!(
                        operator.kind,
                        K::Plus
                            | K::Minus
                            | K::Star
                            | K::Slash
                            | K::Percent
                            | K::Shl
                            | K::Shr
                            | K::Amp
                            | K::Pipe
                            | K::Caret
                    )
                {
                    let a = self.snapshot(&a, state);
                    let b = self.snapshot(&b, state);
                    let kind = if operator.kind == K::Plus {
                        K::PlusEq
                    } else {
                        operator.kind
                    };
                    result = Value::plain(self.compound(kind, &a, &b));
                }
            }
            Form::Condition {
                pattern,
                condition,
                body,
                otherwise,
            } => {
                let input = self.visit(m, condition, state, depth + 1);
                let Some(mut yes) = self.clone_state(state) else {
                    return Value::plain(self.unknown.clone());
                };
                if let Some(pattern) = pattern
                    && module.hir.node(pattern).kind == HirKind::NamePattern
                {
                    self.bind_pattern(m, pattern, input, &mut yes);
                }
                let a = self.visit(m, body, &mut yes, depth + 1);
                let Some(mut no) = self.clone_state(state) else {
                    return Value::plain(self.unknown.clone());
                };
                let b = otherwise
                    .map(|node| self.visit(m, node, &mut no, depth + 1))
                    .unwrap_or_else(|| Value::plain(self.leaf(TypeHint::Null)));
                if kind == HirKind::While {
                    let changes = self.loop_changes(state, &yes);
                    let _ = self.merge_states(state, yes, no, None);
                    self.widen_loop(m, body, changes, state);
                    result = self.materialize(base, state);
                } else {
                    result = self
                        .merge_states(state, yes, no, Some((a, b)))
                        .unwrap_or_else(|| Value::plain(self.unknown.clone()));
                }
            }
            Form::For {
                index,
                pattern,
                source,
                body,
                ..
            } => {
                let values = self.visit(m, source, state, depth + 1);
                let info = self.snapshot(&values, state);
                let value = self.subscript(&values, None, state).unwrap_or_else(|| {
                    self.materialize(
                        info.element()
                            .cloned()
                            .unwrap_or_else(|| self.unknown.clone()),
                        state,
                    )
                });
                if let Some(index) = index {
                    self.bind_pattern(m, index, Value::plain(self.leaf(TypeHint::Int)), state);
                }
                self.bind_pattern(m, pattern, value, state);
                let Some(before) = self.clone_state(state) else {
                    return Value::plain(self.unknown.clone());
                };
                let Some(mut after) = self.clone_state(state) else {
                    return Value::plain(self.unknown.clone());
                };
                self.visit(m, body, &mut after, depth + 1);
                let changes = self.loop_changes(&before, &after);
                let _ = self.merge_states(state, before, after, None);
                self.widen_loop(m, body, changes, state);
                state.live = true;
            }
            Form::Try { .. } | Form::Match { .. } => {
                // Exceptional and pattern-dependent paths retain the bound HIR
                // contract until their separate flows can be proven together.
                let returns = state.returns.len();
                for child in module.hir.children(n) {
                    state.live = true;
                    self.visit(m, child, state, depth + 1);
                    if self.exhausted {
                        return Value::plain(self.unknown.clone());
                    }
                }
                if state.returns.len() != returns {
                    state.returns.push(self.unknown.clone());
                }
                state.live = true;
                if !self.charge(state.bindings.len()) {
                    return Value::plain(self.unknown.clone());
                }
                let values: Vec<_> = state.bindings.values().cloned().collect();
                for value in values {
                    self.invalidated(&value, state);
                }
                for value in state.bindings.values_mut() {
                    value.info = self.unknown.clone();
                }
                result = Value::plain(self.unknown.clone());
            }
            _ if kind == HirKind::Object => {
                let mut fields = Vec::new();
                let mut positions = HashMap::new();
                for child in module.hir.children(n) {
                    if self.exhausted {
                        return Value::plain(self.unknown.clone());
                    }
                    if let Form::Field { key, value } = module.hir.node(child).form {
                        let (name, range) = match key {
                            FieldKey::Name(token) => {
                                (Some(module.hir.text(token.span).to_owned()), token.span)
                            }
                            FieldKey::Expression(node) => {
                                self.visit(m, node, state, depth + 1);
                                (self.static_key(m, node), module.hir.node(node).span)
                            }
                        };
                        let value = self.visit(m, value, state, depth + 1);
                        let field_info = self.snapshot(&value, state);
                        self.facts[m].values[child.0 as usize] = Some(field_info);
                        if let Some(name) = name {
                            let definition = SourceDefinition {
                                module: self.module_names[m].clone(),
                                range,
                            };
                            self.facts[m].definitions.insert(child, definition.clone());
                            Self::insert_field(
                                &mut fields,
                                &mut positions,
                                Field {
                                    name,
                                    value,
                                    definition,
                                },
                            );
                            continue;
                        }
                    } else {
                        let spread_value = self.visit(m, child, state, depth + 1);
                        if let Some(id) = spread_value.object
                            && let Object::Record(members) = &state.objects[id]
                        {
                            if !self.charge(members.len()) {
                                return Value::plain(self.unknown.clone());
                            }
                            for field in members {
                                Self::insert_field(&mut fields, &mut positions, field.clone());
                            }
                            continue;
                        }
                        let spread = self.snapshot(&spread_value, state);
                        if let Some(SourceShape::Record(members)) = &spread.shape {
                            for field in members {
                                if !self.charge(1) {
                                    return Value::plain(self.unknown.clone());
                                }
                                let value = self
                                    .member_value(&spread_value, &field.name, state, 0)
                                    .unwrap_or_else(|| {
                                        self.materialize(field.value.clone(), state)
                                    });
                                Self::insert_field(
                                    &mut fields,
                                    &mut positions,
                                    Field {
                                        name: field.name.clone(),
                                        value,
                                        definition: field.definition.clone(),
                                    },
                                );
                            }
                            continue;
                        }
                    }
                    // An unknown key or spread may replace any earlier entry.
                    if !self.charge(fields.len()) {
                        return Value::plain(self.unknown.clone());
                    }
                    for field in &mut fields {
                        field.value = Value::plain(self.unknown.clone());
                    }
                }
                result = state.object(self.leaf(TypeHint::Dict), Object::Record(fields));
            }
            _ if matches!(kind, HirKind::Array | HirKind::Tuple) => {
                let mut values = Vec::new();
                let mut exact = true;
                for child in module.hir.children(n) {
                    if self.exhausted {
                        return Value::plain(self.unknown.clone());
                    }
                    let value = self.visit(m, child, state, depth + 1);
                    if module.hir.node(child).kind == HirKind::Spread {
                        if let Some(id) = value.object
                            && let Object::Array {
                                values: items,
                                exact: known,
                            } = &state.objects[id]
                        {
                            if !self.charge(items.len()) {
                                return Value::plain(self.unknown.clone());
                            }
                            values.extend(items.iter().cloned());
                            exact &= *known;
                        } else {
                            values.push(Value::plain(self.unknown.clone()));
                            exact = false;
                        }
                    } else {
                        values.push(value);
                    }
                }
                let ty = if kind == HirKind::Tuple {
                    // The shape is a shared DAG. An owned TypeHint tuple tree
                    // would expand aliases such as t=(previous,previous).
                    TypeHint::Named("tuple".into())
                } else {
                    TypeHint::Array
                };
                result = state.object(self.leaf(ty), Object::Array { values, exact });
            }
            _ => {
                for child in module.hir.children(n) {
                    self.visit(m, child, state, depth + 1);
                }
            }
        }
        if self.exhausted {
            return Value::plain(self.unknown.clone());
        }
        let info = self.snapshot(&result, state);
        self.facts[m].values[n.0 as usize] = Some(info);
        result
    }
}
