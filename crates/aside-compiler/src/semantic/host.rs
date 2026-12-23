//! Immutable host declarations shared by the compiler and language services.
use super::{
    CanonicalImport, CompileConstant, ExternalMember, ExternalSymbol, ImportRequest,
    MemoryResolver, ModuleInterface, ModuleResolver, ResolveError, ResolvedImport, SymbolReference,
    TypeHint, canonical_import,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

/// A registered nominal type with its complete visible contract.
#[derive(Debug, Clone)]
pub struct ExternalType {
    /// Canonical type name used by source annotations and return values.
    pub name: String,
    /// Canonical names of directly registered bases.
    pub bases: Vec<String>,
    /// The callable signature after binding the receiver, if any.
    pub call: Option<ExternalSymbol>,
    /// The known result of awaiting a value of this type.
    pub await_result: Option<TypeHint>,
    /// Visible members, including inherited ones and any receiver refinements.
    pub members: Vec<ExternalMember>,
}

/// A read-only index of a host's completed source declarations. The host
/// registers unique type and member names and supplies inherited contracts.
/// This projection does not register or validate runtime adapters.
#[derive(Debug, Clone, Default)]
pub struct HostEnvironment {
    globals: Arc<[ExternalSymbol]>,
    modules: MemoryResolver,
    types: Vec<ExternalType>,
    by_name: BTreeMap<String, usize>,
}

impl HostEnvironment {
    /// Index a completed schema once, preserving type declaration order and
    /// sorting each type's visible members by name for lookup and completion.
    pub fn new(
        globals: Arc<[ExternalSymbol]>,
        modules: impl IntoIterator<Item = ModuleInterface>,
        mut types: Vec<ExternalType>,
    ) -> Self {
        let mut resolver = MemoryResolver::default();
        for module in modules {
            resolver.insert(module);
        }
        let mut by_name = BTreeMap::new();
        for (index, ty) in types.iter_mut().enumerate() {
            ty.members.sort_by(|a, b| a.symbol.name.cmp(&b.symbol.name));
            by_name.insert(ty.name.clone(), index);
        }
        Self {
            globals,
            modules: resolver,
            types,
            by_name,
        }
    }

    /// Shared ambient names for `AnalysisOptions.hosts`.
    pub fn globals(&self) -> Arc<[ExternalSymbol]> {
        Arc::clone(&self.globals)
    }

    /// Module interfaces indexed by canonical path.
    pub fn modules(&self) -> &BTreeMap<String, ModuleInterface> {
        &self.modules.modules
    }

    /// Registered types in declaration order.
    pub fn types(&self) -> &[ExternalType] {
        &self.types
    }

    /// Look up a closed host type by its canonical name.
    pub fn named_type(&self, name: &str) -> Option<&ExternalType> {
        self.by_name.get(name).map(|&index| &self.types[index])
    }

    /// Resolve a property or bound method on a registered host type.
    pub fn member(&self, type_name: &str, name: &str) -> Option<&ExternalMember> {
        let members = &self.named_type(type_name)?.members;
        let index = members
            .binary_search_by(|member| member.symbol.name.as_str().cmp(name))
            .ok()?;
        Some(&members[index])
    }

    /// Return a trusted nominal relationship, leaving unknown endpoints to
    /// the runtime even if their spellings happen to match.
    pub fn is_subtype(&self, actual: &str, expected: &str) -> Option<bool> {
        let mut current = *self.by_name.get(actual)?;
        let expected = *self.by_name.get(expected)?;
        // A single-inheritance chain needs no worklist. After visiting this
        // many types it must have ended, matched, branched or entered a cycle.
        for _ in 0..self.types.len() {
            if current == expected {
                return Some(true);
            }
            match self.types[current].bases.as_slice() {
                [] => return Some(false),
                [base] => {
                    let Some(&next) = self.by_name.get(base) else {
                        return Some(false);
                    };
                    current = next;
                }
                _ => return Some(self.reaches_base(current, expected)),
            }
        }
        Some(false)
    }

    fn reaches_base(&self, start: usize, expected: usize) -> bool {
        let mut pending = vec![start];
        let mut seen = BTreeSet::from([start]);
        while let Some(index) = pending.pop() {
            for name in &self.types[index].bases {
                let Some(&base) = self.by_name.get(name) else {
                    continue;
                };
                if base == expected {
                    return true;
                }
                if seen.insert(base) {
                    pending.push(base);
                }
            }
        }
        false
    }

    /// Borrow the declarations and the current project's path aliases.
    pub fn resolver<'a>(&'a self, aliases: &'a BTreeMap<String, String>) -> HostResolver<'a> {
        HostResolver {
            host: self,
            aliases,
            constants: BTreeMap::new(),
        }
    }
}

/// A project's view of registered declarations. Local constant overrides
/// affect only bindings resolved through this view.
pub struct HostResolver<'a> {
    host: &'a HostEnvironment,
    aliases: &'a BTreeMap<String, String>,
    constants: BTreeMap<Arc<SymbolReference>, Arc<CompileConstant>>,
}

impl HostResolver<'_> {
    /// Override a module constant without changing its scalar kind or identity.
    pub fn override_constant(
        &mut self,
        module: &str,
        name: &str,
        value: CompileConstant,
    ) -> Result<(), ResolveError> {
        let symbol = self
            .host
            .modules()
            .get(module)
            .and_then(|module| module.exports.iter().find(|export| export.name == name))
            .filter(|symbol| {
                symbol.constant.as_deref().is_some_and(|old| {
                    std::mem::discriminant(old) == std::mem::discriminant(&value)
                })
            })
            .ok_or_else(|| ResolveError(format!("no matching constant {module}::{name}")))?;
        let identity = symbol.reference.as_ref().expect("indexed export");
        self.constants.insert(Arc::clone(identity), Arc::new(value));
        Ok(())
    }
}

impl ModuleResolver for HostResolver<'_> {
    fn canonical_request(&self, request: &ImportRequest) -> CanonicalImport {
        canonical_import(request, self.aliases)
    }

    fn resolve_canonical(
        &mut self,
        request: &CanonicalImport,
    ) -> Result<ResolvedImport, ResolveError> {
        let mut resolved = self.host.modules.lookup(request)?;
        if !self.constants.is_empty() {
            for binding in &mut resolved.bindings {
                if let Some(value) = binding
                    .reference
                    .as_ref()
                    .and_then(|key| self.constants.get(key))
                {
                    binding.constant = Some(Arc::clone(value));
                }
            }
        }
        Ok(resolved)
    }

    fn has_closed_members(&self, name: &str) -> bool {
        self.host.named_type(name).is_some()
    }

    fn resolve_type_member(&mut self, name: &str, member: &str) -> Option<ExternalMember> {
        self.host.member(name, member).cloned()
    }

    fn is_named_subtype(&self, actual: &str, expected: &str) -> Option<bool> {
        self.host.is_subtype(actual, expected)
    }

    fn resolve_type_call(&mut self, name: &str) -> Option<ExternalSymbol> {
        self.host.named_type(name)?.call.clone()
    }

    fn resolve_type_await(&mut self, name: &str) -> Option<TypeHint> {
        self.host.named_type(name)?.await_result.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtype_walk_terminates_cycles_and_checks_other_branches() {
        let ty = |name: &str, bases: &[&str]| ExternalType {
            name: name.into(),
            bases: bases.iter().copied().map(String::from).collect(),
            members: Vec::new(),
            call: None,
            await_result: None,
        };
        let types = vec![
            ty("Root", &[]),
            ty("Left", &["Root"]),
            ty("Right", &["Root"]),
            ty("Both", &["Left", "Right", "Both", "Missing"]),
            ty("Leaf", &["Both"]),
            ty("A", &["B"]),
            ty("B", &["A"]),
        ];
        let host = HostEnvironment::new(Default::default(), [], types);
        assert_eq!(host.is_subtype("Leaf", "Root"), Some(true));
        assert_eq!(host.is_subtype("Leaf", "A"), Some(false));
        assert_eq!(host.is_subtype("Leaf", "Missing"), None);
        assert_eq!(host.is_subtype("A", "Root"), Some(false));
    }
}
