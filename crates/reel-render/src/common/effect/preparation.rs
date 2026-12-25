use super::{Language, compile_fragment};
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

/// Compile one shader fragment for the selected player.
pub fn prepare_shader(
    id: EffectDefinitionId,
    program: &EffectProgram,
    target: ShaderTarget<'_>,
) -> io::Result<PreparedShader> {
    let (language, format) = match &target {
        ShaderTarget::Wgsl => (Language::Wgsl, EffectShaderFormat::Wgsl),
        ShaderTarget::Gxp(_) => (Language::Cg, EffectShaderFormat::Gxp),
    };
    let fragment = compile_fragment(program, language, MAX_SHADER_BYTES)
        .map_err(|error| io::Error::other(format!("effect shader generation failed: {error:?}")))?;
    let source_bytes = fragment.source.len() as u64;
    let raw = match target {
        ShaderTarget::Wgsl => fragment.source.into_bytes(),
        ShaderTarget::Gxp(compile) => compile(&fragment.source)?,
    };
    let textures = program.textures().len() as u32;
    let descriptor = EffectShaderDescriptor::with_textures(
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
