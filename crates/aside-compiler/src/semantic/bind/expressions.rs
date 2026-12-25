//! Expression binding and type propagation.
use super::*;

impl Binder<'_> {
    pub(super) fn visit(&mut self, n: NodeId, ctx: &Context) -> TypeId {
        self.visit_expected(n, ctx, ANY)
    }
    pub(super) fn visit_expected(&mut self, n: NodeId, ctx: &Context, expected: TypeId) -> TypeId {
        if !self.budget(n) {
            return ANY;
        }
        self.out.facts[n.0 as usize].scope = Some(self.scope);
        use HirKind as H;
        let ty = match self.kind(n) {
            H::Module | H::Block => return self.block_expected(n, ctx, true, expected),
            H::ModifiedDeclaration => {
                let first = self.out.hir.children(n).next();
                first.map_or(NULL, |child| self.visit(child, ctx))
            }
            H::Function => return self.function(n, ctx, Receiver::None),
            H::Enum | H::TypeAlias => NULL,
            H::Closure => return self.function_expected(n, ctx, Receiver::None, expected),
            H::Let => {
                if let Form::Binding {
                    pattern,
                    annotation,
                    initializer,
                    mutable,
                } = self.out.hir.node(n).form
                {
                    let annotation = annotation.map(|node| self.annotation(node, ctx));
                    let value = initializer.map_or(ANY, |node| {
                        self.visit_expected(node, ctx, annotation.unwrap_or(ANY))
                    });
                    if let (Some(init), Some(expected)) = (initializer, annotation) {
                        self.require(init, value, expected, "let initializer");
                    }
                    self.bind_pattern(
                        pattern,
                        annotation.unwrap_or(value),
                        ctx,
                        PatternUse::Existing,
                        mutable,
                    );
                    if !mutable
                        && self.kind(pattern) == HirKind::NamePattern
                        && let Some(init) = initializer
                        && let Some(descriptor) = self.external_nodes.get(&init).cloned()
                        && let Some(symbol) = self.out.facts[pattern.0 as usize].symbol
                    {
                        // Keep typing and navigation while execution retains the
                        // alias's own binding, module slot and initialized state.
                        self.external.insert(
                            symbol,
                            ExternalDescriptor {
                                kind: ExternalBindingKind::Metadata,
                                ..descriptor
                            },
                        );
                    }
                    if let Some(init) = initializer
                        && self.is_fresh(init)
                    {
                        for name in self.pattern_names(pattern) {
                            if let Some(s) = self.lookup(name.name) {
                                self.fresh.insert(s);
                            }
                        }
                    }
                    if annotation.is_some() {
                        for name in self.pattern_names(pattern) {
                            if let Some(s) = self.lookup(name.name) {
                                self.annotations.insert(s);
                                self.out.symbols[s.0 as usize].ty = self.ty(name.node);
                            }
                        }
                    }
                }
                NULL
            }
            H::Name => return self.name(n).map_or(ANY, |t| self.read(n, t, ctx, false)),
            H::Literal => self.literal(n),
            H::String => {
                for c in self.children(n) {
                    self.visit(c, ctx);
                }
                STRING
            }
            H::Tuple => {
                let ts = self
                    .children(n)
                    .into_iter()
                    .map(|c| self.visit(c, ctx))
                    .collect();
                self.intern_type(Type::Tuple(ts))
            }
            H::Array => {
                let typed = self.contextual_array(expected);
                for c in self.children(n) {
                    if let Some((_, item)) = typed
                        && self.kind(c) != H::Spread
                    {
                        let actual = self.visit_expected(c, ctx, item);
                        self.require(c, actual, item, "array element");
                    } else {
                        self.visit(c, ctx);
                    }
                }
                typed.map_or(ARRAY, |(ty, _)| ty)
            }
            H::Object => {
                for c in self.children(n) {
                    self.visit(c, ctx);
                }
                DICT
            }
            H::Group => {
                let child = self.out.hir.children(n).next();
                let t = child.map_or(ANY, |c| self.visit_expected(c, ctx, expected));
                if let Some(c) = child
                    && let Some(ext) = self.external_nodes.get(&c)
                {
                    self.external_nodes.insert(n, ext.clone());
                }
                t
            }
            H::ExpressionStatement
            | H::Interpolation
            | H::Argument
            | H::NamedArgument
            | H::Spread => {
                if let Form::Statement { expression, .. } = self.out.hir.node(n).form
                    && matches!(self.out.hir.node(expression).form, Form::Spread { .. })
                {
                    self.has_children_spread = true;
                }
                let mut result = NULL;
                for c in self.children(n) {
                    result = self.visit_expected(c, ctx, expected);
                }
                result
            }
            H::ObjectField => {
                let mut result = ANY;
                for c in self.children(n) {
                    result = self.visit(c, ctx);
                }
                result
            }
            H::Prefix => self.prefix(n, ctx),
            H::Binary | H::Range | H::Member | H::Index | H::Call => self.chain(n, ctx),
            H::Assignment => {
                self.assignment(n, ctx);
                NULL
            }
            H::Children => {
                let mut c = *ctx;
                c.no_wait = true;
                for child in self.children(n) {
                    self.visit(child, &c);
                }
                ARRAY
            }
            H::If => self.condition(n, ctx, false, expected),
            H::While => self.condition(n, ctx, true, ANY),
            H::For | H::Loop => self.loop_node(n, None, ctx),
            H::Label => {
                let body = self.out.hir.children(n).next();
                if let Some(child) = body {
                    self.loop_node(child, self.name(n).and_then(|t| t.name), ctx);
                }
                NULL
            }
            H::Match => self.match_node(n, &self.children(n), ctx, expected),
            H::Try => self.try_node(n, &self.children(n), ctx),
            H::Return | H::Break | H::Continue | H::Throw => {
                self.jump(n, &self.children(n), ctx);
                NULL
            }
            H::Yield => {
                if !ctx.generator {
                    self.error(
                        D::InvalidControl,
                        self.span(n),
                        "yield requires a generator body",
                    );
                }
                if ctx.default || ctx.cleanup_boundary.is_some() {
                    self.error(
                        D::InvalidControl,
                        self.span(n),
                        "yield is forbidden in defaults/finally",
                    );
                }
                for c in self.children(n) {
                    self.visit(c, ctx);
                }
                NULL
            }
            H::Class => self.class_node(n, &self.children(n), ctx),
            kind if is_type(kind) => return self.annotation(n, ctx),
            H::Import => NULL,
            _ => {
                for c in self.children(n) {
                    self.visit(c, ctx);
                }
                ANY
            }
        };
        self.set_ty(n, ty)
    }
    pub(super) fn chain(&mut self, root: NodeId, ctx: &Context) -> TypeId {
        let mut chain = Vec::new();
        let mut node = root;
        loop {
            let receiver = match self.out.hir.node(node).form {
                Form::Binary { left, .. }
                    if matches!(self.kind(node), HirKind::Binary | HirKind::Range) =>
                {
                    left
                }
                Form::Member { object, .. } | Form::Index { object, .. } => object,
                Form::Call { callee, .. } => callee,
                _ => break,
            };
            if node != root {
                if !self.budget(node) {
                    return ANY;
                }
                self.out.facts[node.0 as usize].scope = Some(self.scope);
            }
            chain.push(node);
            node = receiver;
        }
        let mut ty = self.visit(node, ctx);
        let refinement_mark = self.refinement_undo.len();
        let mut boolean_path: Option<(K, NodeId)> = None;
        for node in chain.into_iter().rev() {
            ty = match self.out.hir.node(node).form {
                Form::Binary {
                    left,
                    operator,
                    right,
                } => {
                    let op = operator.kind;
                    if matches!(op, K::AndAnd | K::OrOr) {
                        let condition = match boolean_path.take() {
                            Some((previous, last)) if previous == op => last,
                            _ => {
                                self.restore_refinements(refinement_mark);
                                left
                            }
                        };
                        // A left-associated chain accumulates each guard once.
                        self.refine_condition(condition, op == K::AndAnd);
                        boolean_path = Some((op, right));
                    } else {
                        boolean_path = None;
                        self.restore_refinements(refinement_mark);
                    }
                    self.binary(node, left, op, right, ty, ctx)
                }
                Form::Member { .. } => self.member(node, ty),
                Form::Index {
                    index,
                    optional,
                    chain,
                    ..
                } => self.index(node, index, optional || chain, ty, ctx),
                Form::Call { .. } => self.call(node, ty, ctx),
                _ => unreachable!(),
            };
            self.set_ty(node, ty);
        }
        self.restore_refinements(refinement_mark);
        ty
    }
    fn index(
        &mut self,
        n: NodeId,
        index: NodeId,
        optional: bool,
        object: TypeId,
        ctx: &Context,
    ) -> TypeId {
        let mut index_ctx = *ctx;
        index_ctx.conditional |= optional && !self.definitely_nonnull(object);
        let index_type = self.visit(index, &index_ctx);
        if optional && object == NULL {
            return self.set_ty(n, NULL);
        }
        match self.out.types[object.0 as usize].clone() {
            Type::Tuple(ts) => {
                self.require(index, index_type, INT, "tuple index");
                ts.into_iter()
                    .reduce(|a, b| if a == b { a } else { ANY })
                    .unwrap_or(ANY)
            }
            Type::Array | Type::TypedArray(_) => {
                self.require(index, index_type, INT, "array index");
                match self.out.types[object.0 as usize] {
                    Type::TypedArray(item) => item,
                    _ => ANY,
                }
            }
            Type::Class(_) | Type::Instance(_) => {
                self.require(index, index_type, STRING, "class member name");
                self.check(n, RuntimeChecks::TYPE);
                ANY
            }
            Type::String | Type::StringLiteral(_) => {
                self.error(
                    D::TypeMismatch,
                    self.span(n),
                    "string has no ordinary index; use an explicit text view",
                );
                ANY
            }
            _ => {
                self.check(n, RuntimeChecks::TYPE);
                ANY
            }
        }
    }
    pub(super) fn literal(&self, n: NodeId) -> TypeId {
        for token in self.tokens(n) {
            match token.kind {
                K::Null => return NULL,
                K::True | K::False => return BOOL,
                K::Number => {
                    let text = self.out.hir.text(token.span);
                    let lower = text.to_ascii_lowercase();
                    return if !lower.starts_with("0x")
                        && !lower.starts_with("0o")
                        && !lower.starts_with("0b")
                        && text.contains(['.', 'e', 'E'])
                    {
                        FLOAT
                    } else {
                        INT
                    };
                }
                _ => (),
            }
        }
        ANY
    }
    fn prefix(&mut self, n: NodeId, ctx: &Context) -> TypeId {
        let Form::Unary { operator, value } = self.out.hir.node(n).form else {
            unreachable!("prefix expressions have one operand")
        };
        let ty = self.visit(value, ctx);
        match operator.kind {
            K::Await => {
                if ctx.no_wait
                    && (!ctx.conditional || ctx.generator || ctx.cleanup_boundary.is_some())
                {
                    self.error(
                        D::NoWait,
                        self.span(n),
                        "await is forbidden in this execution context",
                    );
                }
                if ctx.no_wait {
                    self.check(n, RuntimeChecks::NO_WAIT);
                }
                if let Some(f) = ctx.function {
                    self.out.functions[f.0 as usize].known_wait = true;
                }
                if ty == ANY && self.call_result_can_be_inferred(value) {
                    self.out.inferred_awaits.push(n);
                }
                self.check(n, RuntimeChecks::TYPE);
                let mut ordinary = is_primitive(&self.out.types[ty.0 as usize]);
                if let Some(name) = self.nullable_named_type(ty) {
                    if !self.await_types.contains_key(&name) {
                        let hint = self.resolver.resolve_type_await(self.out.hir.name(name));
                        let result = hint.as_ref().map(|hint| self.hint(hint));
                        self.await_types.insert(name, result);
                    }
                    if let Some(result) = self.await_types[&name] {
                        return result;
                    }
                    ordinary = self.resolver.has_closed_members(self.out.hir.name(name));
                }
                if ordinary && self.diagnostics.len() < self.options.limits.max_diagnostics.max(1) {
                    self.diagnostics
                        .push(super::super::invalid_await(&self.out.hir, n));
                }
                ANY
            }
            K::Bang => {
                self.require(value, ty, BOOL, "logical negation");
                BOOL
            }
            K::Tilde => {
                self.require(value, ty, INT, "bitwise negation");
                INT
            }
            K::Plus | K::Minus => {
                if ty == INT || ty == FLOAT {
                    ty
                } else if is_primitive(&self.out.types[ty.0 as usize]) {
                    self.error(
                        D::TypeMismatch,
                        self.span(n),
                        "numeric unary operator requires a number",
                    );
                    ANY
                } else {
                    self.check(n, RuntimeChecks::TYPE);
                    ANY
                }
            }
            _ => ANY,
        }
    }
    fn call_result_can_be_inferred(&self, mut operand: NodeId) -> bool {
        while let (HirKind::Group, Form::Single { child }) =
            (self.kind(operand), self.out.hir.node(operand).form)
        {
            operand = child;
        }
        let Form::Call { callee, .. } = self.out.hir.node(operand).form else {
            return false;
        };
        matches!(
            self.out.types[self.ty(callee).0 as usize],
            Type::Function(_) | Type::BoundMethod(_)
        ) || self.external_nodes.get(&callee).is_some_and(|value| {
            value
                .reference
                .as_ref()
                .is_some_and(|reference| reference.export.is_some())
        })
    }

    fn binary(
        &mut self,
        n: NodeId,
        left: NodeId,
        op: K,
        right: NodeId,
        left_type: TypeId,
        ctx: &Context,
    ) -> TypeId {
        let mut right_ctx = *ctx;
        right_ctx.conditional |= match op {
            K::AndAnd => self.constant_bool(left) != Some(true),
            K::OrOr => self.constant_bool(left) != Some(false),
            K::QuestionQuestion => left_type != NULL,
            _ => false,
        };
        let right_type = self.visit(right, &right_ctx);
        let operands = [(left, left_type), (right, right_type)];
        match op {
            K::Is | K::EqEq | K::NotEq => BOOL,
            K::AndAnd | K::OrOr => {
                for (node, ty) in operands {
                    self.require(node, ty, BOOL, "logical operand");
                }
                BOOL
            }
            K::QuestionQuestion => self.coalesced_type(n, left_type, right_type),
            K::Range | K::RangeInclusive => {
                for (node, ty) in operands {
                    self.require(node, ty, INT, "range bound");
                }
                let name = self.intern_name(crate::type_names::RANGE);
                self.intern_type(Type::Named(name))
            }
            K::Shl | K::Shr | K::Amp | K::Pipe | K::Caret => {
                for (node, ty) in operands {
                    self.require(node, ty, INT, "bitwise operand");
                }
                INT
            }
            K::Lt | K::Le | K::Gt | K::Ge => {
                if is_primitive(&self.out.types[left_type.0 as usize])
                    && is_primitive(&self.out.types[right_type.0 as usize])
                    && !((is_number(left_type) && is_number(right_type))
                        || (self.string_like(left_type) && self.string_like(right_type)))
                {
                    self.error(
                        D::TypeMismatch,
                        self.span(n),
                        "incompatible comparison operands",
                    );
                }
                BOOL
            }
            K::Plus | K::Minus | K::Star | K::Slash | K::Percent => {
                if is_number(left_type) && is_number(right_type) {
                    if left_type == FLOAT || right_type == FLOAT {
                        FLOAT
                    } else {
                        INT
                    }
                } else if op == K::Plus
                    && self.string_like(left_type)
                    && self.string_like(right_type)
                {
                    STRING
                } else if is_primitive(&self.out.types[left_type.0 as usize])
                    && is_primitive(&self.out.types[right_type.0 as usize])
                {
                    self.error(
                        D::TypeMismatch,
                        self.span(n),
                        "incompatible arithmetic operands",
                    );
                    ANY
                } else {
                    self.check(n, RuntimeChecks::TYPE);
                    ANY
                }
            }
            _ => ANY,
        }
    }
    fn assignment(&mut self, n: NodeId, ctx: &Context) -> TypeId {
        let Form::Binary {
            left: target,
            right: rhs,
            ..
        } = self.out.hir.node(n).form
        else {
            unreachable!("assignment has a target and a right-hand side")
        };
        self.location(target, ctx);
        let expected = self
            .member_write_types
            .get(&target)
            .copied()
            .flatten()
            .unwrap_or(self.ty(target));
        let value = if self.kind(rhs) == HirKind::Assignment {
            self.assignment(rhs, ctx)
        } else {
            self.visit_expected(rhs, ctx, expected)
        };
        if is_pattern(self.kind(target)) {
            self.pattern_names(target);
            self.check(target, RuntimeChecks::PATTERN);
        }
        self.pattern_type(target, value, PatternUse::Assignment);
        if let Some(Some(expected)) = self.member_write_types.get(&target).copied() {
            self.require(rhs, value, expected, "property assignment");
        } else if self.kind(target) == HirKind::Name
            && let Some(symbol) = self.out.facts[target.0 as usize].symbol
        {
            let contract = self.out.symbols[symbol.0 as usize].ty;
            if self.has_value_contract(contract) {
                self.require(rhs, value, contract, "assignment");
            }
        }
        value
    }
}
