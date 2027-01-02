//! Source-module linking. Imports are resolved before initialization; legal SCCs
//! are retained, with initialized-state runtime checks on imported value reads.
use super::imports::Projection;
use super::types::type_hint;
use super::*;
use crate::hir::{Form, Hir, HirKind as H, NameId, NodeId};
use crate::{
    Diagnostic, DiagnosticCode as D, Parse, SourceTooLarge, SyntaxKind as K, TextRange, TextSize,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::Arc,
};

/// A module's identity and a single source of truth for its contents.
/// Strict compilation uses shared UTF-8 text. Editor queries borrow a lossless `&Parse`.
#[derive(Debug, Clone)]
pub struct SourceModule<S = Arc<str>> {
    /// Resolved import path.
    pub canonical_path: String,
    /// Physical path or document URI for diagnostics.
    pub source_path: Option<String>,
    /// Version supplied by the project or document owner.
    pub version: String,
    /// Text to compile or a borrowed syntax tree to query.
    pub source: S,
}

impl<S> SourceModule<S> {
    fn with_source<T>(&self, source: T) -> SourceModule<T> {
        SourceModule {
            canonical_path: self.canonical_path.clone(),
            source_path: self.source_path.clone(),
            version: self.version.clone(),
            source,
        }
    }
}

#[derive(Debug)]
pub struct ImportDiscovery {
    pub requests: Vec<(ImportRequest, TextRange)>,
    pub diagnostics: Vec<Diagnostic>,
}

mod prepared;
pub use prepared::PreparedProjectSources;
use prepared::PreparedSyntax;

/// File providers discover dependencies through the same parsed import forms
/// as analysis. All syntax diagnostics are preserved; only import subtrees enter
/// the dependency projection. Full analysis separately admits the source bodies.
/// This performs no IO and does not manufacture module interfaces.
pub fn discover_imports(
    source: &str,
    module: &str,
    limits: AnalysisLimits,
) -> Result<ImportDiscovery, SourceTooLarge> {
    let parsed = crate::parse(source)?;
    Ok(discover_parsed_imports(&parsed, source, module, limits))
}

fn discover_parsed_imports(
    parsed: &Parse,
    source: &str,
    module: &str,
    limits: AnalysisLimits,
) -> ImportDiscovery {
    if !parsed.is_ok() {
        return ImportDiscovery {
            requests: Vec::new(),
            diagnostics: parsed.diagnostics().to_vec(),
        };
    }
    if parsed.import_offsets().is_empty() && limits.max_nodes != 0 {
        return ImportDiscovery {
            requests: Vec::new(),
            diagnostics: Vec::new(),
        };
    }
    match super::project::project_imports(parsed, source, limits) {
        Ok(hir) => imports_from_hir(&hir, module),
        Err(diagnostic) => ImportDiscovery {
            requests: Vec::new(),
            diagnostics: vec![diagnostic],
        },
    }
}

fn imports_from_hir(hir: &Hir, module: &str) -> ImportDiscovery {
    ImportDiscovery {
        requests: Projection::Source.discover(hir, module),
        diagnostics: Vec::new(),
    }
}
#[derive(Debug, Clone)]
pub struct ModuleDiagnostic {
    pub module: String,
    pub diagnostic: Diagnostic,
}
#[derive(Debug, Clone, Default)]
pub struct ModulePlan {
    /// Value dependencies precede users; each SCC is sorted by canonical path.
    pub components: Vec<Vec<String>>,
    pub initialization_order: Vec<String>,
}
/// Linked source facts and diagnostics, including partially resolved modules.
#[derive(Debug, Clone)]
pub struct ProjectReport {
    pub(crate) modules: Vec<crate::hir::AnalyzedModule>,
    pub diagnostics: Vec<ModuleDiagnostic>,
    pub plan: ModulePlan,
    pub exhausted: bool,
}

/// Strict compilation exposes a project's lowering inputs together or none at all.
#[derive(Debug, Clone)]
pub struct ProjectAnalysis {
    modules: Option<Vec<crate::hir::AnalyzedModule>>,
    pub diagnostics: Vec<ModuleDiagnostic>,
    pub plan: ModulePlan,
    pub exhausted: bool,
}
impl ProjectAnalysis {
    pub fn into_modules(self) -> Result<Vec<crate::hir::AnalyzedModule>, Self> {
        if self.is_ok() {
            Ok(self.modules.unwrap())
        } else {
            Err(self)
        }
    }
    pub fn is_ok(&self) -> bool {
        self.modules.is_some() && self.diagnostics.is_empty() && !self.exhausted
    }
    pub fn modules(&self) -> Option<&[crate::hir::AnalyzedModule]> {
        self.modules.as_deref()
    }
}
struct Overlay<'a> {
    memory: &'a mut MemoryResolver,
    fallback: &'a mut dyn ModuleResolver,
    aliases: &'a BTreeMap<String, TypeHint>,
}

impl ExternalClass {
    fn member(&self, name: &str) -> Option<&ExternalMember> {
        self.members.iter().find(|entry| entry.symbol.name == name)
    }
}

impl MemoryResolver {
    fn source_class(&self, qualified: &str) -> Option<&ExternalClass> {
        let (module, name) = qualified.rsplit_once("::")?;
        self.modules
            .get(module)?
            .exports
            .iter()
            .find(|symbol| symbol.name == name)?
            .class
            .as_deref()
    }

    // Search direct declarations before allocating a queue for base classes.
    fn find_in_classes<T>(
        &self,
        ty: &str,
        mut find: impl FnMut(&str, Option<&ExternalClass>) -> Option<T>,
    ) -> Option<T> {
        let class = self.source_class(ty);
        if let Some(result) = find(ty, class) {
            return Some(result);
        }
        self.find_in_bases(class?, Some(ty), find)
    }

    // Visit ancestors breadth-first in declaration order. A re-export can
    // supply a class directly without looking it up by its exported name.
    fn find_in_bases<T>(
        &self,
        class: &ExternalClass,
        already_checked: Option<&str>,
        mut find: impl FnMut(&str, Option<&ExternalClass>) -> Option<T>,
    ) -> Option<T> {
        if class.bases.is_empty() {
            return None;
        }
        let mut visited = BTreeSet::from_iter(already_checked);
        let mut pending: VecDeque<_> = class.bases.iter().map(String::as_str).collect();
        while let Some(name) = pending.pop_front() {
            if !visited.insert(name) {
                continue;
            }
            let class = self.source_class(name);
            if let Some(result) = find(name, class) {
                return Some(result);
            }
            if let Some(class) = class {
                pending.extend(class.bases.iter().map(String::as_str));
            }
        }
        None
    }
}

impl ModuleResolver for Overlay<'_> {
    fn type_alias(&self, canonical_name: &str) -> Option<TypeHint> {
        self.aliases
            .get(canonical_name)
            .cloned()
            .or_else(|| self.fallback.type_alias(canonical_name))
    }
    fn enum_type(&self, canonical_name: &str) -> Option<TypeHint> {
        self.memory
            .enum_type(canonical_name)
            .or_else(|| self.fallback.enum_type(canonical_name))
    }
    fn has_closed_members(&self, type_name: &str) -> bool {
        let open_base = self.memory.find_in_classes(type_name, |name, class| {
            (class.is_none() && !self.fallback.has_closed_members(name)).then_some(())
        });
        open_base.is_none()
    }
    fn resolve_type_member(&mut self, type_name: &str, member: &str) -> Option<ExternalMember> {
        self.memory
            .find_in_classes(type_name, |name, class| match class {
                Some(class) => class.member(member).cloned(),
                None => self.fallback.resolve_type_member(name, member),
            })
    }
    fn is_named_subtype(&self, actual: &str, expected: &str) -> Option<bool> {
        self.fallback.is_named_subtype(actual, expected)
    }
    fn resolve_type_call(&mut self, name: &str) -> Option<ExternalSymbol> {
        self.fallback.resolve_type_call(name)
    }
    fn resolve_type_await(&mut self, name: &str) -> Option<TypeHint> {
        self.fallback.resolve_type_await(name)
    }
    fn canonical_request(&self, request: &ImportRequest) -> CanonicalImport {
        self.fallback.canonical_request(request)
    }
    fn resolve_canonical(
        &mut self,
        request: &CanonicalImport,
    ) -> Result<ResolvedImport, ResolveError> {
        // A private or missing export in a source module cannot be bypassed
        // by resolving the same path against a host interface.
        if request
            .module_candidates()
            .any(|path| self.memory.modules.contains_key(path))
        {
            self.memory.lookup(request)
        } else {
            self.fallback.resolve_canonical(request)
        }
    }
}

/// Analyze source modules for compilation under a single project budget.
pub fn analyze_project(
    inputs: &[SourceModule],
    options: &AnalysisOptions,
    resolver: &mut dyn ModuleResolver,
) -> Result<ProjectAnalysis, SourceTooLarge> {
    analyze_project_with_progress(inputs, options, resolver, &mut |_| {})
}

/// Run the same pipeline while reporting completed stages and modules.
pub fn analyze_project_with_progress(
    inputs: &[SourceModule],
    options: &AnalysisOptions,
    resolver: &mut dyn ModuleResolver,
    progress: &mut dyn FnMut(crate::Progress),
) -> Result<ProjectAnalysis, SourceTooLarge> {
    let result = analyze_project_inner(
        ProjectInputs::Source(inputs.iter()),
        options,
        options.limits,
        resolver,
        progress,
    )?;
    Ok(finish_project(result))
}

/// Bind and analyze the compact graph with the same limits used to prepare it.
/// Preparation has already completed syntax parsing and HIR projection.
/// This uses `prepared.limits()` in place of `options.limits` so the budgets
/// for full projection and binding remain those selected before discovery.
pub fn analyze_prepared_project_with_progress(
    prepared: PreparedProjectSources,
    options: &AnalysisOptions,
    resolver: &mut dyn ModuleResolver,
    progress: &mut dyn FnMut(crate::Progress),
) -> Result<ProjectAnalysis, SourceTooLarge> {
    if prepared.budget_exhausted {
        return Ok(finish_project(project_budget_failure(options)));
    }
    let result = analyze_project_inner(
        ProjectInputs::Prepared(prepared.sources.into_iter()),
        options,
        prepared.limits,
        resolver,
        progress,
    )?;
    Ok(finish_project(result))
}

fn finish_project(result: ProjectReport) -> ProjectAnalysis {
    ProjectAnalysis {
        modules: if result.diagnostics.is_empty() && !result.exhausted {
            Some(result.modules)
        } else {
            None
        },
        diagnostics: result.diagnostics,
        plan: result.plan,
        exhausted: result.exhausted,
    }
}

/// Borrow each document's existing lossless parse for project queries.
/// The tree supplies both its source text and its byte count. Recovery retains
/// partial declarations without exposing them as lowering inputs.
pub fn recover_project(
    inputs: &[SourceModule<&Parse>],
    options: &AnalysisOptions,
    resolver: &mut dyn ModuleResolver,
) -> Result<ProjectReport, SourceTooLarge> {
    analyze_project_inner(
        ProjectInputs::Parsed(inputs.iter()),
        options,
        options.limits,
        resolver,
        &mut |_| {},
    )
}

enum ModuleSyntax<'a> {
    Source(&'a Arc<str>),
    Parsed(&'a Parse),
    Prepared(PreparedSyntax),
}

enum ProjectInputs<'a> {
    Source(std::slice::Iter<'a, SourceModule>),
    Parsed(std::slice::Iter<'a, SourceModule<&'a Parse>>),
    Prepared(std::vec::IntoIter<SourceModule<PreparedSyntax>>),
}

impl ProjectInputs<'_> {
    fn admitted_count(&self, limits: AnalysisLimits) -> Option<usize> {
        let (total, bytes) = match self {
            Self::Source(modules) => (
                modules.len(),
                modules
                    .clone()
                    .map(|m| m.source.len())
                    .fold(0, usize::saturating_add),
            ),
            Self::Parsed(modules) => (
                modules.len(),
                modules
                    .clone()
                    .map(|m| usize::from(m.source.green().text_len()))
                    .fold(0, usize::saturating_add),
            ),
            // Preparation already admitted the source bytes and module count
            // under these limits before building each projection.
            Self::Prepared(modules) => return Some(modules.len()),
        };
        (total <= limits.max_modules && bytes <= limits.max_total_source_bytes).then_some(total)
    }
}

impl<'a> Iterator for ProjectInputs<'a> {
    type Item = SourceModule<ModuleSyntax<'a>>;

    fn next(&mut self) -> Option<Self::Item> {
        Some(match self {
            Self::Source(inputs) => {
                let input = inputs.next()?;
                input.with_source(ModuleSyntax::Source(&input.source))
            }
            Self::Parsed(inputs) => {
                let input = inputs.next()?;
                input.with_source(ModuleSyntax::Parsed(input.source))
            }
            Self::Prepared(inputs) => {
                let input = inputs.next()?;
                SourceModule {
                    canonical_path: input.canonical_path,
                    source_path: input.source_path,
                    version: input.version,
                    source: ModuleSyntax::Prepared(input.source),
                }
            }
        })
    }
}

fn project_budget_diagnostic() -> Diagnostic {
    Diagnostic::error(
        D::BudgetExceeded,
        TextRange::empty(TextSize::from(0)),
        "project module budget exceeded",
    )
}

fn project_budget_failure(options: &AnalysisOptions) -> ProjectReport {
    ProjectReport {
        modules: Vec::new(),
        diagnostics: vec![ModuleDiagnostic {
            module: options.module.clone(),
            diagnostic: project_budget_diagnostic(),
        }],
        plan: ModulePlan::default(),
        exhausted: true,
    }
}

fn analyze_project_inner(
    inputs: ProjectInputs<'_>,
    options: &AnalysisOptions,
    limits: AnalysisLimits,
    resolver: &mut dyn ModuleResolver,
    progress: &mut dyn FnMut(crate::Progress),
) -> Result<ProjectReport, SourceTooLarge> {
    let mut diagnostics = Vec::new();
    let mut projected = BTreeMap::new();
    let mut memory = MemoryResolver::default();
    let mut aliases = BTreeMap::new();
    let mut exhausted = false;
    let recover = matches!(inputs, ProjectInputs::Parsed(_));
    let report_parse = !matches!(inputs, ProjectInputs::Prepared(_));
    let Some(total) = inputs.admitted_count(limits) else {
        return Ok(project_budget_failure(options));
    };
    let diagnostic_limit = limits.max_diagnostics.max(1);
    let mut total_nodes = 0usize;
    for (completed, input) in inputs.enumerate() {
        if report_parse {
            progress(crate::Progress {
                stage: crate::ProgressStage::Parse,
                completed,
                total,
            });
        }
        if projected.contains_key(&input.canonical_path) {
            diagnostics.push(ModuleDiagnostic {
                module: input.canonical_path,
                diagnostic: Diagnostic::error(
                    D::ModuleResolution,
                    TextRange::empty(TextSize::from(0)),
                    "duplicate canonical module path",
                ),
            });
            diagnostics.truncate(diagnostic_limit);
            continue;
        }
        let remaining = AnalysisLimits {
            max_nodes: limits.max_nodes.saturating_sub(total_nodes),
            ..limits
        };
        let at_source = |diagnostic| ModuleDiagnostic {
            module: input.canonical_path.clone(),
            diagnostic,
        };
        let projection = match input.source {
            ModuleSyntax::Prepared(PreparedSyntax::Projected(projection)) => projection,
            ModuleSyntax::Prepared(PreparedSyntax::Invalid {
                diagnostics: parse_diagnostics,
                exhausted: parse_exhausted,
            }) => {
                exhausted |= parse_exhausted;
                diagnostics.extend(parse_diagnostics.into_iter().map(at_source));
                diagnostics.truncate(diagnostic_limit);
                continue;
            }
            ModuleSyntax::Prepared(PreparedSyntax::Duplicate) => {
                unreachable!("prepared duplicate has an earlier projection")
            }
            ModuleSyntax::Source(text) => {
                let parsed = crate::parse(text)?;
                if !parsed.is_ok() {
                    exhausted |= parsed.exhausted();
                    diagnostics.extend(parsed.diagnostics().iter().cloned().map(at_source));
                    diagnostics.truncate(diagnostic_limit);
                    continue;
                }
                super::project::project_source(&parsed, text.clone(), remaining)
            }
            ModuleSyntax::Parsed(parsed) => {
                if !parsed.is_ok() {
                    exhausted |= parsed.exhausted();
                    diagnostics.extend(parsed.diagnostics().iter().cloned().map(at_source));
                    diagnostics.truncate(diagnostic_limit);
                }
                super::project::project_editor(parsed, remaining)
            }
        };
        match projection {
            Err(diagnostic) => {
                exhausted = true;
                diagnostics.push(at_source(diagnostic));
            }
            Ok(hir) => {
                total_nodes += hir.nodes.len();
                memory.insert(ModuleInterface {
                    canonical_path: input.canonical_path.clone(),
                    exports: declarations(&hir, &input.canonical_path, &input.version),
                    version: input.version,
                });
                projected.insert(input.canonical_path, (hir, input.source_path));
            }
        }
    }
    if report_parse {
        progress(crate::Progress {
            stage: crate::ProgressStage::Parse,
            completed: total,
            total,
        });
    }
    let analysis_total = projected.len();
    progress(crate::Progress {
        stage: crate::ProgressStage::Analyze,
        completed: 0,
        total: analysis_total,
    });
    diagnostics.truncate(diagnostic_limit);
    // Public reexports form monotone interface equations. Cache import paths
    // once and revisit only users of changed interfaces, including legal cycles.
    let mut requests = BTreeMap::new();
    let mut users: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (path, (hir, _)) in &projected {
        let mut module_requests = Vec::new();
        for n in hir.children(NodeId(0)) {
            let Form::Modified {
                declaration,
                public: true,
                ..
            } = hir.node(n).form
            else {
                continue;
            };
            let Form::Import { path: use_path } = hir.node(declaration).form else {
                continue;
            };
            Projection::Source.visit(hir, use_path, &[], path, &mut |request, alias| {
                let request = resolver.canonical_request(&request);
                for target in request.module_candidates() {
                    if memory.modules.contains_key(target) {
                        users
                            .entry(target.to_owned())
                            .or_default()
                            .insert(path.clone());
                    }
                }
                module_requests.push((request, alias.map(|id| hir.name(id).to_owned())));
            });
        }
        requests.insert(path.clone(), module_requests);
    }
    let mut exported_names: BTreeMap<_, BTreeSet<_>> = memory
        .modules
        .iter()
        .map(|(path, module)| {
            (
                path.clone(),
                module.exports.iter().map(|e| e.name.clone()).collect(),
            )
        })
        .collect();
    let mut queue: VecDeque<_> = projected.keys().cloned().collect();
    let mut queued: BTreeSet<_> = projected.keys().cloned().collect();
    let mut work = 0usize;
    while let Some(path) = queue.pop_front() {
        queued.remove(&path);
        let mut changed = false;
        for (request, alias) in &requests[&path] {
            work += 1;
            if work > limits.max_work {
                exhausted = true;
                break;
            }
            let result = Overlay {
                memory: &mut memory,
                fallback: resolver,
                aliases: &aliases,
            }
            .resolve_canonical(request);
            if let Ok(resolved) = result.map(ResolvedImport::retain_references) {
                let module = memory.modules.get_mut(&path).unwrap();
                for mut symbol in resolved.bindings {
                    if let Some(alias) = alias {
                        symbol.name = alias.clone();
                    }
                    if exported_names
                        .get_mut(&path)
                        .unwrap()
                        .insert(symbol.name.clone())
                    {
                        symbol.resolved_at(&module.canonical_path, &module.version, false);
                        module.exports.push(symbol);
                        changed = true;
                    }
                }
            }
        }
        if exhausted {
            break;
        }
        if changed && let Some(dependents) = users.get(&path) {
            for user in dependents {
                if queued.insert(user.clone()) {
                    queue.push_back(user.clone());
                }
            }
        }
    }
    if exhausted && diagnostics.is_empty() {
        diagnostics.push(ModuleDiagnostic {
            module: options.module.clone(),
            diagnostic: Diagnostic::error(
                D::BudgetExceeded,
                TextRange::empty(TextSize::from(0)),
                "module link budget exceeded",
            ),
        });
    }
    // Resolve annotations in the defining module, before consumers see aliases
    // or reexports. The same canonical names feed compiler and editor queries.
    let prelude_types: BTreeMap<_, _> = options
        .hosts
        .iter()
        .filter_map(|symbol| match &symbol.ty {
            TypeHint::Named(name) if symbol.type_only => {
                Some((symbol.name.as_str(), name.as_str()))
            }
            _ => None,
        })
        .collect();
    let mut type_names = BTreeMap::new();
    for (path, (hir, _)) in &projected {
        let mut names = BTreeMap::new();
        for node in hir.children(NodeId(0)) {
            let declaration = match hir.node(node).form {
                Form::Modified { declaration, .. } => declaration,
                _ => node,
            };
            if let Some(name) = match hir.node(declaration).form {
                Form::Class { name, .. } => name,
                Form::TypeAlias { name, .. } => Some(name),
                _ if hir.node(declaration).kind == H::Enum => {
                    hir.tokens(declaration).find(|token| token.name.is_some())
                }
                _ => None,
            } {
                names.insert(
                    hir.text(name.span).to_owned(),
                    format!("{path}::{}", hir.text(name.span)),
                );
            }
        }
        for node in &hir.nodes {
            let Form::Import { path: use_path } = node.form else {
                continue;
            };
            Projection::Source.visit(hir, use_path, &[], path, &mut |request, alias| {
                let request = resolver.canonical_request(&request);
                let mut overlay = Overlay {
                    memory: &mut memory,
                    fallback: resolver,
                    aliases: &aliases,
                };
                let Ok(resolved) = overlay.resolve_canonical(&request) else {
                    return;
                };
                for symbol in resolved.bindings {
                    let name = alias.map_or(symbol.name, |id| hir.name(id).to_owned());
                    if let Some(namespace) = symbol.namespace {
                        names.insert(name, namespace.module);
                    } else if matches!(symbol.ty, TypeHint::Named(_) | TypeHint::Enum { .. })
                        && let Some(reference) = symbol.reference
                        && let Some(export) = &reference.export
                    {
                        names.insert(name, format!("{}::{export}", reference.module));
                    }
                }
            });
        }
        type_names.insert(path.clone(), names);
    }
    for (path, (hir, _)) in &projected {
        let names = TypeNames {
            module: &type_names[path],
            prelude: &prelude_types,
        };
        for node in hir.children(NodeId(0)) {
            let declaration = match hir.node(node).form {
                Form::Modified { declaration, .. } => declaration,
                _ => node,
            };
            if let Form::TypeAlias { name, target } = hir.node(declaration).form {
                let mut hint = type_hint(hir, target);
                canonical_hint(&mut hint, &|name| names.canonical(name));
                aliases.insert(format!("{path}::{}", hir.text(name.span)), hint);
            }
        }
    }
    for module in memory.modules.values_mut() {
        for symbol in &mut module.exports {
            let origin = symbol
                .reference
                .as_ref()
                .map_or(module.canonical_path.as_str(), |reference| {
                    reference.module.as_str()
                });
            if let Some(names) = type_names.get(origin) {
                canonical_symbol(symbol, &|name| {
                    TypeNames {
                        module: names,
                        prelude: &prelude_types,
                    }
                    .canonical(name)
                });
            }
            if symbol.intrinsic == Some(Intrinsic::TypeAlias) {
                aliases
                    .entry(format!("{}::{}", module.canonical_path, symbol.name))
                    .or_insert_with(|| symbol.ty.clone());
            }
        }
    }
    let mut constructors = Vec::new();
    for (path, module) in &memory.modules {
        for (index, symbol) in module.exports.iter().enumerate() {
            let Some(class) = &symbol.class else {
                continue;
            };
            if class.member("init").is_some() {
                continue;
            }
            if let Some(mut signature) = memory.find_in_bases(class, None, |_, base| {
                base?.member("init")?.symbol.signature.clone()
            }) {
                signature.result = symbol.ty.clone();
                constructors.push((path.clone(), index, signature));
            }
        }
    }
    for (path, index, signature) in constructors {
        memory.modules.get_mut(&path).unwrap().exports[index].signature = Some(signature);
    }
    let mut modules = Vec::new();
    let mut dependencies = BTreeMap::new();
    if !exhausted {
        let mut symbols = 0usize;
        let mut captures = 0usize;
        let mut imports = 0usize;
        let mut local = options.clone();
        local.context = AnalysisContext::Module;
        for (completed, (path, (hir, source_path))) in projected.into_iter().enumerate() {
            local.module.clone_from(&path);
            local.source_path = source_path;
            local.version.clone_from(&memory.modules[&path].version);
            local.limits = AnalysisLimits {
                max_work: limits.max_work.saturating_sub(work),
                max_symbols: limits.max_symbols.saturating_sub(symbols),
                max_captures: limits.max_captures.saturating_sub(captures),
                max_imports: limits.max_imports.saturating_sub(imports),
                ..limits
            };
            let result = super::bind::bind_module(
                hir,
                &local,
                &mut Overlay {
                    memory: &mut memory,
                    fallback: resolver,
                    aliases: &aliases,
                },
                true,
            );
            work = work.saturating_add(result.stats.work_units);
            symbols += result.stats.symbols;
            captures += result.stats.captures;
            imports += result.stats.imports;
            exhausted |= result.exhausted;
            let valid = result.is_clean();
            diagnostics.extend(
                result
                    .diagnostics
                    .into_iter()
                    .map(|diagnostic| ModuleDiagnostic {
                        module: path.clone(),
                        diagnostic,
                    }),
            );
            diagnostics.truncate(diagnostic_limit);
            if let Some(module) = result.module.filter(|_| recover || valid) {
                let dependency_work = module
                    .facts()
                    .len()
                    .saturating_add(module.symbols().len())
                    .saturating_add(module.exports().len())
                    .saturating_add(
                        module
                            .imports()
                            .iter()
                            .map(|i| i.names.len())
                            .sum::<usize>(),
                    );
                work = work.saturating_add(dependency_work);
                if work > limits.max_work {
                    exhausted = true;
                    diagnostics.push(ModuleDiagnostic {
                        module: path,
                        diagnostic: Diagnostic::error(
                            D::BudgetExceeded,
                            module.hir().node(NodeId(0)).span,
                            "project analysis work budget exceeded",
                        ),
                    });
                    diagnostics.truncate(diagnostic_limit);
                    break;
                }
                dependencies.insert(path, initialization_dependencies(&module));
                modules.push(module);
            }
            progress(crate::Progress {
                stage: crate::ProgressStage::Analyze,
                completed: completed + 1,
                total: analysis_total,
            });
        }
    }
    if !exhausted {
        let limits = AnalysisLimits {
            max_work: limits.max_work.saturating_sub(work),
            max_diagnostics: diagnostic_limit.saturating_sub(diagnostics.len()),
            ..limits
        };
        let (effect_work, effect_exhausted) =
            super::effects::check(&mut modules, limits, &mut diagnostics);
        let admission_work = super::admission::check(&modules, limits, &mut diagnostics);
        exhausted |= effect_exhausted;
        work = work.saturating_add(effect_work).saturating_add(admission_work);
        if let Some(module) = modules.first_mut() {
            module.stats.work_units = module
                .stats
                .work_units
                .saturating_add(effect_work)
                .saturating_add(admission_work);
        }
    }
    if !exhausted && (recover || modules.iter().any(super::needs_source_types)) {
        let remaining = limits.max_work.saturating_sub(work);
        let result = super::source_types::analyze(
            &mut modules,
            &mut Overlay {
                memory: &mut memory,
                fallback: resolver,
                aliases: &aliases,
            },
            AnalysisLimits {
                max_work: limits.max_work.saturating_sub(work),
                ..limits
            },
        );
        let inferred_work = match result {
            Ok(work) | Err(work) => work,
        };
        if result.is_ok() {
            let mut overlay = Overlay {
                memory: &mut memory,
                fallback: resolver,
                aliases: &aliases,
            };
            for module in &mut modules {
                module.stats.work_units = module
                    .stats
                    .work_units
                    .saturating_add(module.source_types.work_units());
                let remaining = diagnostic_limit.saturating_sub(diagnostics.len());
                diagnostics.extend(
                    super::inferred_await_diagnostics(module, &mut overlay)
                        .take(remaining)
                        .map(|diagnostic| ModuleDiagnostic {
                            module: module.canonical_path.clone(),
                            diagnostic,
                        }),
                );
            }
        } else if let Some(module) = modules.first_mut() {
            module.stats.work_units = module.stats.work_units.saturating_add(inferred_work);
        }
        if result.is_err() && inferred_work > remaining {
            exhausted = true;
            diagnostics.push(ModuleDiagnostic {
                module: options.module.clone(),
                diagnostic: Diagnostic::error(
                    D::BudgetExceeded,
                    TextRange::empty(TextSize::from(0)),
                    "source type inference work budget exceeded",
                ),
            });
        }
    }
    let plan = plan(&dependencies);
    Ok(ProjectReport {
        modules,
        diagnostics,
        plan,
        exhausted,
    })
}

fn initialization_dependencies(module: &crate::hir::AnalyzedModule) -> BTreeSet<String> {
    const TYPE: u8 = 1;
    const VALUE: u8 = 2;
    let mut usage = vec![0u8; module.symbols().len()];
    for (node, fact) in module.hir().nodes.iter().zip(module.facts()) {
        if let Some(symbol) = fact.symbol {
            usage[symbol.0 as usize] |= if node.kind == H::NamedType {
                TYPE
            } else {
                VALUE
            };
        }
    }
    for symbol in module.exports() {
        usage[symbol.0 as usize] |= VALUE;
    }
    module
        .imports()
        .iter()
        .filter(|import| {
            let used = import
                .names
                .iter()
                .fold(0, |used, (_, symbol)| used | usage[symbol.0 as usize]);
            // Unused imports retain initialization order, including side effects.
            used != TYPE
        })
        .map(|import| import.module.clone())
        .collect()
}
pub(super) fn declarations(hir: &Hir, module: &str, version: &str) -> Vec<ExternalSymbol> {
    let mut result = Vec::new();
    let mut exported = BTreeSet::new();
    for n in hir.children(NodeId(0)) {
        if hir.node(n).kind != H::ModifiedDeclaration || !hir.tokens(n).any(|t| t.kind == K::Pub) {
            continue;
        }
        let Some(d) = hir.children(n).next() else {
            continue;
        };
        match hir.node(d).kind {
            H::TypeAlias => result.extend(super::type_aliases::descriptor(hir, d, module, version)),
            H::Enum => {
                result.extend(super::enumerations::descriptor(hir, d, module, version));
            }
            H::Function => {
                if let Form::Function {
                    name: Some(name), ..
                } = hir.node(d).form
                    && let Some(name) = name.name
                    && let Some(signature) = super::types::signature_hint(hir, d)
                {
                    result.push(ExternalSymbol::function(hir.name(name), signature));
                }
            }
            H::Class => {
                if let Some(name) = hir
                    .tokens(d)
                    .find(|t| t.kind == K::Ident)
                    .and_then(|t| t.name)
                {
                    let name = hir.name(name);
                    let canonical = format!("{module}::{name}");
                    let mut class = ExternalClass {
                        bases: Vec::new(),
                        members: Vec::new(),
                        static_members: Vec::new(),
                    };
                    if let Form::Class {
                        base: Some(base), ..
                    } = hir.node(d).form
                    {
                        class
                            .bases
                            .push(hir.text(hir.node(base).span).replace('.', "::"));
                    }
                    let mut constructor = None;
                    for item in hir.children(d) {
                        let (member, is_static) = match hir.node(item).form {
                            Form::Modified {
                                declaration,
                                static_member,
                                ..
                            } => (declaration, static_member),
                            _ => (item, false),
                        };
                        let mut symbol = match hir.node(member).form {
                            Form::Function {
                                name: Some(member_name),
                                ..
                            } => {
                                let Some(mut signature) = super::types::signature_hint(hir, member)
                                else {
                                    continue;
                                };
                                if !is_static && !signature.parameters.is_empty() {
                                    signature.parameters.remove(0);
                                }
                                if hir.text(member_name.span) == "init" && !is_static {
                                    constructor = Some(signature.clone());
                                }
                                ExternalSymbol::function(hir.text(member_name.span), signature)
                            }
                            Form::Binding {
                                pattern,
                                annotation,
                                initializer,
                                mutable,
                                ..
                            } => {
                                let Some(member_name) =
                                    hir.tokens(pattern).find(|token| token.name.is_some())
                                else {
                                    continue;
                                };
                                let ty = annotation
                                    .map(|node| type_hint(hir, node))
                                    .unwrap_or_else(|| {
                                        if mutable {
                                            TypeHint::Any
                                        } else {
                                            initializer.map_or(TypeHint::Any, |node| {
                                                initializer_hint(hir, node)
                                            })
                                        }
                                    });
                                ExternalSymbol::value(hir.text(member_name.span), ty)
                            }
                            _ => continue,
                        };
                        symbol.reference = Some(Arc::new(SymbolReference {
                            module: module.into(),
                            version: version.into(),
                            export: Some(format!(
                                "{name}::{}::{}",
                                if is_static { "static" } else { "instance" },
                                symbol.name
                            )),
                        }));
                        let writable = match hir.node(member).form {
                            Form::Binding { mutable, .. } => mutable,
                            _ => false,
                        };
                        let member = ExternalMember {
                            write_type: writable.then(|| symbol.ty.clone()),
                            symbol,
                        };
                        if is_static {
                            class.static_members.push(member);
                        } else {
                            class.members.push(member);
                        }
                    }
                    let mut signature = constructor.unwrap_or(ExternalSignature {
                        result_parameter: None,
                        parameters: Vec::new(),
                        result: TypeHint::Any,
                        result_cases: Vec::new(),
                        effect: CallEffect::Unknown,
                        init_safe: None,
                        derived_safe: None,
                    });
                    signature.result = TypeHint::Named(canonical.clone());
                    let mut symbol = ExternalSymbol::value(name, TypeHint::Named(canonical));
                    symbol.signature = Some(signature);
                    symbol.class = Some(Arc::new(class));
                    result.push(symbol);
                }
            }
            H::Let => {
                if let Form::Binding {
                    pattern,
                    annotation,
                    ..
                } = hir.node(d).form
                {
                    let annotation = annotation.map(|node| type_hint(hir, node));
                    let mut context = ExportPatternTypes(hir);
                    let mut projected = super::patterns::Projections::new();
                    super::patterns::project(
                        &mut context,
                        pattern,
                        annotation.unwrap_or(TypeHint::Any),
                        &mut projected,
                    );
                    let mut bindings = BTreeMap::new();
                    for (node, ty) in projected {
                        let name = match hir.node(node).form {
                            Form::Name { name } => name.name,
                            Form::PatternField { key, .. } => key.name,
                            _ => None,
                        };
                        if let Some(name) = name {
                            bindings
                                .entry(name)
                                .and_modify(|old: &mut TypeHint| {
                                    if *old == TypeHint::Any || ty == TypeHint::Any {
                                        *old = TypeHint::Any;
                                    } else if *old != ty {
                                        *old = TypeHint::Union(vec![old.clone(), ty.clone()]);
                                    }
                                })
                                .or_insert(ty);
                        }
                    }
                    for (name, ty) in bindings {
                        if exported.insert(name) {
                            result.push(ExternalSymbol::value(hir.name(name), ty));
                        }
                    }
                }
            }
            _ => (),
        }
    }
    result
}
struct TypeNames<'a> {
    module: &'a BTreeMap<String, String>,
    prelude: &'a BTreeMap<&'a str, &'a str>,
}

impl TypeNames<'_> {
    fn canonical(&self, name: &str) -> String {
        let (head, suffix) = name
            .split_once("::")
            .map_or((name, None), |(head, suffix)| (head, Some(suffix)));
        let canonical = self
            .module
            .get(head)
            .map(String::as_str)
            .or_else(|| self.prelude.get(head).copied());
        match (canonical, suffix) {
            (Some(canonical), Some(suffix)) => format!("{canonical}::{suffix}"),
            (Some(canonical), None) => canonical.into(),
            (None, _) => name.into(),
        }
    }
}

fn canonical_hint(hint: &mut TypeHint, names: &impl Fn(&str) -> String) {
    match hint {
        TypeHint::Named(name) => *name = names(name),
        TypeHint::TypedArray(item) | TypeHint::OptionalField(item) => canonical_hint(item, names),
        TypeHint::Enum { cases, .. } => {
            for hint in Arc::make_mut(cases) {
                canonical_hint(hint, names);
            }
        }
        TypeHint::Tuple(types) | TypeHint::Union(types) => {
            for hint in types {
                canonical_hint(hint, names);
            }
        }
        TypeHint::Record(fields) => {
            for (_, ty) in fields {
                canonical_hint(ty, names);
            }
        }
        TypeHint::Callable(parameters, result) => {
            for hint in parameters {
                canonical_hint(hint, names);
            }
            canonical_hint(result, names);
        }
        _ => {}
    }
}
pub(super) fn canonical_symbol(symbol: &mut ExternalSymbol, names: &impl Fn(&str) -> String) {
    canonical_hint(&mut symbol.ty, names);
    if let Some(signature) = &mut symbol.signature {
        canonical_hint(&mut signature.result, names);
        for parameter in &mut signature.parameters {
            canonical_hint(&mut parameter.ty, names);
        }
        for case in &mut signature.result_cases {
            canonical_hint(&mut case.result, names);
        }
    }
    if let Some(class) = &mut symbol.class {
        let class = Arc::make_mut(class);
        for base in &mut class.bases {
            *base = names(base);
        }
        for member in class.members.iter_mut().chain(&mut class.static_members) {
            canonical_symbol(&mut member.symbol, names);
            if let Some(write) = &mut member.write_type {
                canonical_hint(write, names);
            }
        }
    }
}
fn initializer_hint(hir: &Hir, node: NodeId) -> TypeHint {
    match hir.node(node).form {
        Form::Single { child } => initializer_hint(hir, child),
        Form::Literal { token } => match token.kind {
            K::Null => TypeHint::Null,
            K::True | K::False => TypeHint::Bool,
            K::Number => {
                let text = hir.text(token.span).to_ascii_lowercase();
                if !text.starts_with("0x")
                    && !text.starts_with("0o")
                    && !text.starts_with("0b")
                    && text.contains(['.', 'e'])
                {
                    TypeHint::Float
                } else {
                    TypeHint::Int
                }
            }
            _ => TypeHint::Any,
        },
        _ => match hir.node(node).kind {
            H::String => TypeHint::String,
            H::Array => TypeHint::Array,
            H::Object => TypeHint::Dict,
            _ => TypeHint::Any,
        },
    }
}
struct ExportPatternTypes<'a>(&'a Hir);
impl super::patterns::PatternTypes for ExportPatternTypes<'_> {
    type Ty = TypeHint;
    fn hir(&self) -> &Hir {
        self.0
    }
    fn unknown(&self) -> TypeHint {
        TypeHint::Any
    }
    fn shape(&self, ty: &TypeHint) -> super::patterns::Shape<TypeHint> {
        use super::patterns::Shape;
        match ty {
            TypeHint::Any | TypeHint::Named(_) | TypeHint::Union(_) => Shape::Unknown,
            TypeHint::Tuple(elements) => Shape::Tuple(elements.clone()),
            TypeHint::Array | TypeHint::TypedArray(_) => Shape::Array,
            TypeHint::Dict | TypeHint::Record(_) => Shape::Dict,
            _ => Shape::Other,
        }
    }
    fn tuple(&mut self, elements: Vec<TypeHint>) -> TypeHint {
        TypeHint::Tuple(elements)
    }
    fn array(&self) -> TypeHint {
        TypeHint::Array
    }
    fn dict(&self) -> TypeHint {
        TypeHint::Dict
    }
    fn field(&self, ty: &TypeHint, name: NameId) -> TypeHint {
        if let TypeHint::Record(fields) = ty {
            let name = self.0.name(name);
            if let Some((_, field)) = fields.iter().find(|(key, _)| key == name) {
                return match field {
                    TypeHint::OptionalField(ty) => (**ty).clone(),
                    ty => ty.clone(),
                };
            }
        }
        TypeHint::Any
    }
    fn annotation(&mut self, node: NodeId) -> TypeHint {
        type_hint(self.0, node)
    }
    fn compatible(&self, actual: &TypeHint, expected: &TypeHint) -> bool {
        matches!(self.shape(actual), super::patterns::Shape::Unknown)
            || matches!(self.shape(expected), super::patterns::Shape::Unknown)
            || actual == expected
    }
    fn charge(&mut self, _: NodeId) -> bool {
        true
    }
}
fn plan(graph: &BTreeMap<String, BTreeSet<String>>) -> ModulePlan {
    // Iterative Kosaraju, then stable Kahn order of the SCC condensation graph.
    let mut visited = BTreeSet::new();
    let mut order = Vec::new();
    for start in graph.keys() {
        let mut stack = vec![(start.clone(), false)];
        while let Some((node, exit)) = stack.pop() {
            if exit {
                order.push(node);
                continue;
            }
            if !visited.insert(node.clone()) {
                continue;
            }
            stack.push((node.clone(), true));
            if let Some(deps) = graph.get(&node) {
                for dep in deps.iter().rev() {
                    if graph.contains_key(dep) && !visited.contains(dep) {
                        stack.push((dep.clone(), false));
                    }
                }
            }
        }
    }
    let mut reverse: BTreeMap<String, BTreeSet<String>> =
        graph.keys().map(|k| (k.clone(), BTreeSet::new())).collect();
    for (node, deps) in graph {
        for dep in deps {
            if let Some(users) = reverse.get_mut(dep) {
                users.insert(node.clone());
            }
        }
    }
    visited.clear();
    let mut components = Vec::new();
    let mut membership = BTreeMap::new();
    for start in order.into_iter().rev() {
        if visited.contains(&start) {
            continue;
        }
        let mut stack = vec![start];
        let mut component = Vec::new();
        while let Some(node) = stack.pop() {
            if !visited.insert(node.clone()) {
                continue;
            }
            membership.insert(node.clone(), components.len());
            component.push(node.clone());
            stack.extend(reverse[&node].iter().cloned());
        }
        component.sort();
        components.push(component);
    }
    let mut deps = vec![BTreeSet::new(); components.len()];
    let mut users = vec![BTreeSet::new(); components.len()];
    for (node, edges) in graph {
        let a = membership[node];
        for edge in edges {
            if let Some(&b) = membership.get(edge)
                && a != b
            {
                deps[a].insert(b);
                users[b].insert(a);
            }
        }
    }
    let mut ready = BTreeSet::new();
    for (i, d) in deps.iter().enumerate() {
        if d.is_empty() {
            ready.insert((components[i][0].clone(), i));
        }
    }
    let mut ordered = Vec::new();
    while let Some((_, i)) = ready.pop_first() {
        ordered.push(components[i].clone());
        for &user in &users[i] {
            deps[user].remove(&i);
            if deps[user].is_empty() {
                ready.insert((components[user][0].clone(), user));
            }
        }
    }
    ModulePlan {
        initialization_order: ordered.iter().flatten().cloned().collect(),
        components: ordered,
    }
}
