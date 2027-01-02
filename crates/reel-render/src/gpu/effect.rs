//! Prepared WGSL products with the same source/parameter ABI as GXM.
use super::{Gpu, GpuError, Quality, pipeline, replay::Context, targets::Target};
use crate::common::{
    effect_cache, effect_plan,
    replay::{EffectPass, GroupEffects},
    scissor::Scissor,
};
use reel_ui::{frame::RecordLocation, resources::EffectShaderFormat};
use std::sync::{Arc, Mutex};

#[derive(Default)]
pub(super) struct Cache(Mutex<[effect_cache::Cache<Arc<Compiled>>; 2]>);
pub(super) struct Compiled {
    pipeline: wgpu::RenderPipeline,
    shader: Arc<Shader>,
}
struct Shader {
    bindings: super::bindings::Bindings,
    layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    module: wgpu::ShaderModule,
}
impl Drop for Shader {
    fn drop(&mut self) {
        self.bindings.retire_layout(&self.layout);
    }
}
impl Cache {
    pub(super) fn prune(&self) {
        for cache in &mut *self.0.lock().unwrap() {
            cache.prune();
        }
    }
    fn get(
        &self,
        gpu: &Gpu,
        quality: Quality,
        terminal: bool,
        shader: &effect_plan::Shader<'_>,
        at: RecordLocation,
    ) -> Result<Arc<Compiled>, GpuError> {
        let effect_plan::Shader {
            lease,
            descriptor,
            bytes,
        } = *shader;
        if descriptor.format != EffectShaderFormat::Wgsl {
            return Err(GpuError::Unsupported {
                at,
                record: "WGPU requires a prepared WGSL effect shader",
            });
        }
        if descriptor.parameters.len().saturating_mul(16).max(16)
            > gpu.device.limits().max_uniform_buffer_binding_size as usize
        {
            return Err(GpuError::Unsupported {
                at,
                record: "effect uniforms exceed the device capacity",
            });
        }
        if descriptor
            .textures
            .saturating_add(u32::from(descriptor.source_sampler))
            > gpu.device.limits().max_sampled_textures_per_shader_stage
            || descriptor.textures as u64 * 32 > gpu.device.limits().max_uniform_buffer_binding_size
        {
            return Err(GpuError::Unsupported {
                at,
                record: "effect textures exceed the device capacity",
            });
        }
        let mut caches = self.0.lock().unwrap();
        let variant = usize::from(terminal);
        if let Some(compiled) = caches[variant].get(descriptor.shader_key, lease) {
            return Ok(compiled);
        }
        // Only the blend state differs when writing directly to the parent.
        let existing_shader = caches
            .iter()
            .find_map(|cache| cache.peek(descriptor.shader_key))
            .map(|compiled| compiled.shader.clone());
        let shader_error = |error| GpuError::Shader {
            at,
            asset: lease.version().key.0.clone(),
            source: Box::new(error),
        };
        let (shader, pipeline) = pipeline::validated(gpu, || {
            let shader = match existing_shader {
                Some(shader) => shader,
                None => shader_program(gpu, descriptor, bytes, at)?,
            };
            let pipeline = pipeline::pipeline_with_layout(
                &gpu.device,
                quality,
                &shader.pipeline_layout,
                &shader.module,
                (pipeline::VertexInput::None, "vertex"),
                pipeline::FragmentOutput {
                    entry: "fragment",
                    blend: terminal.then_some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                },
            );
            Ok::<_, GpuError>((shader, pipeline))
        })
        .map_err(shader_error)??;
        let compiled = Arc::new(Compiled { pipeline, shader });
        caches[variant].insert(descriptor.shader_key, lease, compiled.clone());
        Ok(compiled)
    }
}

fn shader_program(
    gpu: &Gpu,
    descriptor: &reel_ui::resources::EffectShaderDescriptor,
    bytes: &[u8],
    at: RecordLocation,
) -> Result<Arc<Shader>, GpuError> {
    let source = std::str::from_utf8(bytes).map_err(|_| GpuError::InvalidRecord {
        at,
        record: "effect WGSL encoding",
    })?;
    let mut entries = Vec::with_capacity(3 + descriptor.textures as usize);
    entries.push(pipeline::sampler(1));
    if descriptor.source_sampler {
        entries.push(pipeline::texture(0));
    }
    if descriptor.textures != 0 {
        entries.extend((0..descriptor.textures).map(|i| pipeline::texture(5 + i)));
    }
    let layout = gpu
        .device
        .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("prepared effect"),
            entries: &entries,
        });
    let pipeline_layout = gpu
        .device
        .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("prepared effect"),
            bind_group_layouts: &[Some(&super::uniform::layout(&gpu.device)), Some(&layout)],
            immediate_size: 0,
        });
    let module = pipeline::shader_module(&gpu.device, source);
    Ok(Arc::new(Shader {
        bindings: gpu.bindings.clone(),
        layout,
        pipeline_layout,
        module,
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
        let output = if let Some(output) = terminal {
            output.target.clone()
        } else {
            self.target_for(size, false)?
        };
        let Some(context) = pass.context(
            size,
            self.quality.format == wgpu::TextureFormat::Rgba16Float,
        ) else {
            return Ok(output);
        };
        if scissor.empty() {
            return Ok(output);
        }
        if shader.descriptor.source_sampler {
            self.ensure_sampled(&source.pixels.expect("sampled effect source").view);
        }
        let compiled =
            self.pipelines
                .effects
                .get(self.gpu, self.quality, terminal.is_some(), &shader, at)?;
        let bytes: &[u8] = bytemuck::cast_slice(&context);
        let (uniform, [coords, params, metadata]) = self.uniforms.allocate([
            bytes.len(),
            effect.values.len().max(1) * 16,
            effect.images.len() * 32,
        ])?;
        coords.copy_from_slice(bytes);
        for (value, slot) in effect
            .values
            .iter()
            .zip(params.as_chunks_mut::<16>().0.iter_mut())
        {
            slot.copy_from_slice(bytemuck::cast_slice(&effect_plan::slot(*value)));
        }
        let mut textures = super::bindings::Textures::new(&compiled.shader.layout);
        textures.sampler(1, &self.pipelines.samplers[0]);
        if shader.descriptor.source_sampler {
            textures.texture(0, &source.pixels.expect("sampled effect source").view);
        }
        for (i, (handle, dst)) in effect
            .images
            .iter()
            .zip(metadata.as_chunks_mut::<32>().0.iter_mut())
            .enumerate()
        {
            let image = self.images.get(handle).ok_or(GpuError::InvalidRecord {
                at,
                record: "effect texture is not resident",
            })?;
            let values = effect_plan::texture_metadata(image.layout, image.encoding);
            dst.copy_from_slice(bytemuck::cast_slice(&values));
            textures.texture(5 + i as u32, &image.view);
        }
        let bindings = textures.bind(self.gpu);
        self.effects.push(compiled.clone());
        let attachment = output.attachment(self.target_writes.take(output.slot));
        let mut pass = self.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("prepared effect"),
            color_attachments: &[Some(attachment)],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            multiview_mask: None,
            occlusion_query_set: None,
        });
        pass.set_viewport(0., 0., output.size[0] as f32, output.size[1] as f32, 0., 1.);
        pass.set_pipeline(&compiled.pipeline);
        uniform.bind(&mut pass, &bindings);
        scissor.apply(&mut pass);
        pass.draw(0..3, 0..1);
        drop(pass);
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
            &low.view,
            &low.view,
            terminal.map_or(1., |t| t.opacity),
            0.,
            pipeline::CompositeOperation::Resample,
        )?;
        Ok(output)
    }
}

#[cfg(all(test, feature = "gpu-tests"))]
mod tests;
