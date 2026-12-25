use super::{Language, OutputTail, compile_fragment, compile_fragment_with_tail};
use reel_ui::{
    resources::{EffectShaderDescriptor, EffectShaderFormat},
    stage::effect::{EffectDefinitionId, EffectProgram},
};
use std::io;

/// Maximum generated source and encoded asset size for one effect.
pub const MAX_SHADER_BYTES: usize = 4 << 20;

/// Browser and desktop consume WGSL directly. Vita supplies its offline compiler.
pub enum ShaderTarget<'a> {
    Wgsl,
    Gxp(&'a mut dyn FnMut(&str) -> io::Result<Vec<u8>>),
}

/// Encoded shader asset and the bytes of source generated to produce it.
pub struct PreparedShader {
    pub bytes: Vec<u8>,
    pub source_bytes: u64,
}

/// Generate all admitted variants and encode the shader asset consumed by the player.
pub fn prepare_shader(
    id: EffectDefinitionId,
    program: &EffectProgram,
    mut target: ShaderTarget<'_>,
) -> io::Result<PreparedShader> {
    let (language, format) = match &target {
        ShaderTarget::Wgsl => (Language::Wgsl, EffectShaderFormat::Wgsl),
        ShaderTarget::Gxp(_) => (Language::Cg, EffectShaderFormat::Gxp),
    };
    let mut source_bytes = 0;
    let mut encode = |source: String| {
        source_bytes += source.len() as u64;
        match &mut target {
            ShaderTarget::Wgsl => Ok(source.into_bytes()),
            ShaderTarget::Gxp(compile) => compile(&source),
        }
    };

    let fragment = compile_fragment(program, language, MAX_SHADER_BYTES)
        .map_err(|error| io::Error::other(format!("effect shader generation failed: {error:?}")))?;
    let mut raw = encode(fragment.source)?;
    let textures = program.textures().len() as u32;
    let coverage_offset = if EffectShaderDescriptor::supports_coverage(
        fragment.output_type,
        textures,
        fragment.source_sampler,
    ) {
        let masked = compile_fragment_with_tail(
            program,
            language,
            OutputTail::AlphaCoverage,
            MAX_SHADER_BYTES,
        )
        .map_err(io::Error::other)?;
        let code = encode(masked.source)?;
        let offset = u32::try_from(raw.len()).map_err(io::Error::other)?;
        raw.extend_from_slice(&code);
        Some(offset)
    } else {
        None
    };

    let mut descriptor = EffectShaderDescriptor::with_textures(
        id,
        format,
        fragment
            .parameters
            .slots
            .iter()
            .map(|slot| slot.ty)
            .collect(),
        textures,
        fragment.source_sampler,
        fragment.output_type,
        &raw,
    )
    .map_err(io::Error::other)?;
    if let Some(offset) = coverage_offset {
        descriptor = descriptor
            .with_coverage_variant(offset, &raw)
            .map_err(io::Error::other)?;
    }

    let bytes = descriptor.encode_payload(&raw).map_err(io::Error::other)?;
    if bytes.len() > MAX_SHADER_BYTES {
        return Err(io::Error::other(
            "prepared effect shader exceeds its byte limit",
        ));
    }
    Ok(PreparedShader {
        bytes,
        source_bytes,
    })
}
