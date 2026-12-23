//! Calls expand sequences positionally and own dictionary entries by name.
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
    fn suggest_argument_names(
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
                crate::semantic::forms::integer_literal(self.out.hir.text(token.span))
                    .map(Const::Int)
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
        // An ordinary dictionary alias can be adopted by a model later.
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
        let mut slots = ArgumentSlots::default();
        for part in arguments.into_iter().chain(trailing) {
            if self.kind(part) == HirKind::Children {
                let name = self.intern_name("children");
                if let Some(&index) = signature.named.get(&name)
                    && values.insert(index, part).is_some()
                {
                    return None;
                }
                continue;
            }
            for argument in self.children(part) {
                if !self.budget(argument) {
                    return None;
                }
                let (index, value) = match self.out.hir.node(argument).form {
                    Form::Argument { name, value } => {
                        (signature.index(slots.argument(name))?, value)
                    }
                    Form::Spread { .. } => {
                        let _ = slots.spread(&self.out.types[self.ty(argument).0 as usize])?;
                        continue;
                    }
                    _ => return None,
                };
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
                // A tuple element occupies this slot but has no individual source
                // argument from which to prove a constant.
                None if index < slots.next_position()? => return None,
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
        allow_dict: bool,
    ) -> bool {
        if !self.budget(node) {
            return true;
        }
        match &self.out.types[ty.0 as usize] {
            Type::Any | Type::Named(_) | Type::Array | Type::TypedArray(_) | Type::Tuple(_) => true,
            Type::Dict => allow_dict,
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
                    if self.spread_type_possible(node, child, allow_dict) {
                        return true;
                    }
                }
                false
            }
            _ => false,
        }
    }

    /// A tuple owns one expression but supplies multiple values. Check each
    /// value as it is encountered, without copying the expanded argument list.
    fn check_supplied(
        &mut self,
        arguments: Option<NodeId>,
        trailing: Option<NodeId>,
        mut check: impl FnMut(&mut Self, NodeId, ArgumentSlot, TypeId),
    ) -> Option<ArgumentSlots> {
        let mut slots = ArgumentSlots::default();
        if let Some(arguments) = arguments {
            for arg in self.children(arguments) {
                let ty = self.ty(arg);
                match self.out.hir.node(arg).form {
                    Form::Argument { name, .. } => {
                        if !self.budget(arg) {
                            return None;
                        }
                        check(self, arg, slots.argument(name), ty);
                    }
                    Form::Spread { .. } => {
                        let Some(elements) = slots.spread(&self.out.types[ty.0 as usize]) else {
                            if !self.budget(arg) {
                                return None;
                            }
                            continue;
                        };
                        if !self.charge_work(arg, elements.len()) {
                            return None;
                        }
                        for (offset, slot) in elements.enumerate() {
                            if !self.budget(arg) {
                                return None;
                            }
                            let Type::Tuple(types) = &self.out.types[ty.0 as usize] else {
                                unreachable!()
                            };
                            let element = types[offset];
                            check(self, arg, slot, element);
                        }
                    }
                    _ => {}
                }
            }
        }
        if let Some(children) = trailing {
            if !self.budget(children) {
                return None;
            }
            let slot = ArgumentSlot::Named(self.intern_name("children"));
            check(self, children, slot, ARRAY);
        }
        (!self.exhausted).then_some(slots)
    }

    /// Function types have no names, defaults, or rest parameters. An unknown
    /// spread hides exact positions but cannot reduce the known arity.
    fn validate_positional_call(
        &mut self,
        call: NodeId,
        callable: TypeId,
        arguments: Option<NodeId>,
        trailing: Option<NodeId>,
    ) {
        let mut supplied = 0usize;
        let Some(slots) = self.check_supplied(arguments, trailing, |binder, arg, slot, actual| {
            if matches!(slot, ArgumentSlot::Named(_)) {
                binder.error(
                    D::InvalidCall,
                    binder.span(arg),
                    "function types take positional arguments",
                );
                return;
            }
            supplied += 1;
            let Type::Callable(parameters, _) = &binder.out.types[callable.0 as usize] else {
                unreachable!()
            };
            if let ArgumentSlot::Positional(index) = slot
                && let Some(&expected) = parameters.get(index)
            {
                binder.require(arg, actual, expected, "call argument");
            }
        }) else {
            return;
        };
        let Type::Callable(parameters, _) = &self.out.types[callable.0 as usize] else {
            unreachable!()
        };
        if supplied > parameters.len() {
            self.error(
                D::InvalidCall,
                self.span(call),
                "too many positional arguments",
            );
        } else if slots.next_position().is_some() && supplied < parameters.len() {
            self.error(
                D::InvalidCall,
                self.span(call),
                "missing required positional argument",
            );
        }
    }

    pub(super) fn validate_call(&mut self, call: &CallSite) {
        let Form::Call {
            callee,
            arguments,
            children: trailing,
            ..
        } = self.out.hir.node(call.node).form
        else {
            return;
        };
        if let Some(callable) = self.callable_type(self.ty(callee)) {
            return self.validate_positional_call(call.node, callable, arguments, trailing);
        }
        let Some(signature) = self.checked_signature(call, callee) else {
            if let Some(arguments) = arguments {
                self.admit_named_tail(arguments, trailing.is_some(), None);
            }
            return;
        };
        let mut used = HashSet::new();
        let mut unknown = Vec::new();
        let mut required_supplied = 0;
        let Some(slots) = self.check_supplied(arguments, trailing, |binder, arg, slot, actual| {
            if let Some(index) = signature.index(slot) {
                let parameter = &signature.parameters[index];
                if parameter.rest {
                    return;
                }
                if !used.insert(index) {
                    binder.error(
                        D::InvalidCall,
                        binder.span(arg),
                        "parameter supplied more than once",
                    );
                } else if parameter.required {
                    required_supplied += 1;
                }
                binder.require(arg, actual, parameter.ty, "call argument");
            } else if let ArgumentSlot::Named(name) = slot {
                if binder.diagnostics.len() >= binder.options.limits.max_diagnostics.max(1) {
                    return;
                }
                let range = match binder.out.hir.node(arg).form {
                    Form::Argument {
                        name: Some(token), ..
                    } => {
                        unknown.push(binder.diagnostics.len());
                        token.span
                    }
                    // A trailing block supplies children without a name to edit.
                    _ => binder.span(arg),
                };
                binder.error(
                    D::InvalidCall,
                    range,
                    format!("unknown named argument `{}`", binder.out.hir.name(name)),
                );
            } else if let ArgumentSlot::Positional(_) = slot {
                binder.error(
                    D::InvalidCall,
                    binder.span(arg),
                    "too many positional arguments",
                );
            }
        }) else {
            return;
        };
        if slots.next_position().is_none() {
            if let Some(arguments) = arguments {
                self.admit_named_tail(arguments, trailing.is_some(), Some((&signature, used)));
            }
            return;
        }
        // Only now do we know which parameters later arguments have supplied.
        if !unknown.is_empty() {
            self.suggest_argument_names(&signature, &mut used, &unknown);
        }
        if required_supplied < signature.required.len() {
            if !self.charge_work(call.node, signature.required.len()) {
                return;
            }
            for &i in &signature.required {
                if !used.contains(&i) {
                    self.error(
                        D::InvalidCall,
                        self.span(call.node),
                        format!(
                            "missing required argument {}",
                            self.out.hir.name(signature.parameters[i].name)
                        ),
                    );
                    if self.diagnostics.len() >= self.options.limits.max_diagnostics.max(1) {
                        break;
                    }
                }
            }
        }
    }

    /// A failed proof keeps runtime binding, including any catchable fault
    /// after the arguments and trailing children have run.
    fn admit_named_tail(
        &mut self,
        arguments: NodeId,
        trailing_children: bool,
        mut checked: Option<(&CheckedSignature, HashSet<usize>)>,
    ) {
        let hir = &self.out.hir;
        if !matches!(
            hir.node(arguments).form,
            Form::Arguments(ArgumentLayout::Dynamic)
        ) {
            return;
        }
        let Some(tail) = hir.children(arguments).next_back() else {
            return;
        };
        let Form::Spread { value: object } = hir.node(tail).form else {
            return;
        };
        if hir.node(object).kind != HirKind::Object {
            return;
        }
        let work = hir
            .elements(arguments)
            .len()
            .saturating_add(hir.elements(object).len())
            .saturating_add(
                checked
                    .as_ref()
                    .map_or(0, |(signature, _)| signature.required.len()),
            );
        if !self.charge_work(arguments, work) {
            return;
        }
        // A resolved signature already has the occupied slots. Only dynamic
        // callees need a separate set of source names.
        let mut names = HashSet::new();
        let mut count = 0u32;
        let hir = &self.out.hir;
        for argument in hir.children(arguments).take_while(|&id| id != tail) {
            let Form::Argument { name, value } = hir.node(argument).form else {
                return;
            };
            if hir.node(value).kind == HirKind::Error {
                return;
            }
            if checked.is_none()
                && let Some(token) = name
                && token.name.is_none_or(|id| !names.insert(id))
            {
                return;
            }
            count += 1;
        }
        for field in hir.children(object) {
            let Form::Field {
                key: FieldKey::Name(key),
                value,
            } = hir.node(field).form
            else {
                return;
            };
            let Some(name) = key.name else {
                return;
            };
            if hir.node(value).kind == HirKind::Error
                || (trailing_children && hir.name(name) == "children")
            {
                return;
            }
            let unique = match &mut checked {
                Some((signature, used)) => signature
                    .named
                    .get(&name)
                    .is_some_and(|&slot| used.insert(slot)),
                None => names.insert(name),
            };
            if !unique {
                return;
            }
            count += 1;
        }
        if let Some((signature, used)) = checked
            && !signature.required.iter().all(|slot| used.contains(slot))
        {
            return;
        }
        self.out.hir.nodes[arguments.0 as usize].form = Form::Arguments(ArgumentLayout::Direct {
            count,
            named_tail: Some(object),
        });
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
                "call spread requires array, tuple or dict",
            );
        } else if !matches!(
            self.out.types[ty.0 as usize],
            Type::Array | Type::TypedArray(_) | Type::Tuple(_)
        ) {
            self.check(node, RuntimeChecks::TYPE);
        }
    }
}
