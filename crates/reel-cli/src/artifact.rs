use super::{Checked, Failure, error};
use aside_compiler::{DiagnosticCode, TextRange, lowering::ProjectModule};
use aside_vm::bytecode as bc;
use reel_package as rp;
use serde_json::{Value, json};

pub struct Artifact {
    pub bytes: Vec<u8>,
    pub blake3: String,
    pub game_entry: Option<u32>,
    pub profile: BuildProfile,
    pub bytecode_bytes: usize,
}

/// A verified program and its sidecar data, ready to assemble with a distribution manifest.
pub struct PreparedCode {
    bytecode: bc::EncodedProgram,
    metadata: rp::Metadata,
    package_effects: rp::EffectProducts,
    pub profile: BuildProfile,
    pub text_pool: Option<Vec<u8>>,
    pub effects: std::sync::Arc<reel_engine::aside::source::EffectProducts>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BuildProfile {
    #[default]
    Debug,
    Release,
}
impl BuildProfile {
    pub fn name(self) -> &'static str {
        match self {
            Self::Debug => "debug",
            Self::Release => "release",
        }
    }
}

pub(crate) fn entry_parts(name: &str) -> Option<(&str, &str)> {
    let (module, function) = name.rsplit_once("::")?;
    module
        .split("::")
        .chain([function])
        .all(|part| {
            aside_compiler::lex(part).is_ok_and(|lexed| {
                lexed.diagnostics.is_empty()
                    && matches!(lexed.tokens.as_slice(), [token]
                        if token.kind == aside_compiler::SyntaxKind::Ident && token.text(part) == part)
            })
        })
        .then_some((module, function))
}

/// Resolve and validate a story entry function name to its bytecode function ID.
pub fn resolve_entry(checked: &Checked, entry: &str) -> Result<u32, Failure> {
    select_entry(checked, Some(entry))?
        .ok_or_else(|| {
            error(
                "entry",
                DiagnosticCode::InvalidHir,
                TextRange::empty(0.into()),
                format!("story entry {entry} was not found"),
            )
        })
}

pub(crate) fn select_entry(checked: &Checked, entry: Option<&str>) -> Result<Option<u32>, Failure> {
    let Some(name) = entry else { return Ok(None) };
    let p = checked.compilation.program.package();
    let fail = |range, message| error("entry", DiagnosticCode::InvalidHir, range, message);
    let (path, short) = entry_parts(name).ok_or_else(|| {
        fail(
            TextRange::empty(0.into()),
            format!("invalid entry '{name}'. Use MODULE::FUNCTION, for example main::demo"),
        )
    })?;
    let fallback = if path == "game::main" {
        "main".to_owned()
    } else {
        format!("game::{path}")
    };
    let modules = &checked.compilation.modules;
    let find = |path: &str| modules.iter().find(|m| m.metadata.canonical_path == path);
    let module = find(path).or_else(|| find(&fallback)).ok_or_else(|| {
        fail(
            TextRange::empty(0.into()),
            format!("entry module {path} was not found"),
        )
    })?;
    let at = |module: &ProjectModule, range, message| {
        let mut failed = fail(range, message);
        let source = &p.sources[module.source.index()];
        failed.diagnostics[0].source = Some(p.symbols[source.path.index()].clone());
        failed
    };
    let own = module
        .metadata
        .declarations
        .iter()
        .find(|d| p.symbols[d.name.index()] == short)
        .map(|d| (module, d));
    let (owner, declaration) = own
        .or_else(|| {
            let export = p.modules[module.module.index()]
                .exports
                .iter()
                .find(|e| p.symbols[e.name.index()] == short)?;
            let program = &checked.compilation.program;
            let target = program.global_binding(module.module, export.global).ok()?;
            modules.iter().find_map(|m| {
                m.metadata
                    .declarations
                    .iter()
                    .find(|d| {
                        program
                            .global_binding(m.module, d.global)
                            .is_ok_and(|b| b.offset == target.offset)
                    })
                    .map(|d| (m, d))
            })
        })
        .ok_or_else(|| {
            at(
                module,
                module.metadata.source_span,
                format!("story entry {name} was not found. Define fn {short}() in module {path}"),
            )
        })?;
    let function = &p.functions[declaration.output.index()];
    let signature = &p.signatures[function.signature.index()];
    if function.kind != bc::FunctionKind::Plain
        || function.context != bc::Context::Ordinary
        || !function.captures.is_empty()
        || signature.parameters.iter().any(|p| p.default.is_none())
    {
        return Err(at(owner, declaration.span,
            "story entry must be an Ordinary module-level function with no required parameters or captured variables".into()));
    }
    Ok(Some(declaration.output.0))
}

pub fn build(checked: &Checked, entry: Option<&str>) -> Result<Artifact, Failure> {
    build_with_profile(checked, entry, BuildProfile::Debug)
}

pub fn build_with_profile(
    checked: &Checked,
    entry: Option<&str>,
    profile: BuildProfile,
) -> Result<Artifact, Failure> {
    prepare_build(checked, entry, profile)?.finish(None)
}

/// Prepare a standalone ASB with embedded original text.
pub fn prepare_build(
    checked: &Checked,
    entry: Option<&str>,
    profile: BuildProfile,
) -> Result<PreparedCode, Failure> {
    prepare_code(checked, entry, profile, false)
}

/// Prepare code for export, externalizing original text in the release profile.
pub fn build_export(
    checked: &Checked,
    entry: &str,
    profile: BuildProfile,
) -> Result<PreparedCode, Failure> {
    prepare_code(
        checked,
        Some(entry),
        profile,
        profile == BuildProfile::Release,
    )
}

fn prepare_code(
    checked: &Checked,
    entry: Option<&str>,
    profile: BuildProfile,
    external_text: bool,
) -> Result<PreparedCode, Failure> {
    let compiled = &checked.compilation;
    let p = compiled.program.package();
    let fail = |detail| {
        error(
            "package",
            DiagnosticCode::InvalidHir,
            TextRange::empty(0.into()),
            detail,
        )
    };
    let game_entry = select_entry(checked, entry)?;
    let mut release = (profile == BuildProfile::Release).then(|| without_debug(p));
    let mut text_pool = None;
    if let Some(release) = release.as_mut()
        && external_text
    {
        text_pool = Some(bc::externalize_text(release).map_err(|e| fail(e.to_string()))?);
    }
    let release = release
        .map(|package| bc::verify(package, bc::Limits::default()))
        .transpose()
        .map_err(|e| fail(e.to_string()))?;
    let program = release.as_ref().unwrap_or(&compiled.program);
    let bytecode = program
        .encode(bc::Limits::default())
        .map_err(|e| fail(e.to_string()))?;
    let metadata = rp::Metadata {
        initializer: compiled.initializer.0,
        game_entry,
    };
    drop(release);
    let package_effects = package_effects(&checked.effects, bytecode.program()).map_err(fail)?;
    Ok(PreparedCode {
        bytecode,
        metadata,
        package_effects,
        profile,
        text_pool,
        effects: checked.effects.clone(),
    })
}

impl PreparedCode {
    pub(crate) fn body_bytes(&self) -> usize {
        self.bytecode.as_bytes().len() - self.bytecode.directory().len()
    }

    /// Serialize the ASB with its final external resource locations.
    pub fn encode(
        &self,
        manifest: Option<&rp::distribution::Distribution>,
    ) -> Result<Vec<u8>, rp::Error> {
        rp::encode(
            &self.bytecode,
            &self.metadata,
            manifest,
            &self.package_effects,
            rp::Limits::default(),
        )
    }

    /// Finish a build and record the identity of the exact bytes being published.
    pub fn finish(
        self,
        manifest: Option<&rp::distribution::Distribution>,
    ) -> Result<Artifact, Failure> {
        let bytes = self.encode(manifest).map_err(|e| {
            error(
                "package",
                DiagnosticCode::InvalidHir,
                TextRange::empty(0.into()),
                e.to_string(),
            )
        })?;
        Ok(Artifact {
            blake3: rp::digest(&bytes),
            bytes,
            game_entry: self.metadata.game_entry,
            profile: self.profile,
            bytecode_bytes: self.bytecode.as_bytes().len(),
        })
    }
}

fn package_effects(
    effects: &reel_engine::aside::source::EffectProducts,
    program: &bc::VerifiedProgram,
) -> Result<rp::EffectProducts, String> {
    let mut products = rp::EffectProducts {
        definitions: Vec::with_capacity(effects.definitions().len()),
        bindings: Vec::with_capacity(effects.bindings().len()),
    };
    for definition in effects.definitions() {
        products.definitions.push(rp::EffectDefinition {
            id: definition.id,
            bytes: reel_engine::aside::source::encode_definition(&definition.program)
                .map_err(|e| e.to_string())?,
        });
    }
    for binding in effects.bindings() {
        let function = program
            .package()
            .functions
            .get(binding.function.index())
            .ok_or("effect function out of range")?;
        let index = products
            .definitions
            .binary_search_by_key(&binding.definition.id, |definition| definition.id)
            .map_err(|_| "effect definition is missing")?;
        products.bindings.push(rp::EffectBinding {
            module: function.module.0,
            function: binding.function.0,
            definition: u32::try_from(index).map_err(|_| "effect definition index overflow")?,
            kind: if let Some(mask) = binding.mask.as_deref() {
                rp::EffectBindingKind::MaskTemplate {
                    key: reel_engine::aside::source::encode_mask_template(mask)
                        .map_err(|e| e.to_string())?,
                }
            } else {
                rp::EffectBindingKind::Function
            },
        });
    }
    Ok(products)
}

fn without_debug(p: &bc::RuntimePackage) -> bc::RuntimePackage {
    // Do not clone full sources or per-instruction mappings merely to discard
    // them: large projects can hold substantially more debug data than code.
    bc::BytecodePackage {
        format_version: p.format_version,
        language_version: p.language_version,
        host_abi_version: p.host_abi_version,
        content_version: p.content_version,
        text_pool: p.text_pool,
        symbols: p.symbols.clone(),
        types: p.types.clone(),
        constants: p.constants.clone(),
        signatures: p.signatures.clone(),
        natives: p.natives.clone(),
        modules: p.modules.clone(),
        functions: p
            .functions
            .iter()
            .map(|f| bc::FunctionDef {
                module: f.module,
                name: f.name,
                kind: f.kind,
                signature: f.signature,
                context: f.context,
                captures: f.captures.clone(),
                register_count: f.register_count,
                bindings: f.bindings.clone(),
                classes: f.classes.clone(),
                descriptors: f.descriptors.clone(),
                code: f.code.clone(),
                regions: f.regions.clone(),
                source_map: bc::CompactSourceMap::default(),
            })
            .collect(),
        capabilities: p.capabilities.clone(),
        sources: Vec::new(),
    }
}

pub fn package_limits_json() -> Value {
    let l = rp::Limits::default();
    json!({"source_offset_bits": u32::BITS, "asb_bytes": l.max_file_bytes,
        "metadata_bytes": l.max_metadata_bytes, "sections": l.max_sections,
        "effect_records": l.max_effect_records,
        "b01": {"bytes": l.bytecode.max_bytes, "records": l.bytecode.max_records,
            "registers": l.bytecode.max_registers,
            "allocation_bytes": l.bytecode.max_allocation_bytes, "work": l.bytecode.max_work}})
}
