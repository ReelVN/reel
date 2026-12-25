//! Prepared asset programs and shared effect execution.
use super::{GpuError, native, programs, replay::Context, resources::Target};
use crate::common::{
    effect_cache, effect_plan, effect_resolution,
    replay::{EffectOutput, EffectPass, GroupEffects},
    scissor::Scissor,
};
use reel_core::budget::BudgetPool;
use reel_ui::{
    frame::{FrameDrawing, FrameEffect, RecordLocation},
    kurbo::Affine,
};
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
    _storage: super::ownership::NativeTicket,
}

#[expect(
    clippy::too_many_arguments,
    reason = "one prepared fragment and its fixed execution variant"
)]
fn compile(
    gpu: &super::ownership::Device,
    shader: &effect_plan::Shader<'_>,
    budget: &BudgetPool,
    limit: u64,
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
    let storage = effect_cache::reserve(
        budget,
        size_of::<Compiled>()
            + 2 * size_of::<usize>()
            + (count + descriptor.textures as usize) * size_of::<Option<native::Uniform>>(),
        limit,
    )?;
    let storage = gpu.ticket(storage);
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
        _storage: storage,
    }))
}

impl Context<'_> {
    pub(super) fn effect_quality(&self) -> Option<[u32; 2]> {
        self.frame_effects
            .enabled()
            .then_some(super::replay::EFFECT_QUALITY)
    }
}

impl GroupEffects for Context<'_> {
    fn effect(
        &mut self,
        drawing: &FrameDrawing,
        effect: &FrameEffect,
        transform: Affine,
        source: &Target,
        source_commands: Option<crate::common::effect_result::SourceCommands>,
        at: RecordLocation,
    ) -> Result<Target, GpuError> {
        use crate::common::replay::effect_source;
        self.flush_draws()?;
        let view = effect_plan::Source::sampled(source, source.size, source.view.size());
        let pass = effect_source::Materialized {
            drawing,
            effect,
            transform,
            at,
            commands: source_commands,
            token: source.effect_token(),
            crop: source.source_crop,
        };
        let probe = pass.probe(
            &view,
            self.state.size,
            self.state.scissor,
            &self.offscreen,
            self.effect_quality(),
        )?;
        #[cfg(feature = "profiling")]
        if probe.is_none() && !self.capture && !self.state.scissor.empty() {
            let mut cache_misses = [0; crate::profiling::CACHE_MISS_LABELS.len()];
            cache_misses[12] = 1;
            crate::profiling::record_effect(crate::profiling::EffectSample {
                definition: effect.definition,
                variant: 3,
                cache_misses,
                ..Default::default()
            });
        }
        if let Some(probe) = &probe
            && let Some(hit) = self.cached_effect(probe)?
        {
            #[cfg(feature = "profiling")]
            effect_source::record_hit(effect, false);
            return Ok(hit);
        }
        let output = self.draw_effect(EffectPass {
            drawing,
            effect,
            transform,
            source: view.cropped(source.source_crop),
            output: EffectOutput::Color(pass.output_crop(&self.offscreen)),
            at,
        })?;
        let Some(probe) = probe else {
            return Ok(output);
        };
        let early_reusable = pass.early_reusable();
        let bytes = if output.macrotile_extent().is_some()
            || self
                .frame_effects
                .holds(|held| held.same_allocation(&output))
        {
            // All cells of this atlas were admitted together as scratch;
            // pinning one never makes another cell reusable this frame.
            0
        } else {
            output.view.allocated_bytes() as u64
        };
        let Some(candidate) = self.effect_results.prepare(probe, &self.budgets.transient) else {
            return Ok(output);
        };
        let output = output.with_effect_content(candidate.token);
        // Retaining an ordinary output removes a writable scratch slot. Atlas
        // cells were admitted together and never need individual replacements.
        let retain =
            candidate.retain && output.effect_cache_allowed && self.frame_effects.can_retain(bytes);
        let replacement = (retain && bytes != 0)
            .then(|| self.effect_replacement(&output))
            .flatten();
        let reserve = self.budgets.transient_reservations(
            &self.budget_scope,
            self.limits.transient_bytes,
            &mut self.tickets,
        );
        if !retain || bytes != 0 && replacement.is_none() {
            let tail = early_reusable
                && output.effect_cache_allowed
                && output
                    .source_crop
                    .is_none_or(|crop| crop.original_coordinates())
                && output.macrotile_extent().is_none();
            let pending = if retain && bytes != 0 {
                candidate.observe_for_target(output.view.size())
            } else {
                candidate.observe()
            };
            self.frame_effects.observe(
                pending,
                tail.then_some((output.slot, &output)),
                &mut self.target_writes,
                reserve,
            );
            return Ok(output);
        }
        let Some(pinned) = output.pin_effect(candidate.token, &self.budgets.transient) else {
            return Ok(output);
        };
        if !self
            .frame_effects
            .retain(candidate, early_reusable, &pinned, bytes, reserve)
        {
            return Ok(output);
        }
        if let Some(replacement) = replacement {
            self.adopt_effect_replacement(replacement);
        }
        Ok(pinned)
    }

    fn effect_source(source: &Target) -> effect_plan::Source<'_, Target> {
        effect_plan::Source::sampled(source, source.size, source.view.size())
            .cropped(source.source_crop)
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
        } else if let Some(output) = (effect.resolution_scale == 1.)
            .then(|| self.macrotile_output(effect))
            .flatten()
        {
            output
        } else if let EffectOutput::Color(Some(crop)) = &pass.output {
            self.cropped_target(*crop)?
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
        // Inspect the final uploaded mapping, including crop and storage padding.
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
        let compiled = if let Some(compiled) = cache.get(
            descriptor.shader_key,
            lease,
            &self.budgets.resources,
            self.limits.resource_bytes,
        )? {
            compiled
        } else {
            let compiled = compile(
                self.gpu,
                &shader,
                &self.budgets.resources,
                self.limits.resource_bytes,
                at,
                padded,
                coverage.is_some(),
                overwrite.is_some(),
                diagonal,
            )?;
            cache.insert(
                descriptor.shader_key,
                lease,
                compiled.clone(),
                &self.budgets.resources,
                self.limits.resource_bytes,
            )?;
            compiled
        };
        self.initialize_target(&output, overwrite)?;
        let mut held = std::mem::take(&mut self.effects);
        let retained = crate::common::scopes::push_stack(&mut held, compiled.clone(), |bytes| {
            self.transient(bytes)
        });
        self.effects = held;
        retained?;
        let image_capacity = effect.images.len()
            + usize::from(descriptor.source_sampler)
            + usize::from(coverage.is_some());
        let metadata_capacity = effect.images.len() * 2;
        let value_capacity =
            effect.values.len() + 3 + effect.images.len() + usize::from(coverage.is_some());
        self.transient(
            (image_capacity * size_of::<&native::Texture>()
                + metadata_capacity * size_of::<[f32; 4]>()
                + value_capacity * size_of::<native::UniformValue<'_>>()) as u64,
        )?;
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
            images.push(&image.texture);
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
            let mut mesh = crate::common::mesh::Mesh::new(self.mesh_allocation());
            mesh.indexed_triangles(geometry.vertices(), geometry.indices().iter().copied())?;
            index_count = geometry.indices().len() as u32;
            let batch = crate::common::draw_batch::Batch::new(mesh, ())?;
            let (storage, local, metadata) = super::geometry::upload_batch(
                self.geometry_cache,
                self.gpu,
                self.budgets,
                &self.budget_scope,
                self.limits,
                &batch,
            )?;
            self.tickets.push(crate::common::renderer::Reservation {
                _shared: None,
                _local: local,
            });
            if let Some(local) = metadata {
                self.tickets.push(crate::common::renderer::Reservation {
                    _shared: None,
                    _local: local,
                });
            }
            let mut held = std::mem::take(&mut self.buffers);
            let result = crate::common::scopes::push_stack(&mut held, storage, |bytes| {
                self.tickets.push(crate::common::renderer::reserve(
                    &self.budgets.transient,
                    &self.budget_scope.transient,
                    bytes,
                    self.limits.transient_bytes,
                    "effect mesh metadata",
                )?);
                Ok(())
            });
            self.buffers = held;
            result?;
            Some(&self.buffers.last().unwrap().storage)
        } else {
            None
        };
        #[cfg(feature = "profiling")]
        let serial = crate::profiling::serial_effect_timing();
        #[cfg(feature = "profiling")]
        let trace_data = {
            use crate::profiling::{KNOWN_LOGICAL, KNOWN_SCISSOR, KNOWN_SOURCE_EXTENT};
            let mut data = output.trace_data();
            data.definition = effect.definition;
            data.owner = at.owner.to_raw();
            data.logical = size;
            let mut region = scissor.intersect(Scissor::full(output.view.size()));
            if output.macrotile_extent().is_none()
                && data.known & crate::profiling::KNOWN_WRITE_REGION != 0
            {
                let [x, y, width, height] = data.write_region;
                region = region.intersect(Scissor {
                    x,
                    y,
                    width,
                    height,
                });
            }
            data.scissor = [region.x, region.y, region.width, region.height];
            data.known |= KNOWN_LOGICAL | KNOWN_SCISSOR;
            data.count = 1;
            data.texture_bindings = images.len() as u32;
            data.known |= crate::profiling::KNOWN_TEXTURE_BINDINGS;
            if let Some(source) = source.pixels.filter(|_| descriptor.source_sampler) {
                data.source_target = source.trace_id();
                data.source_view_id = source.trace_view_id();
                data.source_lease_id = source.trace_lease_id();
                data.source_extent = source.view.size();
                data.known |= KNOWN_SOURCE_EXTENT;
            }
            data
        };
        #[cfg(feature = "profiling")]
        let trace = crate::profiling::TracePass::begin(
            if diagonal {
                "effect-diagonal"
            } else {
                "effect"
            },
            trace_data,
        );
        #[cfg(feature = "profiling")]
        let serial_prior_drain_us = if serial {
            let start = std::time::Instant::now();
            self.gpu.finish_observed("serial-effect-drain-before")?;
            start.elapsed().as_micros() as u64
        } else {
            0
        };
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::EffectComposite);
        let _draw = reel_core::profile::Scope::new(reel_core::profile::Phase::Draw);
        #[cfg(feature = "profiling")]
        let submit_start = std::time::Instant::now();
        let result = self.gpu.draw(native::Draw {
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
        });
        if let Err(error) = result {
            #[cfg(feature = "profiling")]
            if let Some(trace) = trace {
                trace.finish(crate::profiling::TraceStatus::Error, trace_data);
            }
            return Err(error.into());
        }
        #[cfg(feature = "profiling")]
        {
            let submit_wall_us = submit_start.elapsed().as_micros() as u64;
            let serial_completion_drain_us = if serial {
                let start = std::time::Instant::now();
                self.gpu.finish_observed("serial-effect-drain-after")?;
                start.elapsed().as_micros() as u64
            } else {
                0
            };
            use crate::profiling::{EffectSample, area, record_effect};
            record_effect(EffectSample {
                definition: effect.definition,
                variant: if overwrite.is_some() {
                    2
                } else if diagonal {
                    4
                } else {
                    u8::from(coverage.is_some())
                },
                draws: 1,
                source_pixels: if descriptor.source_sampler {
                    area(source.size)
                } else {
                    0
                },
                crop_source_draws: u64::from(source.crop.is_some()),
                crop_source_original_storage_pixels: source
                    .crop
                    .map_or(0, |crop| area(crop.canonical_storage())),
                crop_source_storage_pixels: source.crop.map_or(0, |_| area(source.storage_size)),
                source_storage_pixels: if descriptor.source_sampler {
                    area(source.storage_size)
                } else {
                    0
                },
                output_pixels: area(size),
                output_storage_pixels: area(output.view.size()),
                scissor_pixels: area([scissor.width, scissor.height]),
                sampler_bindings: images.len() as u64,
                submit_wall_us,
                serial_draws: u64::from(serial),
                serial_prior_drain_us,
                serial_completion_drain_us,
                serial_max_completion_drain_us: serial_completion_drain_us,
                max_source: if descriptor.source_sampler {
                    source.storage_size
                } else {
                    [0; 2]
                },
                max_output: output.view.size(),
                largest_owner: at.owner.to_raw(),
                ..Default::default()
            });
        }
        #[cfg(feature = "profiling")]
        if let Some(trace) = trace {
            trace.finish(crate::profiling::TraceStatus::Ok, trace_data);
        }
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
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::SourceComposite);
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
