//! Aside v1 editor services over the shared lossless and semantic frontend.
//! Host names, types and declaration documents are injected by the embedding tool.
mod code_actions;
mod document;
mod document_links;
mod folding;
mod host;
mod position;
mod queries;
mod references;
mod semantic_tokens;
mod server;
mod syntax_queries;
#[cfg(test)]
mod tests;
mod workspace;
pub use document::DocumentAnalysis;
pub use host::{
    HostContext, HostDeclaration, HostDocument, HostDocumentReference, HostLocation,
    ParameterDefault, PropertyParameterGroup, ServerOptions, SourceAnalysis, SourceCompletion,
    SourceCompletions, SourceFeatures, SourceHover, SourceRootQuery,
};
pub use server::{run_connection, run_stdio};
