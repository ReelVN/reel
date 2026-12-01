//! Lower analyzed source against the host's trusted declarations.
use super::{HostTypeSupport, NativeContract, seed};
use aside_compiler::semantic::{ExternalSignature, SymbolReference};
use aside_compiler::{
    hir::{AnalyzedModule, ExternalBindingKind},
    lowering::{ExternalTarget, NativeLink},
};
use aside_vm::bytecode as bc;
use std::collections::HashMap;

#[derive(Debug)]
pub enum BuildError {
    Format(bc::Error),
    Lowering(Box<aside_compiler::lowering::Error>),
}
impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for BuildError {}

/// Borrowed host compile plans, one set per analyzed module. Empty plans leave
/// ordinary source lowering unchanged. Single-module compilation accepts at
/// most one set; project compilation requires one set per module when present.
#[derive(Default)]
pub struct CompileOptions<'a> {
    pub lowering: aside_compiler::lowering::Options,
    pub expansions: &'a [Vec<aside_compiler::lowering::CallExpansion>],
}
impl From<aside_compiler::lowering::Options> for CompileOptions<'_> {
    fn from(lowering: aside_compiler::lowering::Options) -> Self {
        Self {
            lowering,
            expansions: &[],
        }
    }
}

type NativeDeclarations<'a> =
    HashMap<SymbolReference, (bc::NativeId, Option<&'a ExternalSignature>)>;

fn native_declarations<'a>(
    contracts: &[NativeContract],
    source_declarations: &'a [crate::source::Declaration],
) -> NativeDeclarations<'a> {
    let mut signatures = HashMap::with_capacity(source_declarations.len());
    for declaration in source_declarations {
        if let Some(reference) = declaration.symbol.reference.as_deref() {
            signatures
                .entry(reference)
                .or_insert(declaration.symbol.signature.as_ref());
        }
    }
    let mut natives = HashMap::with_capacity(contracts.len());
    for (index, contract) in contracts.iter().enumerate() {
        let reference = contract.reference();
        let signature = signatures.get(&reference).copied().flatten();
        natives
            .entry(reference)
            .or_insert((bc::NativeId(index as u32), signature));
    }
    natives
}

fn native_links<'a>(
    module: &AnalyzedModule,
    declarations: &'a NativeDeclarations<'_>,
) -> Vec<NativeLink<'a>> {
    module
        .external_bindings()
        .iter()
        .filter(|binding| binding.kind == ExternalBindingKind::Reference)
        .filter_map(|binding| {
            let reference = binding.descriptor.reference.as_deref()?;
            let (reference, &(native, source_signature)) = declarations.get_key_value(reference)?;
            let target = binding
                .symbol
                .map(ExternalTarget::Symbol)
                .or_else(|| binding.node.map(ExternalTarget::Node))?;
            Some(NativeLink {
                target,
                native,
                reference,
                source_signature,
            })
        })
        .collect()
}

/// Lower one analyzed module using independently registered native source types,
/// runtime ABI contracts and host nominal declarations.
pub fn lower(
    module: &aside_compiler::hir::AnalyzedModule,
    contracts: &[NativeContract],
    source_declarations: &[crate::source::Declaration],
    types: &[HostTypeSupport],
    capabilities: &[String],
    options: CompileOptions<'_>,
) -> Result<aside_compiler::lowering::Compilation, BuildError> {
    use aside_compiler::lowering::{self, Linkage};
    if options.expansions.len() > 1 {
        return Err(BuildError::Lowering(Box::new(lowering::Error {
            kind: lowering::ErrorKind::LinkContract,
            span: module.hir().node(aside_compiler::hir::NodeId(0)).span,
            detail: "single-module compilation accepts one expansion set".into(),
            stats: Default::default(),
        })));
    }
    let expansions = options.expansions.first().map_or(&[][..], Vec::as_slice);
    let options = options.lowering;
    let seed = seed(contracts, types, capabilities, options.content_version)
        .map_err(BuildError::Format)?;
    let declarations = native_declarations(contracts, source_declarations);
    let links = native_links(module, &declarations);
    lowering::compile(
        module,
        &Linkage {
            package: Some(&seed),
            natives: &links,
            expansions,
        },
        types,
        options,
    )
    .map_err(BuildError::Lowering)
}

/// Lower a source graph using one trusted source/ABI registration, nominal seed
/// and final B01 verification. Each analyzed module is released after lowering.
pub fn lower_project(
    modules: Vec<aside_compiler::hir::AnalyzedModule>,
    plan: &aside_compiler::semantic::ModulePlan,
    contracts: &[NativeContract],
    source_declarations: &[crate::source::Declaration],
    types: &[HostTypeSupport],
    capabilities: &[String],
    options: CompileOptions<'_>,
) -> Result<aside_compiler::lowering::ProjectCompilation, aside_compiler::lowering::ProjectError> {
    lower_project_with_progress(
        modules,
        plan,
        contracts,
        source_declarations,
        types,
        capabilities,
        options,
        &mut |_| {},
    )
}

/// Run the same pipeline while reporting completed stages and modules.
#[allow(clippy::too_many_arguments)]
pub fn lower_project_with_progress(
    modules: Vec<aside_compiler::hir::AnalyzedModule>,
    plan: &aside_compiler::semantic::ModulePlan,
    contracts: &[NativeContract],
    source_declarations: &[crate::source::Declaration],
    types: &[HostTypeSupport],
    capabilities: &[String],
    options: CompileOptions<'_>,
    progress: &mut dyn FnMut(aside_compiler::Progress),
) -> Result<aside_compiler::lowering::ProjectCompilation, aside_compiler::lowering::ProjectError> {
    use aside_compiler::lowering;
    let expansions = options.expansions;
    let options = options.lowering;
    let seed = seed(contracts, types, capabilities, options.content_version).map_err(|error| {
        lowering::ProjectError {
            module: "<host>".into(),
            error: Box::new(lowering::Error {
                kind: lowering::ErrorKind::Bytecode,
                span: aside_compiler::TextRange::empty(0.into()),
                detail: error.to_string(),
                stats: Default::default(),
            }),
        }
    })?;
    let declarations = native_declarations(contracts, source_declarations);
    let links: Vec<_> = modules
        .iter()
        .map(|module| native_links(module, &declarations))
        .collect();
    lowering::compile_project_with_progress(
        modules, plan, &seed, types, &links, expansions, options, progress,
    )
}
