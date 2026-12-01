use super::*;

impl Binder<'_> {
    pub(super) fn pattern_names(&mut self, n: NodeId) -> SmallVec<[PatternName; 4]> {
        if !self.budget(n) {
            return SmallVec::new();
        }
        match self.kind(n) {
            HirKind::NamePattern | HirKind::RestPattern => self
                .name(n)
                .filter(|t| self.out.hir.name(t.name.unwrap()) != "_")
                .map(|t| {
                    smallvec![PatternName {
                        node: n,
                        name: t.name.unwrap(),
                        span: t.span,
                    }]
                })
                .unwrap_or_default(),
            HirKind::PatternField
                if !self
                    .children(n)
                    .into_iter()
                    .any(|c| is_pattern(self.kind(c))) =>
            {
                self.name(n)
                    .map(|t| {
                        smallvec![PatternName {
                            node: n,
                            name: t.name.unwrap(),
                            span: t.span,
                        }]
                    })
                    .unwrap_or_default()
            }
            HirKind::OrPattern => {
                let branches = self.children(n);
                let mut result = SmallVec::new();
                let mut expected = None;
                for branch in branches {
                    let names = self.pattern_names(branch);
                    let set: HashSet<_> = names.iter().map(|n| n.name).collect();
                    if expected.as_ref().is_some_and(|e| e != &set) {
                        self.error(
                            D::PatternBindings,
                            self.span(n),
                            "OR alternatives must bind the same names",
                        );
                    }
                    if expected.is_none() {
                        expected = Some(set);
                        result = names;
                    }
                }
                result
            }
            _ => {
                let mut result = SmallVec::new();
                let mut seen = HashSet::new();
                for c in self.children(n) {
                    if is_pattern(self.kind(c)) {
                        for name in self.pattern_names(c) {
                            if !seen.insert(name.name) {
                                self.error(
                                    D::PatternBindings,
                                    name.span,
                                    "duplicate name in pattern",
                                );
                            } else {
                                result.push(name);
                            }
                        }
                    }
                }
                result
            }
        }
    }
    fn pattern_defaults(&mut self, n: NodeId, ctx: &Context, mode: PatternUse) {
        if let Form::EnumCase {
            ty,
            variant,
            payload,
        } = self.out.hir.node(n).form
        {
            if mode != PatternUse::Branch {
                self.error(
                    D::PatternBindings,
                    self.span(n),
                    "enum case patterns belong in match arms or if let conditions",
                );
            }
            self.enum_case_type(n, ty, variant, payload, ctx);
            if let Some(payload) = payload {
                self.pattern_defaults(payload, ctx, mode);
            }
            return;
        }
        let fields = mode == PatternUse::Branch && self.kind(n) == HirKind::ObjectPattern;
        let mut seen = HashSet::new();
        for c in self.children(n) {
            if fields && let Form::PatternField { key, default, .. } = self.out.hir.node(c).form {
                if !seen.insert(key.name) {
                    self.error(
                        D::PatternBindings,
                        key.span,
                        "duplicate field in match pattern",
                    );
                }
                if let Some(default) = default {
                    self.error(
                        D::PatternBindings,
                        self.span(default),
                        "match patterns do not supply defaults",
                    );
                }
            }
            if is_pattern(self.kind(c)) {
                self.pattern_defaults(c, ctx, mode);
            } else if is_type(self.kind(c)) {
                self.annotation(c, ctx);
            } else {
                self.visit(c, ctx);
            }
        }
        self.check(n, RuntimeChecks::PATTERN);
    }
    pub(super) fn bind_pattern(
        &mut self,
        n: NodeId,
        value: TypeId,
        ctx: &Context,
        mode: PatternUse,
        mutable: bool,
    ) {
        self.pattern_defaults(n, ctx, mode);
        let names = self.pattern_names(n);
        for name in names {
            let symbol = if matches!(mode, PatternUse::Declaration | PatternUse::Branch) {
                self.declare(Declaration {
                    name: name.name,
                    span: name.span,
                    kind: SymbolKind::Local,
                    mutable,
                    ty: ANY,
                    owner: ctx.function,
                    iteration: ctx.iteration,
                })
            } else {
                self.lookup(name.name)
            };
            if let Some(s) = symbol {
                self.out.facts[name.node.0 as usize].symbol = Some(s);
                self.initialized[s.0 as usize] = true;
                if self.kind(n) == HirKind::NamePattern {
                    self.out.symbols[s.0 as usize].ty = if mutable { ANY } else { value };
                }
            }
        }
        // Assign all OR alternatives to the same committed bindings.
        self.pattern_facts(n);
        self.pattern_type(n, value, mode);
    }
    fn pattern_facts(&mut self, n: NodeId) {
        if matches!(
            self.kind(n),
            HirKind::NamePattern | HirKind::RestPattern | HirKind::PatternField
        ) && let Some(t) = self.name(n)
            && let Some(s) = self.lookup(t.name.unwrap())
        {
            self.out.facts[n.0 as usize].symbol = Some(s);
        }
        for c in self.children(n) {
            if is_pattern(self.kind(c)) {
                self.pattern_facts(c);
            }
        }
    }
    pub(super) fn pattern_type(&mut self, n: NodeId, value: TypeId, mode: PatternUse) {
        let mut projected = patterns::Projections::new();
        let matches = patterns::project(self, n, value, &mut projected);
        if !matches && mode != PatternUse::Branch && !self.exhausted {
            self.error(
                D::TypeMismatch,
                self.span(n),
                "required pattern cannot match the known value shape",
            );
        }
        projected.sort_unstable_by_key(|&(node, _)| self.out.facts[node.0 as usize].symbol);
        let mut first = 0;
        while first < projected.len() {
            let symbol = self.out.facts[projected[first].0.0 as usize].symbol;
            let mut end = first + 1;
            let mut ty = projected[first].1;
            while end < projected.len()
                && self.out.facts[projected[end].0.0 as usize].symbol == symbol
            {
                let next = projected[end].1;
                ty = if ty == ANY || next == ANY {
                    ANY
                } else if ty == next {
                    ty
                } else {
                    self.intern_type(Type::Union(vec![ty, next]))
                };
                end += 1;
            }
            for &(node, _) in &projected[first..end] {
                self.set_ty(node, ty);
                if mode == PatternUse::Assignment
                    && let Some(symbol) = symbol
                    && self.annotations.contains(&symbol)
                {
                    self.require(
                        node,
                        ty,
                        self.out.symbols[symbol.0 as usize].ty,
                        "assignment",
                    );
                }
            }
            if mode != PatternUse::Assignment
                && let Some(symbol) = symbol
                && !self.out.symbols[symbol.0 as usize].mutable
            {
                self.out.symbols[symbol.0 as usize].ty = ty;
            }
            first = end;
        }
    }
}

pub(super) fn is_pattern(k: HirKind) -> bool {
    matches!(
        k,
        HirKind::NamePattern
            | HirKind::WildcardPattern
            | HirKind::LiteralPattern
            | HirKind::TuplePattern
            | HirKind::GroupPattern
            | HirKind::ArrayPattern
            | HirKind::ObjectPattern
            | HirKind::PatternField
            | HirKind::RestPattern
            | HirKind::OrPattern
            | HirKind::TypePattern
            | HirKind::EnumPattern
    )
}
