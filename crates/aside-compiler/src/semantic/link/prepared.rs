//! Prepare each discovered source without retaining its concrete syntax tree.
use super::*;

/// Source graph prepared one module at a time during dependency discovery.
/// Only compact HIR and source metadata survive each call to `push`.
#[derive(Default)]
pub struct PreparedProjectSources {
    pub(super) limits: AnalysisLimits,
    pub(super) sources: Vec<SourceModule>,
    pub(super) syntax: Vec<PreparedSyntax>,
    projected_paths: BTreeSet<String>,
    pub(super) source_bytes: usize,
    nodes: usize,
    pub(super) budget_exhausted: bool,
}

pub(super) enum PreparedSyntax {
    Projected(Result<Hir, Diagnostic>),
    Invalid {
        diagnostics: Vec<Diagnostic>,
        exhausted: bool,
    },
    Duplicate,
}

impl PreparedProjectSources {
    pub fn new(limits: AnalysisLimits) -> Self {
        Self {
            limits,
            ..Self::default()
        }
    }

    /// The limits used for both preparation and later project analysis.
    pub fn limits(&self) -> AnalysisLimits {
        self.limits
    }

    /// Discover this module's imports and retain its projection for later binding.
    /// Syntax diagnostics are available immediately. Complete-HIR projection
    /// failures are retained for the analysis phase, after import discovery.
    pub fn push(&mut self, input: &SourceModule) -> Result<ImportDiscovery, SourceTooLarge> {
        let source_bytes = self.source_bytes.saturating_add(input.source.len());
        if self.budget_exhausted
            || self.sources.len() >= self.limits.max_modules
            || source_bytes > self.limits.max_total_source_bytes
        {
            self.budget_exhausted = true;
            return Ok(ImportDiscovery {
                requests: Vec::new(),
                diagnostics: vec![project_budget_diagnostic()],
            });
        }
        let (syntax, discovery) = if self.projected_paths.contains(&input.canonical_path) {
            (
                PreparedSyntax::Duplicate,
                ImportDiscovery {
                    requests: Vec::new(),
                    diagnostics: Vec::new(),
                },
            )
        } else {
            let parsed = crate::parse(&input.source)?;
            if parsed.is_ok() {
                let hir = super::project::project_source(
                    &parsed,
                    input.source.clone(),
                    AnalysisLimits {
                        max_nodes: self.limits.max_nodes.saturating_sub(self.nodes),
                        ..self.limits
                    },
                );
                let discovery = match &hir {
                    Ok(hir) => {
                        self.nodes += hir.nodes.len();
                        self.projected_paths.insert(input.canonical_path.clone());
                        if parsed.import_offsets().is_empty() {
                            ImportDiscovery {
                                requests: Vec::new(),
                                diagnostics: Vec::new(),
                            }
                        } else {
                            imports_from_hir(hir, &input.canonical_path)
                        }
                    }
                    Err(_) => discover_parsed_imports(
                        &parsed,
                        &input.source,
                        &input.canonical_path,
                        self.limits,
                    ),
                };
                (PreparedSyntax::Projected(hir), discovery)
            } else {
                (
                    PreparedSyntax::Invalid {
                        diagnostics: parsed.diagnostics().to_vec(),
                        exhausted: parsed.exhausted(),
                    },
                    ImportDiscovery {
                        requests: Vec::new(),
                        diagnostics: parsed.diagnostics().to_vec(),
                    },
                )
            }
        };
        self.sources.push(input.clone());
        self.syntax.push(syntax);
        self.source_bytes = source_bytes;
        Ok(discovery)
    }
}
