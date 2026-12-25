//! Prepared asset programs and shared effect execution.
use super::{GpuError, native, programs, replay::Context, resources::Target};
use crate::common::{
    effect_cache, effect_plan, effect_resolution,
    replay::{EffectPass, GroupEffects},
    scissor::Scissor,
};
use reel_ui::{frame::RecordLocation};
use std::rc::Rc;

#[derive(Default)]
pub(super) struct Cache([effect_cache::Cache<Rc<Compiled>>; 6]);
impl Cache {
    pub fn prune(&mut self) {
        for cache in &mut self.0 {
            cache.prune();
        }
    }
}
pub(super) struct Compiled {
    program: native::Program,
    source: Option<native::Uniform>,
    coverage: Option<native::Uniform>,
    context: Option<native::Uniform>,
    parameters: Vec<Option<native::Uniform>>,
    textures: Vec<Option<native::Uniform>>,
    texture_meta: Option<native::Uniform>,
}

fn compile(
    gpu: &super::ownership::Device,
    shader: &effect_plan::Shader<'_>,
    at: RecordLocation,
    padded: bool,
    masked: bool,
    full_target: bool,
    diagonal: bool,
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
        .saturating_add(u32::from(masked))
        > gpu.capabilities().max_texture_units
    {
        return Err(GpuError::Unsupported {
            at,
            record: "effect textures exceed the device capacity",
        });
    }
    let bytes = if diagonal {
        descriptor.diagonal_code(bytes)
    } else if full_target {
        descriptor.full_target_code(bytes)
    } else {
        descriptor.code(bytes, masked)
    }
    .ok_or(GpuError::InvalidRecord {
        at,
        record: "missing effect variant",
    })?;
    let code = super::super::effect_code(format, bytes, at)?;
    let program = programs::create_program(
        gpu,
        code,
        descriptor.output == reel_ui::stage::effect::EffectType::Float || masked,
        padded,
        !full_target,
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
        coverage: program.uniform("reel_composite_mask"),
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
        effect_plan::Source::sampled(source, source.size, source.view.size())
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
        let coverage = terminal
            .and_then(|output| output.coverage)
            .map(|(mask, _)| mask);
        let shader = effect_plan::shader(drawing, effect, at)?;
        let effect_plan::Shader {
            lease, descriptor, ..
        } = shader;
        let output = if let Some(output) = terminal {
            output.target.clone()
        } else {
            self.target_for(size, false)?
        };
        let Some(context) = pass.context(size, false, |target| target.view.size()) else {
            return Ok(output);
        };
        if scissor.empty() {
            return Ok(output);
        }
        if let Some(mask) = coverage {
            self.ensure_sampled(&mask.view)?;
        }
        if descriptor.source_sampler {
            self.ensure_sampled(&source.pixels.expect("sampled effect source").view)?;
        }
        let (padded, overwrite) = pass.writes(descriptor, size, output.view.size(), scissor);
        // Inspect the final uploaded mapping, including storage padding.
        // The offline variant hoists only a proved invariant source axis; output
        // transforms and the author's sampling/accumulation order stay intact.
        let diagonal = overwrite.is_none()
            && !padded
            && coverage.is_none()
            && descriptor.diagonal_offset.is_some()
            && context[2][1] == 0.0
            && context[3][0] == 0.0
            && context[2..4]
                .iter()
                .all(|row| row[..3].iter().all(|v| v.is_finite()));
        let cache = &mut self.effect_cache.0[if overwrite.is_some() {
            4
        } else if diagonal {
            5
        } else {
            usize::from(padded) + 2 * usize::from(coverage.is_some())
        }];
        let compiled = if let Some(compiled) = cache.get(descriptor.shader_key, lease) {
            compiled
        } else {
            let compiled = compile(
                self.gpu,
                &shader,
                at,
                padded,
                coverage.is_some(),
                overwrite.is_some(),
                diagonal,
            )?;
            cache.insert(descriptor.shader_key, lease, compiled.clone());
            compiled
        };
        self.initialize_target(&output, overwrite)?;
        self.effects.push(compiled.clone());
        let image_capacity = effect.images.len()
            + usize::from(descriptor.source_sampler)
            + usize::from(coverage.is_some());
        let metadata_capacity = effect.images.len() * 2;
        let value_capacity =
            effect.values.len() + 3 + effect.images.len() + usize::from(coverage.is_some());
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
        if let Some(mask) = coverage {
            let unit = images.len() as i32;
            images.push(&mask.view);
            values.extend(
                compiled
                    .coverage
                    .as_ref()
                    .map(|u| native::UniformValue::Int(u, unit)),
            );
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
        let mut index_count = 0;
        let mesh = if padded {
            let geometry =
                effect_plan::implicit_mesh::geometry(&context).ok_or(GpuError::InvalidSize)?;
            let mut mesh = crate::common::mesh::Mesh::new();
            mesh.indexed_triangles(geometry.vertices(), geometry.indices().iter().copied())?;
            index_count = geometry.indices().len() as u32;
            let batch = crate::common::draw_batch::Batch::new(mesh, ())?;
            let storage = super::geometry::upload_batch(self.geometry_cache, self.gpu, &batch)?;
            self.buffers.push(storage);
            Some(&self.buffers.last().unwrap().storage)
        } else {
            None
        };
        let _draw = reel_core::profile::Scope::new(reel_core::profile::Phase::Draw);
        self.gpu.draw(native::Draw {
            target: native::Target::Framebuffer(&output.framebuffer),
            size,
            program: &compiled.program,
            vertices: mesh.map_or(&self.programs.vertices, |mesh| &mesh.vertices),
            instances: None,
            indices: Some(mesh.map_or(&self.programs.indices, |mesh| &mesh.indices)),
            range: 0..if padded { index_count } else { 6 },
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
        if self.state.scissor.empty() {
            return Ok(output);
        }
        self.ensure_sampled(&low.view)?;
        let coverage = terminal.as_ref().and_then(|t| t.coverage);
        let mask = coverage.map_or(low, |(mask, _)| mask);
        if coverage.is_some() {
            self.ensure_sampled(&mask.view)?;
        }
        self.initialize_target(&output, None)?;
        let shader = &self.programs.effect_resample;
        let (uv, bounds) = effect_resolution::uv(low.size, low.view.size());
        let mut values = programs::Values::new();
        values.extend(shader.int("u_source", 0));
        values.extend(shader.int("u_mask", 1));
        values.extend(shader.vec4("u_source_uv", uv));
        values.extend(shader.vec4("u_backdrop_uv", bounds));
        values.extend(shader.vec4("u_mask_uv", mask.frame_uv(self.state.size)));
        values.extend(shader.vec4(
            "u_params",
            [
                terminal.as_ref().map_or(1., |t| t.opacity),
                f32::from(coverage.is_some()),
                f32::from(coverage.is_some_and(|(_, nested)| nested)),
                0.,
            ],
        ));
        self.programs.quad(
            self.gpu,
            programs::Quad {
                target: native::Target::Framebuffer(&output.framebuffer),
                size: self.state.size,
                shader,
                textures: &[&low.view, &mask.view],
                values: &values,
                blend: if terminal.is_some() {
                    native::Blend::Premultiplied
                } else {
                    native::Blend::Replace
                },
                scissor: self.native_scissor(),
            },
        )?;
        Ok(output)
    }
}
