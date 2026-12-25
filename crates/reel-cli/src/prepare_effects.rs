//! Compile typed effect resources into the owning preview or export workspace.
use reel_player::assets::SelectedFiles;
use reel_engine::aside::source::{EffectDefinition, EffectProducts};
use reel_package::archive::{ArchiveKind, ArchiveWriter};
pub use reel_render::effect::MAX_SHADER_BYTES;
use reel_render::effect::gxp_compiler::{Compiler, Stage};
use reel_render::effect::{ShaderTarget, prepare_shader};
use reel_ui::resources::EffectShaderFormat;
use std::{
    fs::{self, File},
    io,
    path::Path,
};

/// Targets emitted for the host renderer or for an offline Vita distribution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Desktop,
    Vita,
}
impl Target {
    /// Resource preview targets do not change a desktop renderer. Export selects
    /// this target from its actual destination; development always uses Desktop.
    pub fn for_export(name: &str) -> Self {
        if name == "vita" {
            Self::Vita
        } else {
            Self::Desktop
        }
    }
}

/// Compile the shaders consumed on this target. The files are released with
/// the preview worker or immediately after the export has copied them.
pub fn prepare(
    project: &Path,
    products: &EffectProducts,
    target: Target,
) -> io::Result<SelectedFiles> {
    let mut prepared = SelectedFiles::default();
    if products.is_empty() {
        return Ok(prepared);
    }
    let input = project.join("src/main.aside");
    let format = match target {
        Target::Desktop => EffectShaderFormat::Wgsl,
        Target::Vita => EffectShaderFormat::Gxp,
    };
    let compiler = (target == Target::Vita)
        .then(Compiler::new)
        .transpose()
        .map_err(|error| {
            diagnostic(
                products,
                products.definitions().next().unwrap(),
                format,
                &input,
                error,
            )
        })?;
    for definition in products.definitions() {
        let mut compile =
            |source: &str| compiler.as_ref().unwrap().compile(Stage::Fragment, source);
        let shader = if compiler.is_some() {
            ShaderTarget::Gxp(&mut compile)
        } else {
            ShaderTarget::Wgsl
        };
        let shader = prepare_shader(definition.id, &definition.program, shader)
            .map_err(|error| diagnostic(products, definition, format, &input, error))?;
        let name = format.asset_path(definition.id);
        let path = crate::resource_conversion::temporary(&mut prepared, "reel-effect")?;
        fs::write(&path, shader.bytes)?;
        prepared.files.insert(name, path);
    }
    Ok(prepared)
}

fn diagnostic(
    products: &EffectProducts,
    definition: &EffectDefinition,
    format: EffectShaderFormat,
    input: &Path,
    error: io::Error,
) -> io::Error {
    let origin = products.origin(definition.id);
    let location = origin
        .and_then(|origin| origin.location.as_ref())
        .map(|location| format!("{}:{}:{}", location.file, location.line, location.column))
        .unwrap_or_else(|| input.display().to_string());
    let function = origin.map_or("unknown function", |origin| origin.function.as_ref());
    let id = blake3::Hash::from(definition.id).to_hex();
    io::Error::new(
        error.kind(),
        format!(
            "{location}: {function} (effect {id}, {})\n{error}",
            format.suffix()
        ),
    )
}

/// Publish shaders next to a portable ASB using the existing seekable resource
/// archive. Earlier ASBs retain their immutable archives across later builds.
pub fn archive(
    prepared: &SelectedFiles,
    output: &Path,
) -> io::Result<Option<crate::distribution::PublishedArchive>> {
    if prepared.files.is_empty() {
        return Ok(None);
    }
    fs::create_dir_all(output)?;
    let mut candidate = tempfile::NamedTempFile::new_in(output)?;
    let mut writer = ArchiveWriter::new(candidate.as_file_mut(), ArchiveKind::Resources)?;
    let mut hash = blake3::Hasher::new();
    hash.update(b"Reel effect resources v1\0");
    for (name, path) in &prepared.files {
        let entry = writer.add(name, &mut File::open(path)?)?;
        hash.update(&(name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        hash.update(&entry.length.to_le_bytes());
        hash.update(&entry.version);
    }
    let (_, identity) = writer.finish()?;
    let path = output.join(format!("effects-{}.rpk", hash.finalize().to_hex()));
    crate::distribution::PublishedArchive::publish(path, candidate, identity).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effect_diagnostics_preserve_origin_and_original_compiler_error() {
        let checked = crate::check("\nfn sample(pixel, amount: float = 0.5) -> float { amount }\nfn main() { effect(sample); }", "src/shader.aside").unwrap();
        for profile in [crate::BuildProfile::Debug, crate::BuildProfile::Release] {
            let artifact =
                crate::build_with_profile(&checked, Some("main::main"), profile).unwrap();
            let story = reel_player::distribution::decode_story(&artifact.bytes).unwrap();
            let definition = story.effects.definitions().next().unwrap();
            let input = Path::new("compiled-input.asb");
            let original = "shader line 7: original compiler diagnostic\nsecond line";
            let error = diagnostic(
                &story.effects,
                definition,
                EffectShaderFormat::Gxp,
                input,
                io::Error::new(io::ErrorKind::InvalidData, original),
            );
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            let text = error.to_string();
            assert!(text.ends_with(original));
            assert!(
                text.contains("main::sample (effect ") && text.contains(", gxp)"),
                "{text}"
            );
            if profile == crate::BuildProfile::Debug {
                let location = story
                    .effects
                    .origin(definition.id)
                    .unwrap()
                    .location
                    .as_ref()
                    .unwrap();
                assert_eq!(location.file.as_ref(), "src/shader.aside");
                assert_eq!(location.line, 2);
                assert!(location.column > 0);
                assert!(text.starts_with("src/shader.aside:2:"), "{text}");
            } else {
                assert!(
                    story
                        .effects
                        .origin(definition.id)
                        .unwrap()
                        .location
                        .is_none()
                );
                assert!(text.starts_with("compiled-input.asb:"), "{text}");
            }
            assert!(story.effects.storage_bytes() > definition.storage_bytes());
        }
    }
}
