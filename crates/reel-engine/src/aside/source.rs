//! Source compilation and editor metadata share ABI v1 descriptions with runtime admission.
//! The `authoring` feature enables source analysis and compilation. Loading and
//! validating a [`CompiledStory`] only requires the shared declarations.
use super::registry;
use aside_compiler::semantic::{ExternalSymbol, MemoryResolver, ModuleInterface};
use aside_host::source::{Api, Declaration};
use aside_vm::bytecode as bc;
pub use bc::FunctionId as StoryFunction;
use std::{
    collections::BTreeMap,
    sync::{Arc, OnceLock},
};

#[cfg(feature = "authoring")]
mod authoring;
mod effect_products;
mod schema;

#[cfg(feature = "authoring")]
pub use authoring::*;
pub use effect_products::{
    EffectBinding, EffectDefinition, EffectDefinitionId, EffectLoadLimits, EffectLocation,
    EffectOrigin, EffectProductError, EffectProducts, EncodedEffectBinding, decode_definition,
    encode_definition, encode_mask_template,
};
pub use schema::{
    API_SCHEMA_VERSION, ApiSchema, CallableSchema, ConstantSchema, FieldSchema, FunctionSchema,
    MethodSchema, ModuleSchema, NodePropertySchema, ParameterSchema, TypeSchema, api_schema,
    api_schema_json,
};

/// Offer literal spellings from native parsers while keeping dynamic strings valid.
pub fn literal_argument_choices(module: &str, export: &str, parameter: &str) -> Vec<&'static str> {
    use super::stage::{flow, popup, property_values, scroll};
    match (module, export, parameter) {
        (
            "reel",
            constructor,
            "blend" | "writing_mode" | "stretch" | "text_align" | "text_fit" | "pointer_events",
        ) if registry::is_node_constructor(&format!("reel::{constructor}")) => {
            match (constructor, parameter) {
                (_, "blend") => property_values::BLEND_CHOICES.to_vec(),
                (_, "stretch") => property_values::STRETCH_CHOICES.to_vec(),
                (_, "text_align") => property_values::TEXT_ALIGN_CHOICES.to_vec(),
                (_, "text_fit") => property_values::TEXT_FIT_CHOICES.to_vec(),
                (_, "pointer_events") => property_values::POINTER_EVENTS_CHOICES.to_vec(),
                ("text_input" | "text_area", _) => property_values::WRITING_MODE_CHOICES
                    .iter()
                    .copied()
                    .filter(|word| {
                        property_values::writing_mode_word(word.as_bytes())
                            .is_some_and(|mode| !mode.is_vertical())
                    })
                    .collect(),
                _ => property_values::WRITING_MODE_CHOICES.to_vec(),
            }
        }
        ("reel", "linear_gradient", "space") => vec!["bounds", "glyph"],
        ("reel", "popup" | "tooltip", "placement") => popup::PLACEMENT_CHOICES.to_vec(),
        ("reel", "row" | "column", "justify") => flow::JUSTIFY_CHOICES.to_vec(),
        ("reel", "image" | "video", "repeat") => property_values::REPEAT_CHOICES.to_vec(),
        ("reel", "image" | "video", "fit") => property_values::FIT_CHOICES.to_vec(),
        ("reel", "image" | "video", "sampling") => property_values::SAMPLING_CHOICES.to_vec(),
        ("reel", "image" | "video", "alpha_layout") => {
            property_values::ALPHA_LAYOUT_CHOICES.to_vec()
        }
        ("reel", "scroll", "content_align") => scroll::ALIGN_CHOICES.to_vec(),
        ("reel", "scroll", "overscroll") => scroll::OVERSCROLL_CHOICES.to_vec(),
        ("reel", "scroll", "axis") => scroll::AXIS_CHOICES.to_vec(),
        ("reel", "scrollbar" | "image_strip", "axis") => vec!["horizontal", "vertical"],
        ("reel", "tween" | "motion" | "keyframes", "easing")
        | ("reel::stage", "transition", "easing")
        | ("reel::scroll", "reveal_child", "easing") => super::activity::easing::CHOICES.to_vec(),
        ("reel::stage", "focus", "visibility") => vec!["show", "preserve"],
        ("reel::list", "scroll_to", "align") => vec!["nearest", "start", "center", "end"],
        ("reel::stage", "transition", "skip")
        | ("reel", "wait", "skip")
        | ("reel::action", "run", "skip") => vec!["keep", "finish"],
        ("reel::audio", "play", "skip") => vec!["keep", "omit"],
        ("reel::audio", "play", "group") => super::media::GROUP_CHOICES.to_vec(),
        ("reel::audio", "group_volume", "group") => [super::media::MASTER_GROUP]
            .into_iter()
            .chain(super::media::GROUP_CHOICES.iter().copied())
            .collect(),
        _ => Vec::new(),
    }
}

static SOURCE_API: OnceLock<Api> = OnceLock::new();
const BUILD_MODULE: &str = "reel::build";
const TARGET_EXPORT: &str = "target";
const HOST_BUILD_TARGET: &str = if cfg!(all(target_arch = "wasm32", target_os = "unknown")) {
    "web"
} else {
    std::env::consts::OS
};

/// Trusted native ABI declarations, shared by compilation and VM admission.
pub fn contracts() -> &'static [aside_host::NativeContract] {
    static CONTRACTS: OnceLock<Vec<aside_host::NativeContract>> = OnceLock::new();
    CONTRACTS.get_or_init(|| {
        registry::bindings()
            .iter()
            .map(|b| b.contract.clone())
            .collect()
    })
}

pub(super) fn contract(symbol: &str) -> Option<&'static aside_host::NativeContract> {
    registry::binding(symbol).map(|b| &b.contract)
}

/// Precise source types and English declarations shared by compilation and editors.
/// The immutable registry is constructed once for the process.
pub fn api() -> &'static Api {
    SOURCE_API.get_or_init(|| api_for_target(HOST_BUILD_TARGET))
}

/// Trusted nominal registrations derived from the same source type declarations.
/// ASB-only playback retains the registration projection and releases the
/// temporary source schema. Compilation and editors reuse their existing cache.
pub fn types() -> &'static [bc::HostTypeSupport] {
    static TYPES: OnceLock<Vec<bc::HostTypeSupport>> = OnceLock::new();
    TYPES.get_or_init(|| match SOURCE_API.get() {
        Some(api) => api.registrations(),
        None => host_declarations().registrations(),
    })
}

/// Read the current registered signatures and English source documentation.
/// Editor clients use the resolved canonical symbol to select a hover entry.
pub fn documentation() -> Vec<aside_host::NativeDocumentation> {
    registry::bindings()
        .iter()
        .filter(|b| b.invoke.is_public())
        .map(|b| aside_host::NativeDocumentation {
            contract: b.contract.clone(),
            signature: api()
                .native(&b.contract.symbol)
                .symbol
                .signature
                .clone()
                .unwrap(),
            markdown: b.documentation,
            replay: b.replay,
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

/// Verified bytecode, entry points and products shared by source and ASB playback.
pub struct CompiledStory {
    pub program: bc::VerifiedProgram,
    /// Run the real emitted module initializer before the selected story entry.
    pub initializer: bc::FunctionId,
    pub entry: bc::FunctionId,
    /// Validated effect definitions indexed by final linked FunctionId.
    pub effects: Arc<EffectProducts>,
}

/// The selected initializer or game entry violates the story calling convention.
#[derive(Debug)]
pub struct InvalidStoryEntry;

impl std::fmt::Display for InvalidStoryEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid story initializer or game entry")
    }
}
impl std::error::Error for InvalidStoryEntry {}

impl CompiledStory {
    /// Validate host entry metadata in addition to B01 verification. Native
    /// admission happens when the session loads the program.
    pub fn validate(&self) -> Result<(), InvalidStoryEntry> {
        let p = self.program.package();
        validate_entry(&self.program, self.entry)?;
        let initializer = p
            .functions
            .get(self.initializer.index())
            .ok_or(InvalidStoryEntry)?;
        let init_signature = &p.signatures[initializer.signature.index()];
        if initializer.kind != bc::FunctionKind::Plain
            || initializer.context != bc::Context::Init
            || !initializer.captures.is_empty()
            || !init_signature.parameters.is_empty()
            || init_signature.rest.is_some()
            || p.modules[initializer.module.index()].initializer != Some(self.initializer)
        {
            return Err(InvalidStoryEntry);
        }
        Ok(())
    }
}

pub(super) fn validate_entry(
    program: &bc::VerifiedProgram,
    entry: bc::FunctionId,
) -> Result<(), InvalidStoryEntry> {
    let p = program.package();
    let function = p.functions.get(entry.index()).ok_or(InvalidStoryEntry)?;
    let signature = &p.signatures[function.signature.index()];
    if !function.captures.is_empty()
        || function.kind != bc::FunctionKind::Plain
        || function.context != bc::Context::Ordinary
        || signature
            .parameters
            .iter()
            .any(|parameter| parameter.default.is_none())
    {
        return Err(InvalidStoryEntry);
    }
    Ok(())
}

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

// Runtime admission only needs the types declared here. Module resolution
// and the target-specific prelude are built separately for source clients.
fn host_declarations() -> Api {
    let mut api = Api {
        functions: registry::bindings()
            .iter()
            .filter(|b| b.invoke.is_public())
            .map(|b| {
                let mut declaration = b.declaration();
                declaration.symbol.must_use_result =
                    registry::is_node_constructor(&b.contract.symbol);
                if matches!(
                    b.invoke,
                    super::dispatch::Route::Native(super::dispatch::Kind::Derive)
                ) {
                    declaration.symbol.intrinsic =
                        Some(aside_compiler::semantic::Intrinsic::Derive);
                }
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
    super::activity::describe(&mut api);
    super::media::describe(&mut api);
    super::rich_text::describe(&mut api);
    super::narrative::describe(&mut api);
    super::masks::describe(&mut api);
    super::effects::describe(&mut api);
    super::gradients::describe(&mut api);
    super::box_shadow::describe(&mut api);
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
        aside_host::source::named("binding"),
        &[("compute", aside_compiler::semantic::TypeHint::Closure)],
    );
    api
}

/// Build an independent editor schema with the selected `build.target` value.
/// Use [`api`] to share the host's default declarations across compilations.
pub fn api_for_target(target: &str) -> Api {
    let mut api = host_declarations();
    let mut exports: BTreeMap<String, Vec<ExternalSymbol>> = BTreeMap::new();
    for declaration in &api.functions {
        let symbol = &declaration.symbol;
        let Some(reference) = symbol.reference.as_deref() else {
            continue;
        };
        // The await adapter is a bound method, not a module export.
        if reference.module == "reel::audio" && reference.export.as_deref() == Some("await") {
            continue;
        }
        exports
            .entry(reference.module.clone())
            .or_default()
            .push(symbol.clone());
    }
    let mut resolver = MemoryResolver::default();
    let target = Declaration::constant(
        BUILD_MODULE,
        "1",
        TARGET_EXPORT,
        aside_compiler::semantic::CompileConstant::Utf8(target.into()),
        "The build target selected by --resource-target, such as windows, linux, macos or vita. Use ordinary if conditions to select platform effects or settings at compilation; unselected branches produce no executable body. Resource overlays use the same target. window.info().platform reports the running player instead.",
    );
    resolver.insert(ModuleInterface {
        canonical_path: BUILD_MODULE.into(),
        version: "1".into(),
        exports: vec![target.symbol.clone()],
    });
    api.constants.push(target);
    for module in aside_std::modules() {
        resolver.insert(module);
    }
    let mut prelude = exports.remove("reel").unwrap_or_default();
    prelude.extend_from_slice(&aside_std::prelude());
    use aside_compiler::semantic::{Intrinsic, TypeHint};
    for declaration in [
        compiler_intrinsic(
            "bind",
            Intrinsic::Bind,
            "property",
            aside_host::source::named("binding"),
            "Create a binding to an observable field or indexed property. A control can write through `bind(model.volume)` if the property is writable. Supply either named coefficient to get a read-only float, for example `bind(pose.sway, scale: -2, offset: 12)`. This computes `source * scale + offset` without a script callback. Coefficients are captured once and default to 1 and 0.",
        ),
        compiler_intrinsic(
            "value_of",
            Intrinsic::ValueOf,
            "value",
            TypeHint::Any,
            "Read the current value of a binding. Reading inside derive tracks the source property as a dependency. Ordinary values pass through.",
        ),
    ] {
        prelude.push(declaration.symbol.clone());
        api.functions.push(declaration);
    }
    let build =
        Declaration::namespace(BUILD_MODULE, "1", "Values fixed when the game is compiled.");
    prelude.push(build.symbol.clone());
    api.namespaces.push(build);
    for (module, documentation) in [
        (
            "reel::story",
            "Play chapters, record outcomes and control saving and rollback.",
        ),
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
            "Select or read the current observable locale.",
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
            exports: exports.remove(module).unwrap_or_default(),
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
    api.globals = prelude.into();
    api.modules = resolver.modules.into_values().collect();
    api
}
