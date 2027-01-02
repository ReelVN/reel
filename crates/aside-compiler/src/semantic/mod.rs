//! Conservative semantic analysis. Unknown dynamic behavior remains a runtime obligation.
mod host;
pub mod modules;
mod source_types;
pub use host::{ExternalType, HostEnvironment, HostResolver};
pub use modules::*;
pub use source_types::{SourceDefinition, SourceMember, SourceShape, SourceType};

#[cfg(feature = "frontend")]
pub(crate) mod admission;
#[cfg(feature = "frontend")]
pub(crate) mod analysis;
#[cfg(feature = "frontend")]
pub use analysis::{
    Analysis, AnalysisContext, AnalysisFailure, AnalysisLimits, AnalysisOptions, EnclosingBinding,
    analyze, analyze_module, analyze_source,
};
#[cfg(feature = "frontend")]
use analysis::{inferred_await_diagnostics, invalid_await, needs_source_types};
#[cfg(feature = "frontend")]
mod bind;
#[cfg(feature = "frontend")]
mod builtin_methods;
#[cfg(feature = "frontend")]
pub use builtin_methods::{
    BuiltinCatalog, BuiltinMember, BuiltinTypeMembers, builtin_catalog, builtin_members,
};
#[cfg(feature = "frontend")]
pub(crate) mod effects;
#[cfg(feature = "frontend")]
mod enumerations;
#[cfg(feature = "frontend")]
mod forms;
#[cfg(feature = "frontend")]
mod imports;
#[cfg(feature = "frontend")]
pub(crate) mod link;
#[cfg(feature = "frontend")]
pub use link::{
    ImportDiscovery, ModuleDiagnostic, ModulePlan, PreparedProjectSources, ProjectAnalysis,
    SourceModule, analyze_prepared_project_with_progress, analyze_project,
    analyze_project_with_progress, discover_imports,
};
#[cfg(feature = "frontend")]
mod patterns;
#[cfg(feature = "frontend")]
mod project;
#[cfg(feature = "frontend")]
pub use source_types::SourceTypes;
#[cfg(feature = "frontend")]
mod type_aliases;
#[cfg(feature = "frontend")]
mod types;
#[cfg(feature = "frontend")]
pub use crate::type_names::BUILTIN_TYPE_NAMES;
