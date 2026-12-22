//! Source-only analysis and lowering against the shared Reel schema.
use super::{
    BUILD_MODULE, CatalogProducts, CompiledEffect, CompiledStory, EffectProducts,
    HOST_BUILD_TARGET, SourceError, TARGET_EXPORT, api, audio, contracts, effects, translations,
    types,
};
use crate::aside::registry;
use aside_compiler::{
    AnalysisOptions, analyze_module,
    editor::EditorModule,
    hir::AnalyzedModule,
    lowering::{self, BranchSelection},
    semantic::{
        ExternalSymbol, MemoryResolver, ModuleDiagnostic, PreparedProjectSources, ProjectAnalysis,
    },
};
use std::{collections::BTreeMap, sync::Arc};

/// One source analysis and its B01 lowering, shared with author tools.
pub struct SourceCompilation {
    pub module: AnalyzedModule,
    pub compilation: lowering::Compilation,
    pub catalogs: Arc<CatalogProducts>,
    pub effects: Arc<EffectProducts>,
}

/// Verified project products without retained source-analysis arenas.
pub struct ProjectSourceCompilation {
    pub compilation: lowering::ProjectCompilation,
    pub catalogs: Arc<CatalogProducts>,
    pub effects: Arc<EffectProducts>,
}

struct SourceProducts {
    catalogs: CatalogProducts,
    expansions: Vec<Vec<lowering::CallExpansion>>,
    effects: Vec<CompiledEffect>,
}

fn collect_source_products(
    modules: &[AnalyzedModule],
    check: &mut dyn FnMut(EditorModule<'_>, &BranchSelection),
) -> Result<SourceProducts, SourceError> {
    let selected = translations::select_branches(modules).map_err(SourceError::Translation)?;
    for (module, selected) in modules.iter().zip(&selected) {
        if let Some(diagnostic) = audio::check_selected(module.into(), Some(selected)).next() {
            return Err(SourceError::NativeArgument(ModuleDiagnostic {
                module: module.source_path().into(),
                diagnostic,
            }));
        }
        check(module.into(), selected);
    }
    let (catalogs, expansions) =
        translations::extract_selected(modules, &selected).map_err(SourceError::Translation)?;
    let effects = effects::collect_registered(modules, &selected).map_err(SourceError::Effect)?;
    Ok(SourceProducts {
        catalogs,
        expansions,
        effects,
    })
}

pub(super) struct SourceEnvironment(MemoryResolver);
impl aside_compiler::semantic::ModuleResolver for SourceEnvironment {
    fn has_closed_members(&self, ty: &str) -> bool {
        api().types.iter().any(|named| named.name == ty)
    }
    fn resolve_type_call(&mut self, ty: &str) -> Option<ExternalSymbol> {
        api()
            .types
            .iter()
            .find(|named| named.name == ty)?
            .call
            .as_ref()
            .map(|declaration| declaration.symbol.clone())
    }
    fn resolve_type_await(&mut self, ty: &str) -> Option<aside_compiler::semantic::TypeHint> {
        api()
            .types
            .iter()
            .find(|named| named.name == ty)?
            .await_result
            .clone()
    }
    fn resolve_type_member(
        &mut self,
        ty: &str,
        member: &str,
    ) -> Option<aside_compiler::semantic::ExternalMember> {
        api().member(ty, member)
    }
    fn is_named_subtype(&self, actual: &str, expected: &str) -> Option<bool> {
        api().is_subtype(actual, expected)
    }
    fn canonical_request<'a>(
        &self,
        request: &'a aside_compiler::semantic::ImportRequest,
    ) -> std::borrow::Cow<'a, aside_compiler::semantic::ImportRequest> {
        aside_compiler::semantic::ModuleResolver::canonical_request(&self.0, request)
    }
    fn resolve(
        &mut self,
        request: &aside_compiler::semantic::ImportRequest,
    ) -> Result<aside_compiler::semantic::ResolvedImport, aside_compiler::semantic::ResolveError>
    {
        aside_compiler::semantic::ModuleResolver::resolve(&mut self.0, request)
    }
}
pub(super) fn environment(target: &str) -> (SourceEnvironment, Vec<ExternalSymbol>) {
    let mut resolver = MemoryResolver::default();
    for module in &api().modules {
        resolver.insert(module.clone());
    }
    if target != HOST_BUILD_TARGET {
        let export = resolver
            .modules
            .get_mut(BUILD_MODULE)
            .expect("registered build module")
            .exports
            .iter_mut()
            .find(|export| export.name == TARGET_EXPORT)
            .expect("registered build target");
        export.constant = Some(Arc::new(aside_compiler::semantic::CompileConstant::Utf8(
            target.into(),
        )));
    }
    (SourceEnvironment(resolver), api().globals.clone())
}

pub fn compile_module(
    source: &str,
    module_path: &str,
    source_path: &str,
    content_version: u64,
) -> Result<SourceCompilation, SourceError> {
    compile_module_for_target(
        source,
        module_path,
        source_path,
        content_version,
        HOST_BUILD_TARGET,
    )
}

fn compile_module_for_target(
    source: &str,
    module_path: &str,
    source_path: &str,
    content_version: u64,
    target: &str,
) -> Result<SourceCompilation, SourceError> {
    let (mut resolver, prelude) = environment(target);
    let options = AnalysisOptions {
        module: module_path.into(),
        source_path: Some(source_path.into()),
        version: content_version.to_string(),
        hosts: prelude,
        ..Default::default()
    };
    let module = analyze_module(source, &options, &mut resolver)
        .map_err(SourceError::Source)?
        .into_module()
        .map_err(SourceError::Analysis)?;
    let SourceProducts {
        catalogs,
        expansions,
        effects,
    } = collect_source_products(std::slice::from_ref(&module), &mut |_, _| {})?;
    let compiled = aside_host::lower(
        &module,
        contracts(),
        &api().functions,
        types(),
        &registry::capabilities(),
        aside_host::CompileOptions {
            lowering: lowering::Options {
                content_version,
                ..Default::default()
            },
            expansions: &expansions,
        },
    )
    .map_err(|error| match error {
        aside_host::BuildError::Format(error) => SourceError::Format(error),
        aside_host::BuildError::Lowering(error) => SourceError::Lowering(error),
    })?;
    let effects = effects::bind_single(effects, &compiled).map_err(SourceError::EffectProduct)?;
    Ok(SourceCompilation {
        module,
        compilation: compiled,
        catalogs: Arc::new(catalogs),
        effects: Arc::new(effects),
    })
}

pub fn compile_story(
    source: &str,
    module_path: &str,
    content_version: u64,
    entry_name: &str,
) -> Result<CompiledStory, SourceError> {
    compile_story_for_target(
        source,
        module_path,
        module_path,
        content_version,
        entry_name,
        HOST_BUILD_TARGET,
    )
}

/// Compile a single-source story with the selected `build.target` and diagnostic path.
pub fn compile_story_for_target(
    source: &str,
    module_path: &str,
    source_path: &str,
    content_version: u64,
    entry_name: &str,
    target: &str,
) -> Result<CompiledStory, SourceError> {
    let SourceCompilation {
        module,
        compilation: compiled,
        catalogs,
        effects,
    } = compile_module_for_target(source, module_path, source_path, content_version, target)?;
    // The compiler initializes module function globals at runtime; their
    // GlobalDef.linked_function is intentionally None. Select the real HIR
    // declaration/output mapping, not that optional prelinked-closure field.
    let root_scope = module.facts()[0].scope.ok_or(SourceError::Entry)?;
    let declared = module
        .symbols()
        .iter()
        .position(|symbol| {
            symbol.scope == root_scope
                && module.hir().name(symbol.name) == entry_name
                && symbol.kind == aside_compiler::hir::SymbolKind::Function
        })
        .map(|index| aside_compiler::hir::SymbolId(index as u32))
        .ok_or(SourceError::Entry)?;
    let function_index = module
        .functions()
        .iter()
        .position(|function| module.facts()[function.node.0 as usize].symbol == Some(declared))
        .ok_or(SourceError::Entry)?;
    let entry = compiled.metadata.functions[function_index]
        .output
        .ok_or(SourceError::Entry)?;
    let story = CompiledStory {
        program: compiled.program,
        resume: compiled.resume,
        initializer: compiled.entry,
        entry,
        catalogs,
        effects,
        visual_plan: None,
    };
    story.validate()?;
    Ok(story)
}

pub fn compile_project(
    inputs: &[aside_compiler::semantic::SourceModule],
    aliases: &BTreeMap<String, String>,
    content_version: u64,
) -> Result<ProjectSourceCompilation, SourceError> {
    compile_project_with_progress(
        inputs,
        aliases,
        content_version,
        HOST_BUILD_TARGET,
        &mut |_| {},
    )
}

/// Run the same pipeline while reporting completed stages and modules.
pub fn compile_project_with_progress(
    inputs: &[aside_compiler::semantic::SourceModule],
    aliases: &BTreeMap<String, String>,
    content_version: u64,
    target: &str,
    progress: &mut dyn FnMut(aside_compiler::Progress),
) -> Result<ProjectSourceCompilation, SourceError> {
    compile_project_with_module_check(
        inputs,
        aliases,
        content_version,
        target,
        progress,
        &mut |_, _| {},
    )
}

/// With the normal compiler pipeline, inspect each analyzed module and its
/// target-selected branches before bytecode lowering consumes the source arenas.
pub fn compile_project_with_module_check(
    inputs: &[aside_compiler::semantic::SourceModule],
    aliases: &BTreeMap<String, String>,
    content_version: u64,
    target: &str,
    progress: &mut dyn FnMut(aside_compiler::Progress),
    check: &mut dyn FnMut(EditorModule<'_>, &BranchSelection),
) -> Result<ProjectSourceCompilation, SourceError> {
    let (mut resolver, options) = project_environment(aliases, content_version, target);
    let analysis = aside_compiler::semantic::analyze_project_with_progress(
        inputs,
        &options,
        &mut resolver,
        progress,
    )
    .map_err(SourceError::Source)?;
    compile_analyzed_project(analysis, content_version, progress, check)
}

/// Compile a project whose sources were already prepared during import discovery.
/// The selected-branch checks, source products and lowering are shared with the
/// ordinary source entry point.
pub fn compile_prepared_project_with_module_check(
    prepared: PreparedProjectSources,
    aliases: &BTreeMap<String, String>,
    content_version: u64,
    target: &str,
    progress: &mut dyn FnMut(aside_compiler::Progress),
    check: &mut dyn FnMut(EditorModule<'_>, &BranchSelection),
) -> Result<ProjectSourceCompilation, SourceError> {
    let (mut resolver, options) = project_environment(aliases, content_version, target);
    let analysis = aside_compiler::semantic::analyze_prepared_project_with_progress(
        prepared,
        &options,
        &mut resolver,
        progress,
    )
    .map_err(SourceError::Source)?;
    compile_analyzed_project(analysis, content_version, progress, check)
}

fn project_environment(
    aliases: &BTreeMap<String, String>,
    content_version: u64,
    target: &str,
) -> (SourceEnvironment, AnalysisOptions) {
    let (mut resolver, prelude) = environment(target);
    resolver.0.aliases = aliases.clone();
    let options = AnalysisOptions {
        version: content_version.to_string(),
        hosts: prelude,
        ..Default::default()
    };
    (resolver, options)
}

fn compile_analyzed_project(
    mut analysis: ProjectAnalysis,
    content_version: u64,
    progress: &mut dyn FnMut(aside_compiler::Progress),
    check: &mut dyn FnMut(EditorModule<'_>, &BranchSelection),
) -> Result<ProjectSourceCompilation, SourceError> {
    if !analysis.is_ok() {
        return Err(SourceError::ProjectAnalysis(analysis));
    }
    let plan = std::mem::take(&mut analysis.plan);
    let modules = analysis
        .into_modules()
        .map_err(SourceError::ProjectAnalysis)?;

    let SourceProducts {
        catalogs,
        expansions,
        effects,
    } = collect_source_products(&modules, check)?;
    let module_paths = modules
        .iter()
        .map(|module| module.canonical_path().to_owned())
        .collect::<Vec<_>>();

    let compilation = aside_host::lower_project_with_progress(
        modules,
        &plan,
        contracts(),
        &api().functions,
        types(),
        &registry::capabilities(),
        aside_host::CompileOptions {
            lowering: lowering::Options {
                content_version,
                ..Default::default()
            },
            expansions: &expansions,
        },
        progress,
    )
    .map_err(SourceError::ProjectLowering)?;

    let effects = effects::bind_project(effects, &module_paths, &compilation)
        .map_err(SourceError::EffectProduct)?;
    Ok(ProjectSourceCompilation {
        compilation,
        catalogs: Arc::new(catalogs),
        effects: Arc::new(effects),
    })
}
