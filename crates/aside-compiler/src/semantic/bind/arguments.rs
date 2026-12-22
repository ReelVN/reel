//! Calls expand sequences positionally and own table entries by name.
use super::*;

// Compare Unicode scalars without allocating a distance matrix. After the
// first mismatch, a single insertion, deletion, replacement or swap must
// leave identical suffixes.
fn one_edit_apart(typed: &str, expected: &str) -> bool {
    let mut left = typed.chars();
    let mut right = expected.chars();
    loop {
        match (left.next(), right.next()) {
            (Some(a), Some(b)) if a == b => continue,
            (Some(a), Some(b)) => {
                let left = left.as_str();
                let right = right.as_str();
                let after_b = left.strip_prefix(b);
                let after_a = right.strip_prefix(a);
                return left == right
                    || after_b == Some(right)
                    || after_a == Some(left)
                    || (after_b.is_some() && after_b == after_a);
            }
            (Some(_), None) => return left.next().is_none(),
            (None, Some(_)) => return right.next().is_none(),
            (None, None) => return false,
        }
    }
}

impl Binder<'_> {
    pub(super) fn suggest_argument_names(
        &mut self,
        signature: &CheckedSignature,
        used: &mut HashSet<usize>,
        unknown: &[usize],
    ) {
        let mut suggestions = HashMap::new();
        for &diagnostic in unknown {
            let range = self.diagnostics[diagnostic].range;
            // Spelling help is optional. Cap the scan per diagnostic, even
            // when the caller did not set a work limit.
            let work = signature
                .parameters
                .len()
                .saturating_mul(usize::from(range.len()).saturating_add(1));
            if work > 16 * 1024 || work > self.options.limits.max_work.saturating_sub(self.work) {
                continue;
            }
            self.charge_at(range, work);
            let typed = self.out.hir.text(range);
            if typed.chars().nth(1).is_none() {
                continue;
            }
            let mut matches = signature
                .parameters
                .iter()
                .enumerate()
                .filter(|(i, parameter)| {
                    if parameter.rest || used.contains(i) {
                        return false;
                    }
                    let name = self.out.hir.name(parameter.name);
                    name.chars().nth(1).is_some()
                        && one_edit_apart(typed, name)
                        && K::keyword(name) == K::Ident
                        && crate::lexer::valid_identifier(name)
                });
            let Some((index, _)) = matches.next() else {
                continue;
            };
            if matches.next().is_none() {
                // Two misspellings must not both claim the same parameter.
                suggestions
                    .entry(index)
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(diagnostic));
            }
        }
        for (index, diagnostic) in suggestions {
            let Some(diagnostic) = diagnostic else {
                continue;
            };
            let name = self.out.hir.name(signature.parameters[index].name);
            let diagnostic = &mut self.diagnostics[diagnostic];
            diagnostic
                .message
                .push_str(&format!(". Did you mean `{name}`?"));
            diagnostic.fix = Some(crate::Fix {
                range: diagnostic.range,
                replacement: name.to_owned(),
            });
            // Keep the call invalid, but do not repeat the same typo as a
            // missing required argument on the entire call.
            used.insert(index);
        }
    }

    fn source_constant(&self, node: NodeId) -> Option<aside_vm::bytecode::Const> {
        use aside_vm::bytecode::Const;
        if let Some(value) = self.constant_bool(node) {
            return Some(Const::Bool(value));
        }
        match self.out.hir.node(node).form {
            Form::Single { child } => self.source_constant(child),
            Form::Literal { token } if token.kind == K::Null => Some(Const::Null),
            Form::Literal { token } if token.kind == K::Number => {
                let text = self.out.hir.text(token.span).replace('_', "");
                let (radix, digits) = match text.get(..2) {
                    Some("0x" | "0X") => (16, &text[2..]),
                    Some("0o" | "0O") => (8, &text[2..]),
                    Some("0b" | "0B") => (2, &text[2..]),
                    _ => (10, text.as_str()),
                };
                i64::from_str_radix(digits, radix).ok().map(Const::Int)
            }
            _ => None,
        }
    }

    pub(super) fn check_bind_arguments(&mut self, call: NodeId, arguments: Option<NodeId>) {
        let args = arguments
            .map(|node| self.children(node))
            .unwrap_or_default();
        for &arg in args.iter().skip(1) {
            if !matches!(
                self.out.hir.node(arg).form,
                Form::Argument { name: Some(_), .. }
            ) {
                self.error(
                    D::InvalidCall,
                    self.span(arg),
                    "bind expects named arguments after the property, such as scale: 2",
                );
            }
        }
        let Some(Form::Argument { name: None, value }) =
            args.first().map(|&arg| self.out.hir.node(arg).form)
        else {
            self.error(
                D::InvalidCall,
                self.span(call),
                "bind requires a positional property location",
            );
            return;
        };
        if !matches!(
            self.out.hir.node(value).form,
            Form::Member { .. } | Form::Index { .. }
        ) {
            self.error(
                D::TypeMismatch,
                self.span(value),
                "bind requires an observable property location",
            );
            return;
        }
        // An ordinary table alias can be adopted by a model later.
        // Observable identity is therefore checked at execution time.
        self.check(value, RuntimeChecks::PROPERTY);
        if args.len() > 1
            && !self.compatible(self.ty(value), INT)
            && !self.compatible(self.ty(value), FLOAT)
        {
            self.error(
                D::TypeMismatch,
                self.span(value),
                "bind with scale or offset requires a numeric property",
            );
        }
    }

    /// Resolve registered result metadata with the ordinary cached argument binder.
    /// Calls without metadata do not allocate a binding map.
    pub(super) fn specialized_call_result(
        &mut self,
        call: &CallSite,
        callee: NodeId,
        arguments: Option<NodeId>,
        trailing: Option<NodeId>,
        external: &ExternalSignature,
    ) -> Option<TypeId> {
        if external.result_cases.is_empty() && external.result_parameter.is_none() {
            return None;
        }
        let signature = self.checked_signature(call, callee)?;
        let mut values = HashMap::new();
        let mut position = 0;
        for part in arguments.into_iter().chain(trailing) {
            if self.kind(part) == HirKind::Children {
                let name = self.intern_name("children");
                if let Some(&index) = signature.named.get(&name) {
                    values.insert(index, part);
                }
                continue;
            }
            for argument in self.children(part) {
                if !self.budget(argument) {
                    return None;
                }
                let Form::Argument { name, value } = self.out.hir.node(argument).form else {
                    return None;
                };
                let index = if let Some(name) = name {
                    signature.named.get(&name.name?).copied()
                } else {
                    let index = position;
                    position += 1;
                    (index < signature.parameters.len()).then_some(index)
                };
                let index = index?;
                if values.insert(index, value).is_some() {
                    return None;
                }
            }
        }
        for case in &external.result_cases {
            if !self.budget(call.node) {
                return None;
            }
            let name = self.intern_name(&case.parameter);
            let index = *signature.named.get(&name)?;
            match values.get(&index) {
                Some(&value) => {
                    if self.source_constant(value)? == case.equals {
                        return Some(self.hint(&case.result));
                    }
                }
                None if case.when_omitted => return Some(self.hint(&case.result)),
                _ => {}
            }
        }
        let (parameter, callback) = match external.result_parameter.as_ref()? {
            ExternalResultParameter::Value(name) => (name, false),
            ExternalResultParameter::Callback(name) => (name, true),
        };
        let name = self.intern_name(parameter);
        let index = signature.named.get(&name)?;
        let value = *values.get(index)?;
        let ty = self.ty(value);
        if !callback {
            return Some(ty);
        }
        match self.out.types[ty.0 as usize] {
            Type::Function(function) | Type::BoundMethod(function) => {
                let function = &self.out.functions[function.0 as usize];
                if function.kind != FunctionKind::Plain {
                    return None;
                }
                let (body, result) = (function.body, function.return_type);
                if result != ANY {
                    return Some(result);
                }
                if self.kind(value) != HirKind::Closure || !self.falls_through(body) {
                    return None;
                }
                let mut pending = vec![body];
                while let Some(node) = pending.pop() {
                    if !self.budget(node) || self.kind(node) == HirKind::Return {
                        return None;
                    }
                    if !matches!(self.kind(node), HirKind::Function | HirKind::Closure) {
                        pending.extend(self.children(node));
                    }
                }
                Some(self.ty(body))
            }
            _ => None,
        }
    }
    pub(super) fn spread_type_possible(
        &mut self,
        node: NodeId,
        ty: TypeId,
        allow_table: bool,
    ) -> bool {
        if !self.budget(node) {
            return true;
        }
        match &self.out.types[ty.0 as usize] {
            Type::Any | Type::Named(_) | Type::Array | Type::TypedArray(_) | Type::Tuple(_) => true,
            Type::Table => allow_table,
            Type::Union(types) => {
                let count = types.len();
                if !self.charge_work(node, count) {
                    return true;
                }
                for i in 0..count {
                    let Type::Union(types) = &self.out.types[ty.0 as usize] else {
                        unreachable!()
                    };
                    let child = types[i];
                    if self.spread_type_possible(node, child, allow_table) {
                        return true;
                    }
                }
                false
            }
            _ => false,
        }
    }

    pub(super) fn check_argument_spread(&mut self, node: NodeId) {
        // Terminal transfers have no value to expand; their inferred null is
        // only a placeholder, not a source value supplied to ArgsSpread.
        if let Form::Spread { value } = self.out.hir.node(node).form
            && !self.falls_through(value)
        {
            return;
        }
        let ty = self.ty(node);
        if !self.spread_type_possible(node, ty, true) {
            self.error(
                D::TypeMismatch,
                self.span(node),
                "call spread requires array, tuple or table",
            );
        } else if !matches!(
            self.out.types[ty.0 as usize],
            Type::Array | Type::TypedArray(_) | Type::Tuple(_)
        ) {
            self.check(node, RuntimeChecks::TYPE);
        }
    }
}
