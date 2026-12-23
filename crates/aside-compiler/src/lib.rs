//! Aside v1 lossless syntax and conservative semantic analysis.
//! Source analysis and bounded lowering to the shared bytecode format.
#[cfg(feature = "frontend")]
mod diagnostic;
#[cfg(feature = "frontend")]
pub mod documentation;
#[cfg(feature = "frontend")]
pub mod editor;
#[cfg(feature = "frontend")]
mod format;
#[cfg(feature = "frontend")]
pub mod hir;
#[cfg(feature = "frontend")]
pub mod lowering;
pub mod semantic;
#[cfg(feature = "frontend")]
pub mod strings;
mod type_names;
#[cfg(feature = "frontend")]
pub use semantic::{
    Analysis, AnalysisContext, AnalysisLimits, AnalysisOptions, analyze, analyze_module,
    analyze_source,
};
#[cfg(feature = "frontend")]
mod lexer;
#[cfg(feature = "frontend")]
mod parser;
#[cfg(feature = "frontend")]
mod progress;
#[cfg(feature = "frontend")]
pub use progress::{Progress, ProgressStage};
#[cfg(feature = "frontend")]
mod raw;
#[cfg(feature = "frontend")]
mod syntax;
#[cfg(feature = "frontend")]
pub use aside_syntax::GreenNode;
#[cfg(feature = "frontend")]
pub use diagnostic::*;
#[cfg(feature = "frontend")]
pub use format::{FormatError, format, format_parsed};
#[cfg(feature = "frontend")]
pub use lexer::{Lexed, Token, lex, lex_with_limits};
/// Shared source indexing for diagnostics and editor protocol adapters.
#[cfg(feature = "frontend")]
pub use line_index::{LineCol, LineIndex, WideEncoding, WideLineCol};
#[cfg(feature = "frontend")]
pub use parser::{EntryPoint, Parse, ParseOptions, parse, parse_with_options};
#[cfg(feature = "frontend")]
pub use syntax::*;
pub use text_size::{TextRange, TextSize};
/// Pinned Unicode XID table version used by this package.
#[cfg(feature = "frontend")]
pub const UNICODE_VERSION: (u8, u8, u8) = unicode_ident::UNICODE_VERSION;
/// Caller-configurable budgets. Source bytes are rejected before allocation;
/// other exhaustion preserves the remaining source as an error leaf.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_source_bytes: usize,
    pub max_tokens: usize,
    pub max_depth: usize,
    pub max_diagnostics: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            // Source locations use u32 byte offsets; there is no smaller author cap.
            max_source_bytes: u32::MAX as usize,
            max_tokens: u32::MAX as usize,
            max_depth: 128,
            max_diagnostics: 128,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceTooLarge {
    pub actual_bytes: usize,
    pub limit_bytes: usize,
}
impl std::fmt::Display for SourceTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "source is {} bytes; limit is {} bytes",
            self.actual_bytes, self.limit_bytes
        )
    }
}
impl std::error::Error for SourceTooLarge {}
#[cfg(feature = "frontend")]
impl Limits {
    pub(crate) fn normalized(mut self) -> Self {
        self.max_source_bytes = self.max_source_bytes.min(u32::MAX as usize);
        self.max_depth = self.max_depth.max(1);
        self.max_diagnostics = self.max_diagnostics.max(1);
        self
    }
    pub(crate) fn check(self, source: &str) -> Result<(), SourceTooLarge> {
        if source.len() > self.max_source_bytes {
            Err(SourceTooLarge {
                actual_bytes: source.len(),
                limit_bytes: self.max_source_bytes,
            })
        } else {
            Ok(())
        }
    }
}
