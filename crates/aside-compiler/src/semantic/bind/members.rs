//! Member lookup and call binding.
use super::*;

impl Binder<'_> {
    // Reuse the same descriptor across call sites so the signature cache can
    // share the checked parameters as well. Optional chaining stays per use.
    fn bind_typed_member(
        &mut self,
        node: NodeId,
        object: TypeId,
        name: NameId,
        lookup: impl FnOnce(&mut Self) -> Option<ExternalMember>,
    ) -> Option<TypeId> {
        let key = (object, name);
        let contract = if let Some(contract) = self.member_contracts.get(&key) {
            contract
        } else {
            let member = lookup(self)?;
            let contract = MemberContract {
                read: self.hint(&member.symbol.ty),
                write: member.write_type.as_ref().map(|ty| self.hint(ty)),
                descriptor: ExternalDescriptor::metadata(member.symbol),
            };
            self.member_contracts.entry(key).or_insert(contract)
        };
        self.member_write_types.insert(node, contract.write);
        self.external_nodes
            .insert(node, contract.descriptor.clone());
        Some(contract.read)
    }

    fn unknown_member(&mut self, token: HirToken) {
        let name = self.out.hir.text(token.span);
        self.error(
            D::UnknownMember,
            token.span,
            format!("unknown member `{name}` on this type"),
        );
    }

    pub(super) fn member(&mut self, n: NodeId, object: TypeId) -> TypeId {
        if let Form::Member {
            object: base,
            key: token,
            optional,
            chain,
        } = self.out.hir.node(n).form
        {
            let optional_access = optional || chain;
            let ident = token.name.expect("interned member identifier");
            let key = self.out.hir.name(ident);
            let record = crate::hir::record_fields(&self.out.types, object);
            if let Some(field) = record.and_then(|fields| {
                fields
                    .iter()
                    .find(|(name, _)| *name == ident)
                    .map(|&(_, ty)| ty)
            }) {
                let (ty, optional) = field_contract(&self.out.types, field);
                self.member_write_types.insert(n, Some(ty));
                self.check(n, RuntimeChecks::RECORD_FIELD);
                return if optional || optional_access {
                    self.nullable_type(ty)
                } else {
                    ty
                };
            }
            if let Some(group) = super::super::builtin_members(&self.out.hir, &self.out.types, object)
                // A table's own named entry wins over a builtin method. Its
                // dynamic shape cannot promise this fallback's call contract.
                && (group.receiver != TypeHint::Table || record.is_some())
            {
                let Some(ty) = self.bind_typed_member(n, object, ident, |binder| {
                    let key = binder.out.hir.name(ident);
                    let member = group
                        .members
                        .iter()
                        .find(|member| member.symbol.name == key)?;
                    Some(ExternalMember {
                        symbol: member.symbol.clone(),
                        write_type: None,
                    })
                }) else {
                    self.unknown_member(token);
                    return ANY;
                };
                if matches!(self.out.types[object.0 as usize], Type::Union(_)) {
                    self.check(n, RuntimeChecks::TYPE);
                }
                return ty;
            }
            if record.is_some() {
                self.unknown_member(token);
                return ANY;
            }
            if let Some(class) = self
                .external_nodes
                .get(&base)
                .filter(|symbol| symbol.class.is_some())
                .cloned()
            {
                let members = class.class.as_ref().expect("class metadata");
                if let Some(member) = members
                    .static_members
                    .iter()
                    .find(|member| member.symbol.name == key)
                    .cloned()
                {
                    let mut symbol = member.symbol;
                    if class.intrinsic == Some(Intrinsic::EnumType) {
                        if symbol.signature.is_some() && !self.direct_enum_call(n) {
                            self.error(
                                D::InvalidCall,
                                self.span(n),
                                "call the enum case with its payload fields",
                            );
                        }
                        symbol.ty = class.ty.clone();
                    }
                    let ty = self.hint(&symbol.ty);
                    let write = member.write_type.as_ref().map(|ty| self.hint(ty));
                    self.member_write_types.insert(n, write);
                    self.external_nodes
                        .insert(n, ExternalDescriptor::metadata(symbol));
                    return ty;
                }
                if members.bases.is_empty() {
                    self.unknown_member(token);
                }
                self.check(n, RuntimeChecks::TYPE);
                return ANY;
            }
            let named = self.nullable_named_type(object);
            if let Some(name) = named
                && let Some(ty) = self.bind_typed_member(n, object, ident, |binder| {
                    let hir = &binder.out.hir;
                    binder
                        .resolver
                        .resolve_type_member(hir.name(name), hir.name(ident))
                })
            {
                if matches!(self.out.types[object.0 as usize], Type::Union(_)) {
                    self.check(n, RuntimeChecks::TYPE);
                    if optional_access {
                        return self.nullable_type(ty);
                    }
                }
                return ty;
            }
            if let Some(name) = named
                && self.resolver.has_closed_members(self.out.hir.name(name))
            {
                self.unknown_member(token);
                return ANY;
            }
            if let Some(namespace) = self
                .external_nodes
                .get(&base)
                .and_then(|e| e.namespace.clone())
            {
                let mut path = namespace
                    .module
                    .split("::")
                    .map(str::to_owned)
                    .collect::<Vec<_>>();
                path.push(self.out.hir.name(ident).to_owned());
                let request = ImportRequest {
                    from: self.options.module.clone(),
                    path,
                    kind: ImportKind::Symbol,
                };
                match self.resolve(&request) {
                    Ok(mut result) if result.version == namespace.version => {
                        if let Some(symbol) = result.bindings.pop() {
                            if symbol.type_only
                                && !(symbol.intrinsic == Some(Intrinsic::EnumType)
                                    && self.enum_namespace_access(n))
                            {
                                self.error(
                                    D::InvalidType,
                                    self.span(n),
                                    "a type declaration cannot be read as a value",
                                );
                                self.external_nodes
                                    .insert(n, ExternalDescriptor::reference(symbol));
                                return ANY;
                            }
                            let ty = self.external_type(&symbol);
                            self.external_nodes
                                .insert(n, ExternalDescriptor::reference(symbol));
                            return ty;
                        }
                    }
                    Ok(_) => self.error(
                        D::ModuleResolution,
                        self.span(n),
                        "namespace version changed during analysis",
                    ),
                    Err(error) => self.error(D::ModuleResolution, self.span(n), error.to_string()),
                }
            }
            if let Type::Class(class) | Type::Instance(class) = self.out.types[object.0 as usize] {
                let instance = matches!(self.out.types[object.0 as usize], Type::Instance(_));
                if let Some(d) = self.find_class_member(class, ident, !instance) {
                    if self.kind(d) == HirKind::Function
                        && let Some(f) = self.fn_nodes.get(&d).copied()
                    {
                        self.check(n, RuntimeChecks::RECEIVER);
                        self.out.facts[n.0 as usize].function = Some(f);
                        return self.intern_type(if instance {
                            Type::BoundMethod(f)
                        } else {
                            Type::Function(f)
                        });
                    }
                    return self.ty(d);
                }
                if self.class_has_closed_members(class) {
                    self.unknown_member(token);
                }
            }
        }
        self.check(n, RuntimeChecks::TYPE);
        ANY
    }
    pub(super) fn class_has_closed_members(&self, mut class: NodeId) -> bool {
        for _ in 0..self.options.limits.max_depth.max(1) {
            if let Some(base) = self.class_bases.get(&class) {
                class = *base;
            } else {
                return matches!(
                    self.out.hir.node(class).form,
                    Form::Class { base: None, .. }
                );
            }
        }
        false
    }
    pub(super) fn find_class_member(
        &self,
        mut class: NodeId,
        name: NameId,
        static_member: bool,
    ) -> Option<NodeId> {
        for _ in 0..self.options.limits.max_depth.max(1) {
            if let Some(&node) = self
                .class_members
                .get(&class)
                .and_then(|m| m.get(&(name, static_member)))
            {
                return Some(node);
            }
            class = *self.class_bases.get(&class)?;
        }
        None
    }
    pub(super) fn nullable_named_type(&self, ty: TypeId) -> Option<NameId> {
        match &self.out.types[ty.0 as usize] {
            Type::Named(name) => Some(*name),
            Type::Union(types) => {
                let mut name = None;
                for ty in types {
                    match self.out.types[ty.0 as usize] {
                        Type::Null => {}
                        Type::Named(candidate) if name.is_none_or(|name| name == candidate) => {
                            name = Some(candidate)
                        }
                        _ => return None,
                    }
                }
                name
            }
            _ => None,
        }
    }
    pub(super) fn nullable_type(&mut self, ty: TypeId) -> TypeId {
        match &self.out.types[ty.0 as usize] {
            Type::Null => ty,
            Type::Union(types) if types.contains(&NULL) => ty,
            _ => self.intern_type(Type::Union(vec![ty, NULL])),
        }
    }
    pub(super) fn call(&mut self, n: NodeId, ty: TypeId, ctx: &Context) -> TypeId {
        let Form::Call {
            callee: target,
            arguments,
            children: trailing,
            optional,
            chain,
        } = self.out.hir.node(n).form
        else {
            return ANY;
        };
        let mut descriptor = self.external_nodes.get(&target).cloned();
        let mut named_callee = None;
        if descriptor
            .as_ref()
            .is_none_or(|descriptor| descriptor.signature.is_none())
            && let Some(name) = self.nullable_named_type(ty)
        {
            if !self.callable_types.contains_key(&name) {
                let callable = self
                    .resolver
                    .resolve_type_call(self.out.hir.name(name))
                    .map(ExternalDescriptor::metadata);
                self.callable_types.insert(name, callable);
            }
            if let Some(callable) = &self.callable_types[&name] {
                descriptor = Some(callable.clone());
                named_callee = Some(name);
            }
        }
        let optional_call = optional || chain;
        let intrinsic = descriptor.as_ref().and_then(|symbol| symbol.intrinsic);
        let signature = descriptor
            .as_ref()
            .and_then(|symbol| symbol.signature.as_ref());
        if intrinsic == Some(Intrinsic::Derive)
            && let Some(args) = arguments
        {
            for arg in self.out.hir.children(args) {
                let mut value = self.out.hir.children(arg).last().unwrap_or(arg);
                while let Form::Single { child } = self.out.hir.node(value).form {
                    value = child;
                }
                if self.kind(value) == HirKind::Closure {
                    self.derived_functions.insert(value);
                }
            }
        }
        let (function, bound) = match self.out.types[ty.0 as usize] {
            Type::Function(function) => (Some(function), false),
            Type::BoundMethod(function) => (Some(function), true),
            Type::Class(class) => {
                let init = self.intern_name("init");
                let constructor = self
                    .find_class_member(class, init, false)
                    .and_then(|node| self.fn_nodes.get(&node).copied());
                (constructor, true)
            }
            _ => (None, false),
        };
        if intrinsic == Some(Intrinsic::EnumCase) && signature.is_none() {
            self.error(
                D::InvalidCall,
                self.span(n),
                "this enum case is a value without a payload",
            );
        }
        let effect = signature.map_or(CallEffect::Unknown, |s| s.effect);
        if ctx.no_wait && effect == CallEffect::StartsTask {
            self.error(
                D::NoWait,
                self.span(n),
                "task launch requires a normal task context. In a node block, launch after construction and bind the task to its owner",
            );
        }
        let call = CallSite {
            node: n,
            caller: ctx.function,
            callee: function,
            bound,
            effect,
            no_wait: ctx.no_wait,
            derived: ctx.derived,
            derived_forbidden: signature.is_some_and(|s| s.derived_safe == Some(false)),
            conditional: ctx.conditional || optional_call,
            named_callee,
        };
        let actual_ctx = Context {
            conditional: call.conditional,
            ..*ctx
        };
        self.contextual_arguments(&call, ty, &actual_ctx);
        if let Some(arguments) = arguments {
            for arg in self.children(arguments) {
                if self.kind(arg) == HirKind::Spread {
                    self.check_argument_spread(arg);
                }
            }
        }
        if let Some(intrinsic) = intrinsic {
            self.out.facts[n.0 as usize].intrinsic = Some(intrinsic);
            if intrinsic == Intrinsic::Bind {
                self.check_bind_arguments(n, arguments);
            }
        }
        if ctx.derived {
            self.check(n, RuntimeChecks::DERIVED_SAFE);
        }
        if ctx.init {
            self.check(n, RuntimeChecks::INIT_SAFE);
        }
        if (ctx.derived && call.derived_forbidden)
            || (ctx.init
                && !ctx.conditional
                && signature.is_some_and(|s| s.init_safe == Some(false)))
        {
            self.error(
                D::InvalidEffect,
                self.span(n),
                if ctx.derived {
                    "host function cannot run during derived evaluation. Compute its result before derive"
                } else {
                    "host function is not safe in this execution context"
                },
            );
        }
        if ty == NULL && optional_call {
            return NULL;
        }
        self.calls.push(call.clone());
        self.check(n, RuntimeChecks::CALL);
        if ctx.no_wait {
            self.check(n, RuntimeChecks::NO_WAIT);
        }
        if matches!(intrinsic, Some(Intrinsic::Bind | Intrinsic::Derive)) {
            let name = self.intern_name("Binding");
            return self.intern_type(Type::Named(name));
        }
        let result = if let (Some(external), Some(signature)) = (&descriptor, signature) {
            if intrinsic == Some(Intrinsic::EnumCase) {
                if trailing.is_some()
                    || arguments.is_some_and(|args| {
                        self.out
                            .hir
                            .children(args)
                            .any(|arg| self.kind(arg) == HirKind::Spread)
                    })
                {
                    self.error(
                        D::InvalidCall,
                        self.span(n),
                        "enum cases take explicit arguments without a children block",
                    );
                }
                return self.hint(&external.ty);
            }
            if let Some(result) =
                self.specialized_call_result(&call, target, arguments, trailing, signature)
            {
                result
            } else if signature.result == TypeHint::Array
                && let Form::Member { object, .. } = self.out.hir.node(target).form
                && let Some((array, _)) = self.contextual_array(self.ty(object))
                && aside_vm::BuiltinMethod::lookup(aside_vm::ObjectKind::Array, &external.name)
                    .is_some_and(|method| method != aside_vm::BuiltinMethod::Map)
            {
                array
            } else {
                self.hint(&signature.result)
            }
        } else if let Type::Class(class) = self.out.types[ty.0 as usize] {
            self.check(n, RuntimeChecks::NO_WAIT);
            return self.intern_type(Type::Instance(class));
        } else if let Some(f) = function {
            return match self.out.functions[f.0 as usize].kind {
                FunctionKind::Async => FUTURE,
                FunctionKind::Generator => GENERATOR,
                FunctionKind::Plain => self.out.functions[f.0 as usize].return_type,
            };
        } else if let Some(callable) = self.callable_type(ty) {
            let Type::Callable(_, result) = self.out.types[callable.0 as usize] else {
                unreachable!()
            };
            result
        } else {
            if is_primitive(&self.out.types[ty.0 as usize]) {
                self.error(
                    D::InvalidCall,
                    self.span(n),
                    "primitive value is not callable",
                );
            }
            return ANY;
        };
        if optional_call && !self.definitely_nonnull(ty) {
            self.nullable_type(result)
        } else {
            result
        }
    }
}
