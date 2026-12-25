//! Prepared asset programs and shared effect execution.
use super::{GpuError, native, programs, replay::Context, resources::Target};
use crate::common::{
    effect_cache, effect_plan,
    replay::{EffectPass, GroupEffects},
    scissor::Scissor,
};
use reel_ui::{frame::RecordLocation};
use std::rc::Rc;

pub(super) type Cache = effect_cache::Cache<Rc<Compiled>>;
pub(super) struct Compiled {
    program: native::Program,
    source: Option<native::Uniform>,
    context: Option<native::Uniform>,
    parameters: Vec<Option<native::Uniform>>,
    textures: Vec<Option<native::Uniform>>,
    texture_meta: Option<native::Uniform>,
}

fn compile(
    gpu: &super::ownership::Device,
    shader: &effect_plan::Shader<'_>,
    at: RecordLocation,
) -> Result<Rc<Compiled>, GpuError> {
    let effect_plan::Shader {
        lease,
        descriptor,
        bytes,
    } = *shader;
    let count = descriptor.parameters.len();
    let format = descriptor.format;
    if descriptor
        .textures
        .saturating_add(u32::from(descriptor.source_sampler))
        > gpu.capabilities().max_texture_units
    {
        return Err(GpuError::Unsupported {
            at,
            record: "effect textures exceed the device capacity",
        });
    }
    let code = super::super::effect_code(format, bytes, at)?;
    let program = programs::create_program(
        gpu,
        code,
        descriptor.output == reel_ui::stage::effect::EffectType::Float,
    )
    .map_err(|error| GpuError::Shader {
        at,
        asset: lease.version().key.0.clone(),
        source: Box::new(error),
    })?;
    let source = program.uniform("reel_source");
    let context = program.uniform("reel_context[0]");
    let parameters = (0..count)
        .map(|i| program.uniform(&format!("reel_parameter_{i}")))
        .collect();
    Ok(Rc::new(Compiled {
        source,
        context,
        parameters,
        textures: (0..descriptor.textures)
            .map(|i| program.uniform(&format!("reel_texture_{i}")))
            .collect(),
        texture_meta: program.uniform("reel_texture_meta[0]"),
        program,
    }))
}

impl GroupEffects for Context<'_> {
    fn effect_source(source: &Target) -> effect_plan::Source<'_, Target> {
        effect_plan::Source::sampled(source, source.size)
    }

    fn effect_raster(&self) -> ([u32; 2], Scissor) {
        (self.state.size, self.state.scissor)
    }

    fn encode_effect(
        &mut self,
        pass: EffectPass<'_, Target>,
        size: [u32; 2],
        scissor: Scissor,
    ) -> Result<Target, GpuError> {
        self.flush_draws()?;
        let effect = pass.effect;
        let drawing = pass.drawing;
        let source = &pass.source;
        let at = pass.at;
        let terminal = pass.terminal();
        let shader = effect_plan::shader(drawing, effect, at)?;
        let effect_plan::Shader {
            lease, descriptor, ..
        } = shader;
        let output = if let Some(output) = terminal {
            output.target.clone()
        } else {
            self.target_for(size, false)?
        };
        let Some(context) = pass.context(size, false) else {
            return Ok(output);
        };
        if scissor.empty() {
            return Ok(output);
        }
        if descriptor.source_sampler {
            self.ensure_sampled(&source.pixels.expect("sampled effect source").view)?;
        }
        let cache = &mut *self.effect_cache;
        let compiled = if let Some(compiled) = cache.get(descriptor.shader_key, lease) {
            compiled
        } else {
            let compiled = compile(self.gpu, &shader, at)?;
            cache.insert(descriptor.shader_key, lease, compiled.clone());
            compiled
        };
        self.ensure_target(&output)?;
        self.effects.push(compiled.clone());
        let image_capacity = effect.images.len() + usize::from(descriptor.source_sampler);
        let metadata_capacity = effect.images.len() * 2;
        let value_capacity = effect.values.len() + 3 + effect.images.len();
        let mut images = Vec::with_capacity(image_capacity);
        if descriptor.source_sampler {
            images.push(&source.pixels.expect("sampled effect source").view);
        }
        let mut metadata = Vec::with_capacity(metadata_capacity);
        let mut values = Vec::with_capacity(value_capacity);
        for (index, handle) in effect.images.iter().enumerate() {
            let image = self.images.get(handle).ok_or(GpuError::InvalidRecord {
                at,
                record: "effect texture is not resident",
            })?;
            values.extend(
                compiled.textures[index]
                    .as_ref()
                    .map(|u| native::UniformValue::Int(u, images.len() as i32)),
            );
            images.push(&image.storage.planes[0]);
            metadata.extend(image.texture_metadata());
        }
        values.extend(
            compiled
                .texture_meta
                .as_ref()
                .map(|u| native::UniformValue::Vec4Array(u, &metadata)),
        );
        values.extend(
            compiled
                .source
                .as_ref()
                .map(|u| native::UniformValue::Int(u, 0)),
        );
        values.extend(
            compiled
                .context
                .as_ref()
                .map(|u| native::UniformValue::Vec4Array(u, &context)),
        );
        for (uniform, value) in compiled.parameters.iter().zip(&effect.values) {
            values.extend(
                uniform
                    .as_ref()
                    .map(|u| native::UniformValue::Vec4(u, effect_plan::slot(*value))),
            );
        }
        let _draw = reel_core::profile::Scope::new(reel_core::profile::Phase::Draw);
        self.gpu.draw(native::Draw {
            target: native::Target::Framebuffer(&output.framebuffer),
            size,
            program: &compiled.program,
            vertices: &self.programs.vertices,
            instances: None,
            indices: Some(&self.programs.indices),
            range: 0..6,
            textures: &images,
            uniforms: &values,
            blend: if terminal.is_some() {
                native::Blend::Premultiplied
            } else {
                native::Blend::Replace
            },
            scissor: Some([scissor.x, scissor.y, scissor.width, scissor.height]),
        })?;
        Ok(output)
    }

    fn reconstruct_effect(
        &mut self,
        low: &Target,
        terminal: Option<effect_plan::Terminal<'_, Target>>,
    ) -> Result<Target, GpuError> {
        let output = if let Some(terminal) = &terminal {
            terminal.target.clone()
        } else {
            self.target()?
        };
        self.combine(
            &output,
            low,
            low,
            terminal.map_or(1., |t| t.opacity),
            0.,
            super::replay::CompositeOperation::Resample,
        )?;
        Ok(output)
    }
}
