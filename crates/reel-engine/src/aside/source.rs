//! Source compilation and editor metadata share ABI v1 descriptions with runtime admission.
use super::{AdapterError, registry};
use aside_compiler::semantic::{ExternalSymbol, MemoryResolver, ModuleInterface};
use aside_host::source::{Api, Declaration};
use aside_vm::bytecode as bc;
pub use bc::FunctionId as StoryFunction;
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

#[cfg(not(target_os = "vita"))]
mod audio;
#[cfg(not(target_os = "vita"))]
mod compile;
mod effect_products;
#[cfg(not(target_os = "vita"))]
mod effects;
#[cfg(not(target_os = "vita"))]
mod resources;
#[cfg(not(target_os = "vita"))]
mod translations;

/// Offer literal spellings from native parsers while keeping dynamic strings valid.
pub fn literal_argument_choices(module: &str, export: &str, parameter: &str) -> Vec<&'static str> {
    use super::stage::{flow, popup, property_values, scroll};
    match (module, export, parameter) {
        ("reel", constructor, "blend" | "writing_mode" | "stretch" | "text_align" | "text_fit")
            if registry::is_node_constructor(&format!("reel::{constructor}")) =>
        {
            match (constructor, parameter) {
                (_, "blend") => property_values::BLEND_CHOICES.to_vec(),
                (_, "stretch") => property_values::STRETCH_CHOICES.to_vec(),
                (_, "text_align") => property_values::TEXT_ALIGN_CHOICES.to_vec(),
                (_, "text_fit") => property_values::TEXT_FIT_CHOICES.to_vec(),
                ("text_input" | "text_area", _) => {
                    property_values::WRITING_MODE_CHOICES[..1].to_vec()
                }
                _ => property_values::WRITING_MODE_CHOICES.to_vec(),
            }
        }
        ("reel", "popup" | "tooltip", "placement") => popup::PLACEMENT_CHOICES.to_vec(),
        ("reel", "row" | "column", "justify") => flow::JUSTIFY_CHOICES.to_vec(),
        ("reel", "image" | "video", "repeat") => property_values::REPEAT_CHOICES.to_vec(),
        ("reel", "scroll", "axis") => scroll::AXIS_CHOICES.to_vec(),
        ("reel", "tween" | "motion" | "keyframes", "easing")
        | ("reel::stage", "transition", "easing") => super::activity::easing::CHOICES.to_vec(),
        ("reel::audio", "play", "group") => super::media::GROUP_CHOICES.to_vec(),
        ("reel::audio", "group_volume", "group") => [super::media::MASTER_GROUP]
            .into_iter()
            .chain(super::media::GROUP_CHOICES.iter().copied())
            .collect(),
        ("reel", "image" | "video", "fit") => property_values::FIT_CHOICES
            .into_iter()
            .map(|(name, _)| name)
            .collect(),
        ("reel", "image" | "video", "sampling") => property_values::SAMPLING_CHOICES
            .into_iter()
            .map(|(name, _)| name)
            .collect(),
        ("reel", "scroll", "overscroll") => scroll::OVERSCROLL_CHOICES
            .into_iter()
            .map(|(name, _)| name)
            .collect(),
        _ => Vec::new(),
    }
}

#[cfg(not(target_os = "vita"))]
pub use audio::audio_diagnostics;
#[cfg(all(test, not(target_os = "vita")))]
use compile::environment;
#[cfg(not(target_os = "vita"))]
pub use compile::{
    ProjectSourceCompilation, SourceCompilation, compile_module,
    compile_prepared_project_with_module_check, compile_project, compile_project_with_module_check,
    compile_project_with_progress, compile_story, compile_story_for_target,
};
pub use effect_products::{
    EffectDefinition, EffectDefinitionId, EffectLoadLimits, EffectLocation, EffectOrigin,
    EffectProductError, EffectProducts, decode_definition, encode_definition, encode_mask_template,
};
#[cfg(not(target_os = "vita"))]
pub use effects::{
    CompiledEffect, EffectCompileLimits, EffectDiagnostic, EffectFunction, EffectSource,
    collect_effects, compile_effect, resolve_effect_function,
};
#[cfg(not(target_os = "vita"))]
pub use resources::{ResourceLiteral, resource_literals};
#[cfg(not(target_os = "vita"))]
pub use translations::{
    TranslationAnalysis, TranslationDiagnostic, TranslationHole, TranslationSite,
    TranslationVariant, analyze_translations, extract_translations,
};

/// Locale catalog text emitted by the same analyzed source compilation. These
/// are build products; release packaging stores each locale as a seekable asset.
#[derive(Default, Debug)]
pub struct CatalogProducts {
    pub catalogs: BTreeMap<String, String>,
    pub messages: Vec<TranslationMessage>,
}

/// Generated lookup identity with the author's original diagnostic location.
#[derive(Debug)]
pub struct TranslationMessage {
    pub key: String,
    pub source: String,
    pub module: String,
    pub span: aside_compiler::TextRange,
}

static SOURCE_API: OnceLock<Api> = OnceLock::new();
const HOST_BUILD_TARGET: &str = if cfg!(all(target_arch = "wasm32", target_os = "unknown")) {
    "web"
} else {
    std::env::consts::OS
};

/// Trusted native ABI declarations, shared by compilation and VM admission.
pub fn contracts() -> &'static [aside_host::NativeContract] {
    static CONTRACTS: OnceLock<Vec<aside_host::NativeContract>> = OnceLock::new();
    CONTRACTS.get_or_init(registry::contracts)
}

/// Precise source types and English declarations shared by compilation and editors.
/// The immutable registry is constructed once for the process.
pub fn api() -> &'static Api {
    SOURCE_API.get_or_init(build_api)
}

/// Trusted nominal registrations derived from the same source type declarations.
/// ASB-only playback retains the registration projection and releases the
/// temporary source schema. Compilation and editors reuse their existing cache.
pub fn types() -> &'static [bc::HostTypeSupport] {
    static TYPES: OnceLock<Vec<bc::HostTypeSupport>> = OnceLock::new();
    TYPES.get_or_init(|| match SOURCE_API.get() {
        Some(api) => api.registrations(),
        None => build_api().registrations(),
    })
}

/// Heap-local credentials are shared by the session's real host constructors.
pub(super) struct HostTypes(std::collections::BTreeMap<&'static str, aside_vm::HostTypeId>);
impl HostTypes {
    pub(super) fn new(heap: &aside_vm::Heap) -> Result<Self, aside_vm::HeapError> {
        Ok(Self(
            types()
                .iter()
                .map(|ty| Ok((ty.name.as_str(), heap.host_type(&ty.name)?)))
                .collect::<Result<_, aside_vm::HeapError>>()?,
        ))
    }
    pub(super) fn mark(
        &self,
        heap: &mut aside_vm::Heap,
        value: aside_vm::Value,
        name: &str,
    ) -> Result<(), aside_vm::HeapError> {
        heap.set_host_type(value, self.0[name])
    }
}

/// Read the current registered signatures and English source documentation.
/// Editor clients use the resolved canonical symbol to select a hover entry.
pub fn documentation() -> Vec<aside_host::NativeDocumentation> {
    let declared = aside_std::documentation()
        .into_iter()
        .chain(
            super::stage::bindings()
                .into_iter()
                .map(aside_host::NativeBinding::into_documentation),
        )
        .collect::<Vec<_>>();
    let mut signatures = declared
        .iter()
        .map(|entry| (entry.contract.symbol.clone(), entry.signature.clone()))
        .collect::<std::collections::BTreeMap<_, _>>();
    let mut markdown: std::collections::BTreeMap<_, _> = declared
        .into_iter()
        .map(|entry| (entry.contract.symbol, entry.markdown))
        .collect();
    markdown.insert("reel::when".into(), super::conditions::DOCUMENTATION);
    contracts()
        .iter()
        .filter(|contract| {
            !matches!(
                contract.symbol.as_str(),
                "reel::when::evaluate"
                    | "reel::page_stack::produce"
                    | "reel::page_stack::commit_selection"
                    | "reel::tab_bar::observe_label"
                    | super::stage::text_input::filter::SYMBOL
            )
        })
        .cloned()
        .map(|contract| {
            let documentation = markdown
                .remove(&contract.symbol)
                .filter(|text| !text.is_empty())
                .or_else(|| super::narrative::documentation(&contract.symbol))
                .or_else(|| super::activity::documentation(&contract.symbol))
                .or_else(|| super::dispatch::documentation(&contract.symbol))
                .or_else(|| super::scopes::documentation(&contract.symbol))
                .or_else(|| super::checkpoint::documentation(&contract.symbol))
                .or_else(|| super::results::documentation(&contract.symbol))
                .or_else(|| super::observable::documentation(&contract.symbol))
                .or_else(|| super::lists::documentation(&contract.symbol))
                .or_else(|| super::pages::documentation(&contract.symbol))
                .or_else(|| super::views::documentation(&contract.symbol))
                .or_else(|| super::layered_image::documentation(&contract.symbol))
                .or_else(|| super::localization::documentation(&contract.symbol))
                .or_else(|| super::rich_text::documentation(&contract.symbol))
                .or_else(|| super::particles::documentation(&contract.symbol))
                .or_else(|| super::stage::documentation(&contract.symbol))
                .or_else(|| super::stage::scrollbar::documentation(&contract.symbol))
                .or_else(|| super::stage::scroll::documentation(&contract.symbol))
                .or_else(|| super::stage::text_input::documentation(&contract.symbol))
                .or_else(|| super::stage::configure::documentation(&contract.symbol))
                .or_else(|| super::game::documentation(&contract.symbol))
                .or_else(|| super::transitions::documentation(&contract.symbol))
                .or_else(|| super::results::geometry::documentation(&contract.symbol))
                .or_else(|| super::masks::documentation(&contract.symbol))
                .or_else(|| super::effects::documentation(&contract.symbol))
                .or_else(|| super::gradients::documentation(&contract.symbol))
                .or_else(|| super::stage::interaction_appearance::documentation(&contract.symbol))
                .or_else(|| super::stage::image_skin::documentation(&contract.symbol))
                .or_else(|| super::media::documentation(&contract.symbol))
                .or_else(|| super::data::documentation(&contract.symbol))
                .or_else(|| super::saves::documentation(&contract.symbol))
                .or_else(|| super::window::documentation(&contract.symbol))
                .or_else(|| super::input_hints::documentation(&contract.symbol))
                .or_else(|| super::capture::documentation(&contract.symbol))
                .or_else(|| super::assets::documentation(&contract.symbol))
                .or_else(|| super::stage::input::documentation(&contract.symbol))
                .unwrap_or("");
            aside_host::NativeDocumentation {
                signature: signatures
                    .remove(&contract.symbol)
                    .unwrap_or_else(|| contract.external().signature.unwrap()),
                contract,
                markdown: documentation,
            }
        })
        .collect()
}

/// Query common node properties without constructing a node or a VM session.
pub fn node_property_documentation()
-> impl ExactSizeIterator<Item = aside_host::PropertyDocumentation> {
    use aside_host::PropertySchema;
    super::stage::NodeProperty::PROPERTIES
        .iter()
        .enumerate()
        .map(|(index, property)| aside_host::PropertyDocumentation {
            property,
            markdown: super::stage::NodeProperty::documentation(index),
        })
}

pub struct CompiledStory {
    pub program: bc::VerifiedProgram,
    /// Stable continuation metadata verified against this compilation.
    pub resume: aside_vm::resume::VerifiedResumeTable,
    /// Run the real emitted module initializer before the selected story entry.
    pub initializer: bc::FunctionId,
    pub entry: bc::FunctionId,
    /// Source compilation products, consumed by `SessionVm::load_story`.
    /// Bytecode assets use an empty product and their indexed asset loader.
    pub catalogs: Arc<CatalogProducts>,
    /// Validated effect definitions indexed by final linked FunctionId.
    pub effects: Arc<EffectProducts>,
    /// Optional build-time image candidates for the admitted code.
    pub visual_plan: Option<Arc<super::visual_plan::VisualPlan>>,
}

impl CompiledStory {
    /// Validate host entry metadata in addition to B01 verification. Native
    /// admission happens when the session loads the program.
    pub fn validate(&self) -> Result<(), SourceError> {
        let p = self.program.package();
        validate_entry(&self.program, self.entry)?;
        let initializer = p
            .functions
            .get(self.initializer.index())
            .ok_or(SourceError::Entry)?;
        let init_signature = &p.signatures[initializer.signature.index()];
        if initializer.kind != bc::FunctionKind::Plain
            || initializer.context != bc::Context::Init
            || !initializer.captures.is_empty()
            || !init_signature.parameters.is_empty()
            || init_signature.rest.is_some()
            || p.modules[initializer.module.index()].initializer != Some(self.initializer)
        {
            return Err(SourceError::Entry);
        }
        Ok(())
    }
}

pub(super) fn validate_entry(
    program: &bc::VerifiedProgram,
    entry: bc::FunctionId,
) -> Result<(), SourceError> {
    let p = program.package();
    let function = p.functions.get(entry.index()).ok_or(SourceError::Entry)?;
    let signature = &p.signatures[function.signature.index()];
    if !function.captures.is_empty()
        || function.kind != bc::FunctionKind::Plain
        || function.context != bc::Context::Ordinary
        || signature
            .parameters
            .iter()
            .any(|parameter| parameter.default.is_none())
    {
        return Err(SourceError::Entry);
    }
    Ok(())
}

#[derive(Debug)]
pub enum SourceError {
    #[cfg(not(target_os = "vita"))]
    Source(aside_compiler::SourceTooLarge),
    #[cfg(not(target_os = "vita"))]
    Analysis(aside_compiler::semantic::AnalysisFailure),
    #[cfg(not(target_os = "vita"))]
    Lowering(Box<aside_compiler::lowering::Error>),
    Format(bc::Error),
    Entry,
    #[cfg(not(target_os = "vita"))]
    ProjectAnalysis(aside_compiler::semantic::ProjectAnalysis),
    #[cfg(not(target_os = "vita"))]
    ProjectLowering(aside_compiler::lowering::ProjectError),
    #[cfg(not(target_os = "vita"))]
    NativeArgument(aside_compiler::semantic::ModuleDiagnostic),
    #[cfg(not(target_os = "vita"))]
    Translation(TranslationDiagnostic),
    #[cfg(not(target_os = "vita"))]
    Effect(EffectDiagnostic),
    EffectProduct(EffectProductError),
}
impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for SourceError {}

fn compiler_intrinsic(
    name: &str,
    intrinsic: aside_compiler::semantic::Intrinsic,
    parameter: &str,
    result: aside_compiler::semantic::TypeHint,
    documentation: &str,
) -> Declaration {
    use aside_compiler::semantic::{
        CallEffect, ExternalParameter, ExternalSignature, SymbolReference, TypeHint,
    };
    let mut symbol = ExternalSymbol::function(
        name,
        ExternalSignature {
            parameters: vec![ExternalParameter {
                name: parameter.into(),
                ty: TypeHint::Any,
                mutable: false,
                default: false,
                rest: false,
            }],
            result,
            result_cases: Vec::new(),
            result_parameter: None,
            effect: CallEffect::NoWait,
            init_safe: Some(true),
            derived_safe: Some(true),
        },
    )
    .with_reference(SymbolReference {
        module: "reel".into(),
        version: "1".into(),
        export: Some(name.into()),
    });
    symbol.intrinsic = Some(intrinsic);
    let mut declaration = Declaration {
        symbol,
        documentation: documentation.into(),
        parameter_defaults: BTreeMap::new(),
        property_default: None,
        property_parameters: Vec::new(),
        parameter_documentation: BTreeMap::new(),
        property_groups: Vec::new(),
    };
    if intrinsic == aside_compiler::semantic::Intrinsic::Bind {
        let signature = declaration.symbol.signature.as_mut().unwrap();
        for (name, doc) in [
            (
                "scale",
                "Multiply the source by this number. Defaults to 1.",
            ),
            ("offset", "Add this number after scaling. Defaults to 0."),
        ] {
            signature.parameters.push(ExternalParameter {
                name: name.into(),
                ty: aside_host::source::number(),
                mutable: false,
                default: true,
                rest: false,
            });
            declaration
                .parameter_defaults
                .insert(name.into(), aside_host::source::ParameterDefault::Omitted);
            declaration
                .parameter_documentation
                .insert(name.into(), doc.into());
        }
    }
    declaration
}

/// The author CLI and runtime share this resolver and trusted native registry.
/// `content_version` is supplied by the asset/module resolver, not a save ID.
fn build_api() -> Api {
    let contracts = contracts();
    let mut api = Api {
        functions: documentation()
            .into_iter()
            .map(|doc| {
                let mut declaration = Declaration::native(&doc.contract, doc.markdown);
                declaration.symbol.signature = Some(doc.signature);
                declaration
            })
            .collect(),
        ..Default::default()
    };
    aside_std::describe(&mut api);
    super::stage::source::describe(&mut api);
    super::dialogue::describe(&mut api);
    super::results::describe(&mut api);
    super::saves::describe(&mut api);
    super::game::describe(&mut api);
    super::scopes::describe(&mut api);
    super::checkpoint::describe(&mut api);
    super::activity::describe(&mut api);
    super::media::describe(&mut api);
    super::rich_text::describe(&mut api);
    super::narrative::describe(&mut api);
    super::masks::describe(&mut api);
    super::effects::describe(&mut api);
    super::gradients::describe(&mut api);
    super::stage::interaction_appearance::describe(&mut api);
    super::stage::image_skin::describe(&mut api);
    super::capture::describe(&mut api);
    super::assets::describe(&mut api);
    super::window::describe(&mut api);
    super::input_hints::describe(&mut api);
    super::particles::describe(&mut api);
    super::activity::describe_controls(&mut api);
    super::localization::describe(&mut api);
    super::transitions::describe(&mut api);
    super::stage::configure::describe(&mut api);
    super::lists::describe(&mut api);
    super::pages::describe(&mut api);
    super::stage::scrollbar::describe(&mut api);
    api.refine(
        "reel::derive",
        aside_host::source::named("Binding"),
        &[("compute", aside_compiler::semantic::TypeHint::Closure)],
    );
    let owner = aside_host::source::nullable(aside_compiler::semantic::TypeHint::Union(vec![
        aside_host::source::named("reel::types::Node"),
        aside_host::source::named("reel::types::Scope"),
    ]));
    for declaration in &mut api.functions {
        let symbol = aside_host::source::canonical(&declaration.symbol);
        if !matches!(
            symbol.as_str(),
            "reel::scope" | "reel::reading" | "reel::stage::move_pointer"
        ) && let Some(signature) = &mut declaration.symbol.signature
        {
            for parameter in &mut signature.parameters {
                if parameter.name == "owner" {
                    parameter.ty = owner.clone();
                }
            }
        }
    }
    let references = contracts
        .iter()
        .map(registry::NativeContract::reference)
        .collect::<Vec<_>>();
    let exports = contracts
        .iter()
        .map(|contract| {
            let mut external = api
                .functions
                .iter()
                .find(|declaration| {
                    declaration.symbol.reference.as_deref() == Some(&contract.reference())
                })
                .map(|declaration| declaration.symbol.clone())
                .unwrap_or_else(|| contract.external());
            external.must_use_result = registry::is_node_constructor(&contract.symbol);
            if contract.symbol == "reel::derive" {
                external.intrinsic = Some(aside_compiler::semantic::Intrinsic::Derive);
            }
            external
        })
        .collect::<Vec<_>>();
    let mut resolver = MemoryResolver::default();
    let target = Declaration::constant(
        "reel::build",
        "1",
        "target",
        aside_compiler::semantic::CompileConstant::Utf8(HOST_BUILD_TARGET.into()),
        "The build target selected by --resource-target, such as windows, linux, macos or vita. Use ordinary if conditions to select platform effects or settings at compilation; unselected branches produce no executable body. Resource overlays use the same target. window.info().platform reports the running player instead.",
    );
    resolver.insert(ModuleInterface {
        canonical_path: "reel::build".into(),
        version: "1".into(),
        exports: vec![target.symbol.clone()],
    });
    api.constants.push(target);
    for module in aside_std::modules() {
        resolver.insert(module);
    }
    let mut prelude = exports
        .iter()
        .zip(&references)
        .filter(|(_, reference)| reference.module == "reel")
        .map(|(export, _)| export.clone())
        .collect::<Vec<_>>();
    prelude.extend(aside_std::prelude());
    use aside_compiler::semantic::{Intrinsic, TypeHint};
    for declaration in [
        compiler_intrinsic(
            "bind",
            Intrinsic::Bind,
            "property",
            aside_host::source::named("Binding"),
            "Create a Binding to an observable field or indexed property. A control can write through `bind(model.volume)` if the property is writable. Supply either named coefficient to get a read-only float, for example `bind(pose.sway, scale: -2, offset: 12)`. This computes `source * scale + offset` without a script callback. Coefficients are captured once and default to 1 and 0.",
        ),
        compiler_intrinsic(
            "value_of",
            Intrinsic::ValueOf,
            "value",
            TypeHint::Any,
            "Read the current value of a Binding. Reading inside derive tracks the source property as a dependency. Ordinary values pass through.",
        ),
    ] {
        prelude.push(declaration.symbol.clone());
        api.functions.push(declaration);
    }
    let build = Declaration::namespace(
        "reel::build",
        "1",
        "Values fixed when the game is compiled.",
    );
    prelude.push(build.symbol.clone());
    api.namespaces.push(build);
    for (module, documentation) in [
        (
            "reel::assets",
            "Read immutable data through the same packaged or loose resource namespace as images and media.",
        ),
        (
            "reel::stage",
            "Mount, inspect and capture the common stage, and query or request pointer movement.",
        ),
        (
            "reel::game",
            "Configure the game session, start a fresh story, and access dialogue, choices, reading state and history.",
        ),
        ("reel::audio", "Play, queue and mix audio sources."),
        (
            "reel::localization",
            "Load translation catalogs and select or read the current observable locale.",
        ),
        (
            "reel::saves",
            "Save, load, copy, list and delete story slots, and retrieve their captured thumbnails.",
        ),
        (
            "reel::persistent",
            "Read, write and delete persistent data shared across story sessions.",
        ),
        (
            "reel::window",
            "Read portable window information and request supported window configuration changes.",
        ),
        (
            "reel::mask",
            "Build immutable scalar mask expressions from image alpha, grayscale and arithmetic.",
        ),
    ] {
        let declaration = Declaration::namespace(module, "1", documentation);
        prelude.push(declaration.symbol.clone());
        api.namespaces.push(declaration);
        resolver.insert(ModuleInterface {
            canonical_path: module.into(),
            version: "1".into(),
            exports: exports
                .iter()
                .zip(&references)
                .filter(|(_, reference)| {
                    reference.module == module
                        && !(module == "reel::audio"
                            && reference.export.as_deref() == Some("await"))
                })
                .map(|(e, _)| e.clone())
                .collect(),
        });
    }

    prelude.extend(api.types.iter().map(aside_host::source::NamedType::symbol));
    resolver.insert(ModuleInterface {
        canonical_path: "reel".into(),
        version: "1".into(),
        exports: prelude.clone(),
    });
    let mut type_modules: std::collections::BTreeMap<String, Vec<ExternalSymbol>> =
        Default::default();
    for ty in &api.types {
        let symbol = ty.symbol();
        type_modules
            .entry(symbol.reference.as_ref().unwrap().module.clone())
            .or_default()
            .push(symbol);
    }
    for (canonical_path, exports) in type_modules {
        if let Some(module) = resolver.modules.get_mut(&canonical_path) {
            for symbol in exports {
                if !module
                    .exports
                    .iter()
                    .any(|existing| existing.name == symbol.name)
                {
                    module.exports.push(symbol);
                }
            }
        } else {
            resolver.insert(ModuleInterface {
                canonical_path,
                version: "1".into(),
                exports,
            });
        }
    }
    for symbol in prelude.iter_mut().chain(
        resolver
            .modules
            .values_mut()
            .flat_map(|module| module.exports.iter_mut()),
    ) {
        if let Some(declaration) = api
            .functions
            .iter()
            .find(|declaration| declaration.symbol.reference == symbol.reference)
        {
            symbol.signature = declaration.symbol.signature.clone();
        }
    }
    api.globals = prelude;
    api.modules = resolver.modules.into_values().collect();
    api
}

impl From<SourceError> for AdapterError {
    fn from(error: SourceError) -> Self {
        Self::Source(error)
    }
}
