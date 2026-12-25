//! Lowering from analyzed HIR to verified Aside bytecode.
mod budget;
mod build;
mod constants;
mod descriptors;
mod emit;
pub mod ir;
mod project;
mod registers;
mod resume;
mod signatures;
pub use project::{
    ProjectCompilation, ProjectError, ProjectModule, compile_project, compile_project_with_progress,
};
pub(crate) use resume::check_source as check_resume_source;

use crate::{
    TextRange,
    hir::{self, ExternalTarget},
};
use aside_vm::bytecode as bc;
pub use ir::{BlockId, IrModule};

#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_work: u64,
    pub max_capacity_bytes: usize,
    pub max_records: usize,
    pub max_instructions: usize,
    pub max_blocks: usize,
    pub max_registers: u32,
    pub max_depth: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            max_work: u64::MAX,
            max_capacity_bytes: isize::MAX as usize,
            max_records: u32::MAX as usize,
            max_instructions: u32::MAX as usize,
            max_blocks: u32::MAX as usize,
            max_registers: bc::MAX_REGISTERS,
            max_depth: 128,
        }
    }
}
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub work_units: u64,
    pub capacity_bytes: usize,
    pub capacity_peak_bytes: usize,
    pub records: usize,
    pub blocks: usize,
    pub instructions: usize,
    pub registers: u64,
    pub max_function_registers: u32,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Unsupported,
    MissingLink,
    LinkContract,
    Limit,
    Allocation,
    InvalidIr,
    Bytecode,
}
#[derive(Debug, Clone)]
pub struct Error {
    pub kind: ErrorKind,
    pub span: TextRange,
    pub detail: String,
    pub stats: Stats,
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?} at {:?}: {}", self.kind, self.span, self.detail)
    }
}
impl std::error::Error for Error {}

/// A trusted native implementation for one analyzed external reference.
#[derive(Debug, Clone, Copy)]
pub struct NativeLink<'a> {
    /// Copy the target from the corresponding [`hir::ExternalBinding`].
    pub target: ExternalTarget,
    /// Registration in the supplied verified package.
    pub native: bc::NativeId,
    /// Canonical registration identity supplied independently by the trusted linker.
    pub reference: &'a crate::semantic::SymbolReference,
    /// Independently registered source precision for this native. Runtime ABI
    /// admission remains exact; refined source types are checked against this
    /// declaration instead of being inferred from a coarse ABI `any`.
    pub source_signature: Option<&'a crate::semantic::ExternalSignature>,
}
/// A host compile extension for an already resolved canonical call. Expansions
/// retain the original callee and shared runtime argument binder. This input is
/// borrowed build data and never becomes VM state.
#[derive(Debug, Clone)]
pub struct CallExpansion {
    pub call: hir::NodeId,
    pub reference: crate::semantic::SymbolReference,
    /// Ordered evaluation plan. Naming every argument preserves source order
    /// even when a host replaces compile-time syntax with runtime data.
    pub arguments: Vec<ExpandedArgument>,
}
/// One named runtime argument and its original diagnostic source anchor.
#[derive(Debug, Clone)]
pub struct ExpandedArgument {
    pub name: String,
    pub source: hir::NodeId,
    pub value: ExpandedValue,
}
/// Values expressible by a compile extension using ordinary language lowering.
#[derive(Debug, Clone)]
pub enum ExpandedValue {
    Expression(hir::NodeId),
    Constant(bc::Const),
    /// Evaluate each expression once in entry order and construct one dictionary.
    Record(Vec<(String, hir::NodeId)>),
    /// Like `Record`, using the language's normal interpolation conversion for
    /// each value. No host-specific scalar formatting is introduced.
    TextRecord(Vec<(String, hir::NodeId)>),
}
/// The embedder supplies a trusted package with real native signatures,
/// capabilities, ABI and default function implementations. B02 verification
/// establishes format validity; trusting a host registration remains the
/// embedder's responsibility. Borrowed input storage is outside lowering's ledger.
#[derive(Debug, Default)]
pub struct Linkage<'a> {
    /// The trusted native seed shared by all links.
    pub package: Option<&'a bc::VerifiedProgram>,
    /// Keep the order of [`hir::AnalyzedModule::external_bindings`] and
    /// supply each target at most once. Aliases can share a native ID.
    pub natives: &'a [NativeLink<'a>],
    /// Sorted by call NodeId, with no duplicates. Exact canonical identity is
    /// checked against analysis before an expansion can suppress source syntax.
    pub expansions: &'a [CallExpansion],
}
#[derive(Debug, Clone, Copy)]
pub struct Options {
    pub limits: Limits,
    pub bytecode_limits: bc::Limits,
    /// Resolver-provided version token, independent of the preserved source version string.
    pub content_version: u64,
}
impl Default for Options {
    fn default() -> Self {
        Self {
            limits: Limits::default(),
            bytecode_limits: bc::Limits::default(),
            content_version: 1,
        }
    }
}

pub fn lower(
    module: &hir::AnalyzedModule,
    linkage: &Linkage<'_>,
    options: Options,
) -> Result<IrModule, Box<Error>> {
    build::lower(module, linkage, options)
}
#[derive(Debug)]
pub struct Compilation {
    pub program: bc::VerifiedProgram,
    /// Versioned current-code logical continuation contract.
    pub resume: aside_vm::resume::VerifiedResumeTable,
    pub stats: Stats,
    pub metadata: Metadata,
    pub entry: bc::FunctionId,
}
/// Exact source/resolver identities retained beside the numeric wire version.
/// Arc descriptors retain their original analysis/link identity.
#[derive(Debug)]
pub struct Metadata {
    pub entry_context: crate::semantic::AnalysisContext,
    pub functions: Vec<FunctionMetadata>,
    /// Module function identities retained after releasing their analyzed source.
    pub declarations: Vec<DeclarationMetadata>,
    pub canonical_path: String,
    pub source_version: String,
    pub imports: Vec<hir::Import>,
    pub external_bindings: Vec<hir::ExternalBinding>,
    pub bindings: Vec<BindingIdentity>,
    pub globals: Vec<GlobalIdentity>,
    pub natives: Vec<NativeIdentity>,
    pub symbol_count: u32,
    pub source_span: TextRange,
    pub(crate) resume_source: Vec<resume::SourceFlow>,
    pub(crate) state_source: Vec<resume::SourceState>,
    pub(crate) root_source: Option<resume::SourceRoot>,
    pub(crate) capacity_bytes: usize,
}
#[derive(Debug, Clone, Copy)]
pub struct FunctionMetadata {
    /// Indexed by the source HIR FunctionId. None means its enclosing branch
    /// was eliminated at compilation; default thunks are recorded separately.
    pub output: Option<bc::FunctionId>,
    pub declared_context: hir::DeclaredContext,
    pub known_wait: bool,
    pub dynamic_calls: bool,
}
/// A module-level function declaration and its final bytecode identities.
#[derive(Debug, Clone, Copy)]
pub struct DeclarationMetadata {
    pub name: bc::SymbolId,
    pub source_symbol: hir::SymbolId,
    pub source_function: hir::FunctionId,
    pub global: bc::GlobalId,
    pub output: bc::FunctionId,
    pub span: TextRange,
}
#[derive(Debug, Clone)]
pub struct NativeIdentity {
    pub target: ExternalTarget,
    pub native: bc::NativeId,
    pub reference: std::sync::Arc<crate::semantic::SymbolReference>,
}
#[derive(Debug, Clone, Copy)]
pub struct BindingIdentity {
    pub function: bc::FunctionId,
    pub binding: bc::BindingId,
    pub source: hir::SymbolId,
}
#[derive(Debug, Clone, Copy)]
pub struct GlobalIdentity {
    pub global: bc::GlobalId,
    pub source: hir::SymbolId,
}
impl Metadata {
    pub fn symbol_reference(&self, slot: hir::SymbolId) -> Option<hir::LocalSymbolRef<'_>> {
        (slot.0 < self.symbol_count).then_some(hir::LocalSymbolRef {
            module: &self.canonical_path,
            version: &self.source_version,
            slot,
        })
    }
}
impl IrModule {
    /// Consumes the IR, relocates block edges/regions and runs the shared verifier.
    /// Host declarations prove nominal method targets at logical resume points.
    pub fn emit(self, host_types: &[bc::HostTypeSupport]) -> Result<Compilation, Box<Error>> {
        emit::emit(self, host_types)
    }
}
/// Lower and verify one module with the host's independent nominal declarations.
pub fn compile(
    module: &hir::AnalyzedModule,
    linkage: &Linkage<'_>,
    host_types: &[bc::HostTypeSupport],
    options: Options,
) -> Result<Compilation, Box<Error>> {
    lower(module, linkage, options)?.emit(host_types)
}

/// Source nodes retained after folding pure compile-time conditions.
/// Use the same selection for host-generated products such as shader programs.
pub struct BranchSelection {
    nodes: Vec<u8>,
}
impl BranchSelection {
    pub fn contains(&self, node: hir::NodeId) -> bool {
        self.nodes[node.0 as usize] != 0
    }
}
/// Select executable branches while retaining the analyzer's diagnostics.
pub fn select_branches(
    module: &hir::AnalyzedModule,
    limits: Limits,
) -> Result<BranchSelection, Box<Error>> {
    let mut budget = budget::Budget::new(limits);
    Ok(BranchSelection {
        nodes: build::constants::selection(module, &mut budget)?,
    })
}

/// Fold a pure condition using resolved host constants and ordinary scalar
/// semantics. Runtime values return None. Host compilers charge the returned
/// work when sharing this evaluator with another source expansion pass.
pub fn fold_condition(
    module: &hir::AnalyzedModule,
    node: hir::NodeId,
    limits: Limits,
) -> Result<(Option<bool>, Stats), Box<Error>> {
    let mut budget = budget::Budget::new(limits);
    let value = build::constants::condition(module, node, &mut budget)?;
    Ok((value, budget.stats))
}
