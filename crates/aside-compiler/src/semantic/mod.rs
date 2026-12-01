//! Conservative semantic analysis. Unknown dynamic behavior remains a runtime obligation.
pub mod modules;
mod source_types;
pub use modules::*;
pub use source_types::{SourceDefinition, SourceMember, SourceShape, SourceType};

#[cfg(feature = "frontend")]
mod analysis;
#[cfg(feature = "frontend")]
pub use analysis::{
    Analysis, AnalysisContext, AnalysisFailure, AnalysisLimits, AnalysisOptions, EnclosingBinding,
    analyze, analyze_module, analyze_source,
};
#[cfg(feature = "frontend")]
pub(crate) use analysis::{editor_analysis, editor_imports, editor_interface};
#[cfg(feature = "frontend")]
use analysis::{infer_source_types, inferred_await_diagnostics, invalid_await, needs_source_types};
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
mod link;
#[cfg(feature = "frontend")]
pub use link::*;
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
pub use types::BUILTIN_TYPE_NAMES;
