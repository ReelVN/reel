//! Bounded analysis of parsed source and editor fragments.
use super::{ExternalSymbol, ImportRequest, ModuleInterface, ModuleResolver, TypeHint};
use super::{bind, link, project, source_types};
use crate::hir::{AnalysisStats, AnalyzedModule, Hir};
use crate::{Diagnostic, Limits, Parse, ParseOptions, SourceTooLarge, parse_with_options};
use std::sync::Arc;

#[derive(Debug, Clone, Copy)]
pub struct AnalysisLimits {
    pub max_nodes: usize,
    pub max_symbols: usize,
    pub max_captures: usize,
    pub max_work: usize,
    pub max_diagnostics: usize,
    pub max_depth: usize,
    pub max_imports: usize,
    pub max_modules: usize,
    pub max_total_source_bytes: usize,
}
impl Default for AnalysisLimits {
    fn default() -> Self {
        Self {
            max_nodes: u32::MAX as usize,
            max_symbols: u32::MAX as usize,
            max_captures: u32::MAX as usize,
            max_work: usize::MAX,
            max_diagnostics: 128,
            max_depth: 128,
            max_imports: u32::MAX as usize,
            max_modules: u32::MAX as usize,
            max_total_source_bytes: isize::MAX as usize,
        }
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalysisContext {
    Module,
    Function,
    Generator,
    NoWait,
}
/// A binding supplied by the real surrounding author scope of a fragment.
#[derive(Debug, Clone)]
pub struct EnclosingBinding {
    pub symbol: ExternalSymbol,
    pub mutable: bool,
}
#[derive(Debug, Clone)]
pub struct AnalysisOptions {
    pub module: String,
    /// Display path retained in source maps, independent of the logical module.
    /// In-memory callers may omit it and use the module name as their source label.
    pub source_path: Option<String>,
    pub version: String,
    pub context: AnalysisContext,
    pub limits: AnalysisLimits,
    /// Shared host globals and prelude bindings in declaration order.
    pub hosts: Arc<[ExternalSymbol]>,
    pub enclosing: Vec<EnclosingBinding>,
}
impl Default for AnalysisOptions {
    fn default() -> Self {
        Self {
            module: "main".into(),
            source_path: None,
            version: "source".into(),
            context: AnalysisContext::Module,
            limits: AnalysisLimits::default(),
            hosts: Arc::default(),
            enclosing: Vec::new(),
        }
    }
}

/// Facts and diagnostics before the strict compilation decision. Recovery
/// queries borrow a read-only module view even when some declarations failed.
#[derive(Debug, Clone)]
pub struct ModuleReport {
    pub(crate) module: Option<AnalyzedModule>,
    pub diagnostics: Vec<Diagnostic>,
    pub exhausted: bool,
    pub stats: AnalysisStats,
}

impl ModuleReport {
    pub(super) fn is_clean(&self) -> bool {
        self.diagnostics.is_empty() && !self.exhausted
    }
}

/// Strict analysis exposes a lowering input only after all checks succeed.
#[derive(Debug, Clone)]
pub struct Analysis {
    module: Option<AnalyzedModule>,
    pub diagnostics: Vec<Diagnostic>,
    pub exhausted: bool,
    pub stats: AnalysisStats,
}
impl Analysis {
    pub fn is_ok(&self) -> bool {
        self.module.is_some() && self.diagnostics.is_empty() && !self.exhausted
    }
    pub fn module(&self) -> Option<&AnalyzedModule> {
        self.module.as_ref()
    }
    pub fn into_module(self) -> Result<AnalyzedModule, AnalysisFailure> {
        match self.module {
            Some(module) => Ok(module),
            None => Err(AnalysisFailure {
                diagnostics: self.diagnostics,
                exhausted: self.exhausted,
            }),
        }
    }
}
#[derive(Debug, Clone)]
pub struct AnalysisFailure {
    pub diagnostics: Vec<Diagnostic>,
    pub exhausted: bool,
}

/// Check a complete parse for compilation, refusing partial syntax or binding facts.
pub fn analyze(
    parsed: &Parse,
    options: &AnalysisOptions,
    resolver: &mut dyn ModuleResolver,
) -> Analysis {
    if !parsed.is_ok() {
        return Analysis {
            module: None,
            diagnostics: parsed.diagnostics().to_vec(),
            exhausted: parsed.exhausted(),
            stats: AnalysisStats::default(),
        };
    }
    let mut report = analyze_hir(project::project(parsed, options.limits), options, resolver);
    if report.is_clean() && report.module.as_ref().is_some_and(needs_source_types) {
        infer_source_types(&mut report, options, resolver);
    }
    Analysis {
        module: if report.is_clean() {
            report.module
        } else {
            None
        },
        diagnostics: report.diagnostics,
        exhausted: report.exhausted,
        stats: report.stats,
    }
}

fn analyze_hir(
    projection: Result<Hir, Diagnostic>,
    options: &AnalysisOptions,
    resolver: &mut dyn ModuleResolver,
) -> ModuleReport {
    let hir = match projection {
        Ok(hir) => hir,
        Err(diagnostic) => {
            return ModuleReport {
                module: None,
                diagnostics: vec![diagnostic],
                exhausted: true,
                stats: AnalysisStats::default(),
            };
        }
    };
    let mut analysis = bind::bind_module(hir, options, resolver, false);
    if !analysis.exhausted
        && let Some(module) = &mut analysis.module
    {
        let mut diagnostics = Vec::new();
        let limits = AnalysisLimits {
            max_work: options
                .limits
                .max_work
                .saturating_sub(analysis.stats.work_units),
            max_diagnostics: options
                .limits
                .max_diagnostics
                .max(1)
                .saturating_sub(analysis.diagnostics.len()),
            ..options.limits
        };
        let (work, exhausted) =
            super::effects::check(std::slice::from_mut(module), limits, &mut diagnostics);
        let admission_work = super::admission::check(
            std::slice::from_mut(module),
            limits,
            &mut diagnostics,
        );
        analysis
            .diagnostics
            .extend(diagnostics.into_iter().map(|item| item.diagnostic));
        analysis.exhausted |= exhausted;
        analysis.stats.work_units = analysis
            .stats
            .work_units
            .saturating_add(work)
            .saturating_add(admission_work);
        module.stats.work_units = analysis.stats.work_units;
    }
    analysis
}

/// Real source pipeline. Block fragments use their explicit author execution context.
pub fn analyze_source(
    source: &str,
    parse: ParseOptions,
    options: &AnalysisOptions,
    resolver: &mut dyn ModuleResolver,
) -> Result<Analysis, SourceTooLarge> {
    Ok(analyze(
        &parse_with_options(source, parse)?,
        options,
        resolver,
    ))
}
pub fn analyze_module(
    source: &str,
    options: &AnalysisOptions,
    resolver: &mut dyn ModuleResolver,
) -> Result<Analysis, SourceTooLarge> {
    analyze_source(
        source,
        ParseOptions {
            limits: Limits::default(),
            ..Default::default()
        },
        options,
        resolver,
    )
}

/// Analyze the original lossless tree while retaining useful facts after errors.
pub fn recover_module(
    parsed: &Parse,
    options: &AnalysisOptions,
    resolver: &mut dyn ModuleResolver,
) -> ModuleReport {
    let mut report = analyze_hir(
        project::project_editor(parsed, options.limits),
        options,
        resolver,
    );
    infer_source_types(&mut report, options, resolver);
    report
        .diagnostics
        .splice(0..0, parsed.diagnostics().iter().cloned());
    report.exhausted |= parsed.exhausted();
    report
}

pub(super) fn needs_source_types(module: &AnalyzedModule) -> bool {
    !module.inferred_awaits.is_empty()
}

fn infer_source_types(
    analysis: &mut ModuleReport,
    options: &AnalysisOptions,
    resolver: &mut dyn ModuleResolver,
) {
    if analysis.exhausted {
        return;
    }
    let Some(module) = &mut analysis.module else {
        return;
    };
    let result = source_types::analyze(
        std::slice::from_mut(module),
        resolver,
        AnalysisLimits {
            max_work: options
                .limits
                .max_work
                .saturating_sub(analysis.stats.work_units),
            ..options.limits
        },
    );
    let work = match result {
        Ok(work) => {
            let remaining = options
                .limits
                .max_diagnostics
                .max(1)
                .saturating_sub(analysis.diagnostics.len());
            analysis
                .diagnostics
                .extend(inferred_await_diagnostics(module, resolver).take(remaining));
            work
        }
        Err(work) => {
            if work
                > options
                    .limits
                    .max_work
                    .saturating_sub(analysis.stats.work_units)
            {
                analysis.exhausted = true;
                analysis.diagnostics.push(Diagnostic::error(
                    crate::DiagnosticCode::BudgetExceeded,
                    module.hir.node(crate::hir::NodeId(0)).span,
                    "source type inference work budget exceeded",
                ));
            }
            work
        }
    };
    analysis.stats.work_units = analysis.stats.work_units.saturating_add(work);
    module.stats.work_units = analysis.stats.work_units;
}

pub(super) fn inferred_await_diagnostics(
    module: &AnalyzedModule,
    resolver: &mut dyn ModuleResolver,
) -> impl Iterator<Item = Diagnostic> {
    fn non_awaitable(ty: &TypeHint, resolver: &mut dyn ModuleResolver) -> bool {
        match ty {
            TypeHint::Union(cases) => {
                !cases.is_empty() && cases.iter().all(|case| non_awaitable(case, resolver))
            }
            TypeHint::Named(name) => {
                resolver.resolve_type_await(name).is_none() && resolver.has_closed_members(name)
            }
            TypeHint::Any | TypeHint::Future | TypeHint::Closure | TypeHint::Callable(..) => false,
            _ => true,
        }
    }
    let mut diagnostics = Vec::new();
    for &node in &module.inferred_awaits {
        let crate::hir::Form::Unary { value, .. } = module.hir.node(node).form else {
            unreachable!("await candidate must be a prefix expression");
        };
        if let Some(result) = module.source_types.value(value)
            && non_awaitable(&result.ty, resolver)
        {
            diagnostics.push(invalid_await(&module.hir, node));
        }
    }
    diagnostics.into_iter()
}

pub(super) fn invalid_await(hir: &crate::hir::Hir, node: crate::hir::NodeId) -> Diagnostic {
    let crate::hir::Form::Unary { operator, value } = hir.node(node).form else {
        unreachable!("await must be a prefix expression");
    };
    let between = crate::TextRange::new(operator.span.end(), hir.node(value).span.start());
    let spaces = hir
        .text(between)
        .bytes()
        .take_while(|byte| matches!(byte, b' ' | b'\t'))
        .count();
    let mut diagnostic = Diagnostic::error(
        crate::DiagnosticCode::TypeMismatch,
        operator.span,
        "await requires an Awaitable. Use the result directly",
    );
    diagnostic.fix = Some(crate::diagnostic::Fix {
        range: crate::TextRange::new(
            operator.span.start(),
            operator.span.end() + crate::TextSize::from(spaces as u32),
        ),
        replacement: String::new(),
    });
    diagnostic
}

/// Project public declarations from a recoverable tree using the linker's interface rules.
pub fn recover_interface(
    parsed: &Parse,
    module: String,
    version: String,
    limits: AnalysisLimits,
) -> Result<ModuleInterface, Diagnostic> {
    let hir = project::project_editor(parsed, limits)?;
    let exports = link::declarations(&hir, &module, &version);
    Ok(ModuleInterface {
        canonical_path: module,
        version,
        exports,
    })
}

/// Discover imports in a possibly incomplete tree. Empty groups and paths ending
/// in `::` retain a module hint for completion without introducing bound names.
pub fn recover_imports(
    parsed: &Parse,
    module: &str,
    limits: AnalysisLimits,
) -> Result<Vec<(ImportRequest, crate::TextRange)>, Diagnostic> {
    let hir = project::project_editor(parsed, limits)?;
    let requests = super::imports::Projection::Completion.discover(&hir, module);
    Ok(requests)
}
