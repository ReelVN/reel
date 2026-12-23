//! Versioned, injectable module interfaces. No IO or path policy lives here.
use crate::type_names;
pub use aside_vm::bytecode::Const;
use std::collections::BTreeMap;
use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeHint {
    Any,
    Closure,
    Null,
    Bool,
    Int,
    Float,
    String,
    Array,
    TypedArray(Box<TypeHint>),
    Dict,
    Future,
    Generator,
    Tuple(Vec<TypeHint>),
    Union(Vec<TypeHint>),
    Callable(Vec<TypeHint>, Box<TypeHint>),
    Named(String),
    StringLiteral(String),
    Record(Vec<(String, TypeHint)>),
    OptionalField(Box<TypeHint>),
    Enum {
        name: String,
        cases: Arc<Vec<TypeHint>>,
    },
}
impl std::fmt::Display for TypeHint {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Any => f.write_str(type_names::ANY),
            Self::Closure => f.write_str(type_names::CLOSURE),
            Self::Null => f.write_str(type_names::NULL),
            Self::Bool => f.write_str(type_names::BOOL),
            Self::Int => f.write_str(type_names::INT),
            Self::Float => f.write_str(type_names::FLOAT),
            Self::String => f.write_str(type_names::STRING),
            Self::Array => f.write_str(type_names::ARRAY),
            Self::TypedArray(item) => write!(f, "{}<{item}>", type_names::ARRAY),
            Self::Dict => f.write_str(type_names::DICT),
            Self::Future => f.write_str(type_names::FUTURE),
            Self::Generator => f.write_str(type_names::GENERATOR),
            Self::Named(name) => f.write_str(name),
            Self::StringLiteral(text) => write!(f, "{text:?}"),
            Self::Enum { name, .. } => f.write_str(name),
            Self::Record(fields) => {
                f.write_str("{")?;
                for (i, (name, ty)) in fields.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    if let Self::OptionalField(ty) = ty {
                        write!(f, "{name}?: {ty}")?;
                    } else {
                        write!(f, "{name}: {ty}")?;
                    }
                }
                f.write_str("}")
            }
            Self::OptionalField(ty) => ty.fmt(f),
            Self::Tuple(types) => {
                f.write_str("(")?;
                for (i, ty) in types.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{ty}")?;
                }
                if types.len() == 1 {
                    f.write_str(",")?;
                }
                f.write_str(")")
            }
            Self::Union(types) => {
                for (i, ty) in types.iter().enumerate() {
                    if i > 0 {
                        f.write_str(" | ")?;
                    }
                    if matches!(ty, Self::Callable(..)) {
                        write!(f, "({ty})")?;
                    } else {
                        write!(f, "{ty}")?;
                    }
                }
                Ok(())
            }
            Self::Callable(parameters, result) => {
                f.write_str("fn(")?;
                for (i, ty) in parameters.iter().enumerate() {
                    if i > 0 {
                        f.write_str(", ")?;
                    }
                    write!(f, "{ty}")?;
                }
                f.write_str(") -> ")?;
                if matches!(result.as_ref(), Self::Union(_)) {
                    write!(f, "({result})")
                } else {
                    write!(f, "{result}")
                }
            }
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallEffect {
    NoWait,
    MayWait,
    /// Starts concurrent work and requires a task context that allows waiting.
    StartsTask,
    Unknown,
}
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalParameter {
    pub name: String,
    pub ty: TypeHint,
    pub mutable: bool,
    pub default: bool,
    pub rest: bool,
}
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalSignature {
    pub parameters: Vec<ExternalParameter>,
    pub result: TypeHint,
    /// Refine a call result only when the referenced argument is a known source
    /// constant. Dynamic values and spreads retain `result` unchanged.
    pub result_cases: Vec<ExternalResultCase>,
    /// Refine the result from a supplied argument when its type is known.
    pub result_parameter: Option<ExternalResultParameter>,
    pub effect: CallEffect,
    pub init_safe: Option<bool>,
    pub derived_safe: Option<bool>,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalResultParameter {
    Value(String),
    Callback(String),
}
/// Source typing metadata; this does not change the native calling ABI.
#[derive(Debug, Clone, PartialEq)]
pub struct ExternalResultCase {
    pub parameter: String,
    pub equals: Const,
    pub result: TypeHint,
    /// Derived by the host declaration from the actual parameter default.
    pub when_omitted: bool,
}

/// Editor context for callbacks that consume the elements of a provider callback.
#[derive(Debug, Clone, Copy)]
pub struct SequenceCallbackContext {
    pub provider: &'static str,
    pub callbacks: &'static [SequenceCallback],
}

/// Describe the first argument of an inline callback using the provider's elements.
#[derive(Debug, Clone, Copy)]
pub struct SequenceCallback {
    pub parameter: &'static str,
    pub argument: SequenceCallbackArgument,
}

#[derive(Debug, Clone, Copy)]
pub enum SequenceCallbackArgument {
    Element,
    Record {
        element: &'static str,
        index: &'static str,
    },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Intrinsic {
    Bind,
    ValueOf,
    Derive,
    /// Declare the stable identity of an ordinary resumable function.
    ResumeFlow,
    /// Name the following complete waiting-operation or ordinary flow call.
    ResumePoint,
    /// Declare a persistent State contract for one static module class.
    ResumeState,
    /// Declare the current bootstrap and its persistent State input.
    ResumeRoot,
    /// A compile-time namespace and a tagged value contract.
    EnumType,
    /// A scalar tag or a known payload constructor within an enum namespace.
    EnumCase,
    /// A source declaration that names an existing type without a value binding.
    TypeAlias,
}
#[derive(Debug, Clone)]
pub struct NamespaceRef {
    pub module: String,
    pub version: String,
}
/// Canonical declaration identity supplied by a module resolver or the single
/// trusted native registry. A namespace references the module with export=None.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SymbolReference {
    pub module: String,
    pub version: String,
    pub export: Option<String>,
}
/// Resolution path preserves reexport identities without changing declaration
/// identity or copying a whole provenance chain for each alias/read.
#[derive(Debug, Clone)]
pub struct ResolutionSource {
    pub reference: Arc<SymbolReference>,
    pub previous: Option<Arc<ResolutionSource>>,
}
impl Drop for ResolutionSource {
    fn drop(&mut self) {
        // Detach before releasing the last Arc. Every uniquely owned node is
        // dropped with previous=None; a shared tail remains owned by its users.
        // Arc::into_inner also handles simultaneous final releases correctly.
        let mut previous = self.previous.take();
        while let Some(source) = previous {
            let Some(mut source) = Arc::into_inner(source) else {
                break;
            };
            previous = source.previous.take();
        }
    }
}
/// A host-supplied scalar known before bytecode generation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CompileConstant {
    Null,
    Bool(bool),
    Int(i64),
    FloatBits(u64),
    Utf8(String),
}

#[derive(Debug, Clone)]
pub struct ExternalSymbol {
    /// Immutable scalar supplied by the host at compilation. Reads emit its
    /// value directly and constant conditions can discard unreachable branches.
    pub constant: Option<Arc<CompileConstant>>,
    /// Bound source information shared through module interfaces. This never
    /// replaces the declared native signature or changes runtime admission.
    pub source_type: Option<Arc<super::SourceType>>,
    pub sequence_callbacks: Option<SequenceCallbackContext>,
    pub name: String,
    pub reference: Option<Arc<SymbolReference>>,
    pub resolved_from: Option<Arc<ResolutionSource>>,
    pub ty: TypeHint,
    pub signature: Option<ExternalSignature>,
    /// Source class shape. The class value exposes static members; constructed
    /// values use the canonical named instance type and its instance members.
    pub class: Option<Arc<ExternalClass>>,
    /// A type declaration supplies annotations and has no source value. Ordinary
    /// objects with a named type keep this false and retain normal value links.
    pub type_only: bool,
    pub namespace: Option<NamespaceRef>,
    pub intrinsic: Option<Intrinsic>,
    /// A discarded call result is a source error; explicit wildcard bindings
    /// and lexical children collection consume the result.
    pub must_use_result: bool,
}

/// A registered named type's property or bound method. `symbol.ty` is the read
/// type; `write_type: None` makes the member read-only. Method signatures exclude
/// the already bound receiver and preserve real parameter names and defaults.
#[derive(Debug, Clone)]
pub struct ExternalMember {
    pub symbol: ExternalSymbol,
    pub write_type: Option<TypeHint>,
}
/// A source class's declaration contracts, shared through import aliases.
#[derive(Debug, Clone)]
pub struct ExternalClass {
    pub bases: Vec<String>,
    pub members: Vec<ExternalMember>,
    pub static_members: Vec<ExternalMember>,
}
impl ExternalSymbol {
    /// Declare a typed compile-time value with ordinary import identity.
    pub fn constant(name: impl Into<String>, value: CompileConstant) -> Self {
        use CompileConstant as Const;
        let ty = match &value {
            Const::Null => TypeHint::Null,
            Const::Bool(_) => TypeHint::Bool,
            Const::Int(_) => TypeHint::Int,
            Const::FloatBits(_) => TypeHint::Float,
            Const::Utf8(_) => TypeHint::String,
        };
        Self {
            constant: Some(Arc::new(value)),
            ..Self::value(name, ty)
        }
    }
    /// Use the exact registration identity; no ABI/capability/default registry
    /// is synthesized by the analyzer. Missing identity stays explicit as None.
    pub fn with_reference(mut self, reference: SymbolReference) -> Self {
        self.reference = Some(Arc::new(reference));
        self
    }
    pub(super) fn resolved_at(&mut self, module: &str, version: &str, namespace: bool) {
        let reference = SymbolReference {
            module: module.into(),
            version: version.into(),
            export: (!namespace).then(|| self.name.clone()),
        };
        if self.reference.is_none() {
            self.reference = Some(Arc::new(reference.clone()));
        }
        if self
            .resolved_from
            .as_ref()
            .is_some_and(|r| *r.reference == reference)
        {
            return;
        }
        let reference = if self.reference.as_ref().is_some_and(|r| **r == reference) {
            self.reference.as_ref().unwrap().clone()
        } else {
            Arc::new(reference)
        };
        self.resolved_from = Some(Arc::new(ResolutionSource {
            reference,
            previous: self.resolved_from.take(),
        }));
    }

    pub fn intrinsic(name: impl Into<String>, kind: Intrinsic) -> Self {
        Self {
            intrinsic: Some(kind),
            ..Self::dynamic(name)
        }
    }
    pub fn dynamic(name: impl Into<String>) -> Self {
        Self {
            constant: None,
            source_type: None,
            sequence_callbacks: None,
            name: name.into(),
            reference: None,
            resolved_from: None,
            ty: TypeHint::Any,
            signature: None,
            class: None,
            type_only: false,
            namespace: None,
            intrinsic: None,
            must_use_result: false,
        }
    }
    pub fn value(name: impl Into<String>, ty: TypeHint) -> Self {
        Self {
            constant: None,
            source_type: None,
            sequence_callbacks: None,
            name: name.into(),
            reference: None,
            resolved_from: None,
            ty,
            signature: None,
            class: None,
            type_only: false,
            namespace: None,
            intrinsic: None,
            must_use_result: false,
        }
    }
    pub fn function(name: impl Into<String>, signature: ExternalSignature) -> Self {
        Self {
            constant: None,
            source_type: None,
            sequence_callbacks: None,
            name: name.into(),
            reference: None,
            resolved_from: None,
            ty: TypeHint::Any,
            signature: Some(signature),
            class: None,
            type_only: false,
            namespace: None,
            intrinsic: None,
            must_use_result: false,
        }
    }
}
#[derive(Debug, Clone)]
pub struct ModuleInterface {
    pub canonical_path: String,
    pub version: String,
    /// Only public exports, never private environment slots.
    pub exports: Vec<ExternalSymbol>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImportKind {
    NamespaceOrSymbol,
    Symbol,
    Wildcard,
}
#[derive(Debug, Clone)]
pub struct ImportRequest {
    pub from: String,
    pub path: Vec<String>,
    pub kind: ImportKind,
}

/// One textual import after the host has applied its alias policy. Each viable
/// module path is rewritten independently. A bound namespace skips that step.
#[derive(Debug, Clone)]
pub struct CanonicalImport {
    /// Canonical identity of the importing module.
    pub from: String,
    /// Original path, including the export name, for binding and diagnostics.
    pub spelling: String,
    /// The syntax of the request selects which candidates are eligible.
    pub kind: ImportKind,
    namespace_alias: Option<String>,
    symbol_alias: Option<String>,
}

impl CanonicalImport {
    /// Access a member of a namespace whose module identity is already known.
    pub fn member(from: &str, namespace: &str, name: &str) -> Self {
        Self {
            from: from.into(),
            spelling: format!("{namespace}::{name}"),
            kind: ImportKind::Symbol,
            namespace_alias: None,
            symbol_alias: None,
        }
    }

    /// The candidate for an ungrouped import or a wildcard.
    pub fn namespace(&self) -> Option<&str> {
        (self.kind != ImportKind::Symbol)
            .then_some(self.namespace_alias.as_deref().unwrap_or(&self.spelling))
    }

    /// The candidate owner and original name of an explicitly requested or
    /// ungrouped symbol. A wildcard never selects a single export.
    pub fn symbol(&self) -> Option<(&str, &str)> {
        if self.kind == ImportKind::Wildcard {
            return None;
        }
        let (parent, name) = self.spelling.rsplit_once("::")?;
        Some((self.symbol_alias.as_deref().unwrap_or(parent), name))
    }

    /// Discover the namespace first, followed by the possible symbol owner.
    pub fn module_candidates(&self) -> impl Iterator<Item = &str> {
        self.namespace()
            .into_iter()
            .chain(self.symbol().map(|(module, _)| module))
    }
}

/// Replace the longest matching module prefix once for each candidate. An
/// explicit symbol's final name never participates in module alias lookup.
pub fn canonical_import(
    request: &ImportRequest,
    aliases: &BTreeMap<String, String>,
) -> CanonicalImport {
    let mut import = CanonicalImport {
        from: request.from.clone(),
        spelling: request.path.join("::"),
        kind: request.kind,
        namespace_alias: None,
        symbol_alias: None,
    };
    if aliases.is_empty() {
        return import;
    }
    let expand = |path: &str| {
        let mut prefix = path;
        loop {
            if let Some(target) = aliases.get(prefix) {
                return (target != prefix).then(|| format!("{target}{}", &path[prefix.len()..]));
            }
            prefix = prefix.rsplit_once("::")?.0;
        }
    };
    import.namespace_alias = import.namespace().and_then(expand);
    import.symbol_alias = import.symbol().and_then(|(owner, _)| expand(owner));
    import
}

#[derive(Debug, Clone)]
pub struct ResolvedImport {
    pub module: String,
    pub version: String,
    pub bindings: Vec<ExternalSymbol>,
}
impl ResolvedImport {
    pub(super) fn retain_references(mut self) -> Self {
        for symbol in &mut self.bindings {
            // A resolver may already have normalized the returned interface.
            // Preserve that hop verbatim: inferring its kind again from the
            // presence of a previous hop can turn a module into a fake export.
            if symbol.resolved_from.as_ref().is_some_and(|source| {
                source.reference.module == self.module && source.reference.version == self.version
            }) {
                continue;
            }
            let namespace = symbol
                .namespace
                .as_ref()
                .is_some_and(|n| n.module == self.module && n.version == self.version)
                && symbol.resolved_from.is_none()
                && symbol.reference.as_ref().is_none_or(|r| r.export.is_none());
            symbol.resolved_at(&self.module, &self.version, namespace);
        }
        self
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveError(pub String);
impl std::fmt::Display for ResolveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ResolveError {}
pub trait ModuleResolver {
    /// Expand a canonical source type alias referenced by an interface.
    fn type_alias(&self, _canonical_name: &str) -> Option<TypeHint> {
        None
    }
    /// A declared source enum's structural value contract.
    fn enum_type(&self, _canonical_name: &str) -> Option<TypeHint> {
        None
    }
    /// Whether this type has a complete, fixed member contract. A failed
    /// member lookup is a source error only when this returns true.
    fn has_closed_members(&self, _type_name: &str) -> bool {
        false
    }
    /// Resolve a real host type member without synthesizing a dynamic fallback.
    /// Source-only resolvers keep their existing module behavior by default.
    fn resolve_type_member(&mut self, _type_name: &str, _member: &str) -> Option<ExternalMember> {
        None
    }
    /// Return a trusted nominal relationship, or `None` when either type is not
    /// registered here and the existing runtime type check remains authoritative.
    fn is_named_subtype(&self, _actual: &str, _expected: &str) -> Option<bool> {
        None
    }
    /// The real callable contract of a named value, without inventing a member.
    fn resolve_type_call(&mut self, _name: &str) -> Option<ExternalSymbol> {
        None
    }
    /// The completed value produced by awaiting this registered named value.
    fn resolve_type_await(&mut self, _name: &str) -> Option<TypeHint> {
        None
    }
    /// Interpret a source path once before resolving imports or re-exports.
    fn canonical_request(&self, request: &ImportRequest) -> CanonicalImport {
        canonical_import(request, &BTreeMap::new())
    }
    /// Resolve the supplied candidates under the host's manifest, version
    /// and capability policy. A grouped symbol never becomes a namespace.
    fn resolve_canonical(
        &mut self,
        request: &CanonicalImport,
    ) -> Result<ResolvedImport, ResolveError>;
}
#[derive(Debug, Default)]
pub struct NoModules;
impl ModuleResolver for NoModules {
    fn resolve_canonical(
        &mut self,
        request: &CanonicalImport,
    ) -> Result<ResolvedImport, ResolveError> {
        Err(ResolveError(format!(
            "no resolver for {}",
            request.spelling
        )))
    }
}
/// In-memory interfaces for embedders/tests; production adapters can implement
/// the same trait using project manifests without changing the analyzer.
#[derive(Debug, Default, Clone)]
pub struct MemoryResolver {
    pub modules: BTreeMap<String, ModuleInterface>,
    pub aliases: BTreeMap<String, String>,
}
impl MemoryResolver {
    pub fn insert(&mut self, mut module: ModuleInterface) {
        for symbol in &mut module.exports {
            symbol.resolved_at(&module.canonical_path, &module.version, false);
        }
        self.modules.insert(module.canonical_path.clone(), module);
    }

    pub(super) fn lookup(&self, request: &CanonicalImport) -> Result<ResolvedImport, ResolveError> {
        let namespace = request.namespace().and_then(|path| self.modules.get(path));
        let symbol = request.symbol().and_then(|(path, name)| {
            let module = self.modules.get(path)?;
            let export = module.exports.iter().find(|export| export.name == name)?;
            Some((module, export))
        });
        let (module, bindings) = match (namespace, symbol) {
            (Some(_), Some(_)) => {
                return Err(ResolveError(format!(
                    "{} names both a module and symbol; select symbol with a grouped import",
                    request.spelling
                )));
            }
            (Some(module), None) if request.kind == ImportKind::Wildcard => {
                (module, module.exports.clone())
            }
            (Some(module), None) => {
                let name = request.spelling.rsplit("::").next().unwrap();
                let binding = ExternalSymbol {
                    namespace: Some(NamespaceRef {
                        module: module.canonical_path.clone(),
                        version: module.version.clone(),
                    }),
                    ..ExternalSymbol::value(name, TypeHint::Dict)
                };
                (module, vec![binding])
            }
            (None, Some((module, export))) => (module, vec![export.clone()]),
            (None, None) => {
                return Err(ResolveError(format!(
                    "module or public symbol {} was not found",
                    request.spelling
                )));
            }
        };
        Ok(ResolvedImport {
            module: module.canonical_path.clone(),
            version: module.version.clone(),
            bindings,
        }
        .retain_references())
    }
}

impl ModuleResolver for MemoryResolver {
    fn enum_type(&self, canonical_name: &str) -> Option<TypeHint> {
        let (module, name) = canonical_name.rsplit_once("::")?;
        let symbol = self
            .modules
            .get(module)?
            .exports
            .iter()
            .find(|symbol| symbol.name == name)?;
        matches!(symbol.ty, TypeHint::Enum { .. }).then(|| symbol.ty.clone())
    }
    fn canonical_request(&self, request: &ImportRequest) -> CanonicalImport {
        canonical_import(request, &self.aliases)
    }

    fn resolve_canonical(
        &mut self,
        request: &CanonicalImport,
    ) -> Result<ResolvedImport, ResolveError> {
        self.lookup(request)
    }
}
