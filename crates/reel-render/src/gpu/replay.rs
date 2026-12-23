mod effect_cache;
mod effect_inputs;
mod feedback;
mod stream;
mod targets;
use super::{
    Gpu, GpuError, Quality,
    pipeline::{CompositeOperation, Pipelines},
    renderer::{Budgets, Reservation, reserve},
    resources,
    scopes::{Kind, push_stack},
    targets::{Scissor, Target, target_bytes},
};
use crate::common::replay::{
    self, ChildOutput, DeferredPaint, GroupEffects, GroupPaint, GroupStep, schedule::ParentReplay,
};
use reel_ui::frame::{FrameDrawing, FrameOp, RecordLocation, SceneTransition};
use reel_ui::{
    imaging::{Composite, MaskMode},
    kurbo::Affine,
};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
mod backdrop;
mod composition;
mod schedule;
mod source_free;
pub(super) struct Context<'a> {
    pub(super) capture: bool,
    pub(super) gpu: &'a Gpu,
    pub(super) encoder: wgpu::CommandEncoder,
    pub(super) pipelines: Arc<Pipelines>,
    pub(super) quality: Quality,
    pub(super) size: [u32; 2],
    pub(super) budgets: &'a Budgets,
    pub(super) budget_scope: Budgets,
    pub(super) tickets: Vec<Reservation>,
    pub(super) images: HashMap<reel_ui::resources::ResourceHandle, Arc<resources::Image>>,
    pub(super) image_cache: &'a super::image_cache::ImageCache,
    pub(super) glyph_cache: &'a super::glyph_cache::GlyphCache,
    pub(super) glyphs: super::glyph_cache::FrameGlyphs,
    pub(super) glyph_plan: crate::common::glyph_plan::Plan,
    pub(super) offscreen: crate::common::offscreen::Plan,
    pub(super) effects: Vec<Arc<super::effect::Compiled>>,
    pub(super) effect_results: &'a crate::common::effect_result::Cache<Target>,
    pub(super) frame_effects: crate::common::effect_result::FrameEffects<Target>,
    pub(super) feedback: &'a crate::common::feedback::Cache<Target>,
    pub(super) feedback_pending: Vec<crate::common::feedback::Pending<Target>>,
    pub(super) feedback_provenance: crate::common::feedback::CaptureProvenance,
    pub(super) effect_inputs: Vec<(crate::common::effect_result::Token, Target)>,
    pub(super) effect_uniform_cache: &'a super::effect_uniform::Cache,
    pub(super) effect_uniform_slots: Vec<super::effect_uniform::Storage>,
    pub(super) white: Option<Arc<resources::WhiteTexture>>,
    pub(super) white_cache: &'a Mutex<Option<Arc<resources::WhiteTexture>>>,
    pub(super) target_cache: &'a super::target_cache::TargetCache,
    pub(super) coverage_target_cache: &'a super::target_cache::TargetCache,
    pub(super) coverage_quality: Option<Quality>,
    pub(super) coverage_pipeline: Option<Arc<wgpu::RenderPipeline>>,
    pub(super) retained_cache:
        &'a crate::common::retained::Cache<super::retained::TransitionOutput, Quality>,
    pub(super) selection: Arc<crate::common::retained::Plan>,
    pub(super) transition_reads: Vec<super::retained::TransitionRead>,
    pub(super) warm: Option<usize>,
    pub(super) warmed: bool,
    pub(super) warmed_capture_excluded: bool,
    pub(super) target_allocations: Vec<Arc<super::target_cache::Allocation>>,
    pub(super) available_targets: Vec<Target>,
    pub(super) target_writes: crate::common::target_writes::TargetWrites,
    pub(super) scissor: Scissor,
    pub(super) mesh_clip: Option<crate::common::mesh::RectClip>,
    pub(super) instance_batch: Option<super::draw::InstanceBatch>,
    #[cfg(test)]
    pub(super) sprite_instances_enabled: bool,
    pub(super) paint_batch: Option<super::draw::PaintBatch>,
    pub(super) geometry_policy: &'a super::geometry::UploadPolicy,
    pub(super) geometry_cache: &'a super::geometry::Cache,
    pub(super) geometry: Vec<super::geometry::Storage>,
}
type DeferredComposite<'a> = replay::DeferredComposite<'a, Target>;
type Stream<'a> = replay::Stream<'a, Target>;
impl Context<'_> {
    pub(super) fn stream(
        &mut self,
        frame: &FrameDrawing,
        transform: Affine,
        publish_feedback: bool,
    ) -> Result<Target, GpuError> {
        self.geometry_cache.begin_replay();
        let source = replay::StreamSource::drawing(frame, transform, Scissor::full(self.size), 0);
        let mut first = self.start_stream(source, publish_feedback)?;
        first.scheduled = !self.offscreen.is_empty();
        let mut streams = Vec::new();
        push_stack(&mut streams, first, |bytes| self.transient(bytes))?;
        loop {
            let current = streams.last_mut().expect("active replay stream");
            let command = match current.cursor.step(self.capture) {
                replay::Step::Command(command) => command,
                replay::Step::Excluded { command } => {
                    self.feedback_provenance.mark(command.is_none());
                    if Stream::inside_feedback(&streams) {
                        return Err(match command {
                            Some(at) => GpuError::Unsupported {
                                at,
                                record: "capture exclusion inside feedback",
                            },
                            None => GpuError::Readback("capture exclusion inside feedback".into()),
                        });
                    }
                    continue;
                }
                replay::Step::Transition(definition) => {
                    let child = self.begin_transition(current, definition)?;
                    push_stack(&mut streams, child, |bytes| self.transient(bytes))?;
                    continue;
                }
                replay::Step::End => {
                    self.flush_draws()?;
                    let stream = streams.pop().unwrap();
                    let (finished, capture_excluded) =
                        stream.finish(&mut self.feedback_provenance)?;
                    self.ensure_sampled(&finished.view);
                    let Some(parent) = streams.last() else {
                        return Ok(finished);
                    };
                    (self.size, self.scissor, self.mesh_clip) = parent.resumed_raster();
                    if let Some(warm) = Stream::resume_child(&mut streams, finished, self)? {
                        self.warmed = true;
                        self.warmed_capture_excluded = capture_excluded;
                        return Ok(warm);
                    }
                    continue;
                }
            };
            let at = command.origin.at;
            let transform = current.transform;
            self.scissor = current.scopes.last().scissor;
            self.mesh_clip = current.scopes.last().mesh_clip;
            match &command.op {
                FrameOp::PushContext(_) | FrameOp::PopContext => (),
                FrameOp::PushClip(clip) => {
                    let scope = current.clip_scope(
                        clip,
                        self.size,
                        self.quality.samples,
                        self.capture,
                        |isolated| {
                            if isolated {
                                self.target().map(Some)
                            } else {
                                Ok(current.scopes.last().target.clone())
                            }
                        },
                    )?;
                    current
                        .scopes
                        .push(Kind::Clip, at, scope, |bytes| self.transient(bytes))?;
                }
                FrameOp::PushGroup(group) => {
                    let source_push = current.cursor.next - 1;
                    let batch = match current.replay_group(
                        group,
                        self.quality.samples,
                        self.capture,
                        at,
                        self,
                    )? {
                        GroupStep::Skip(end) => {
                            current.cursor.next = end;
                            continue;
                        }
                        GroupStep::SourceFree(end) => {
                            self.source_free_group(current, group, at)?;
                            current.cursor.next = end;
                            continue;
                        }
                        GroupStep::Inline(fill) => {
                            self.scissor = self.scissor.intersect(fill.scissor);
                            let (draw, origin) = fill.materialize();
                            self.draw(
                                current.cursor.drawing,
                                current.scopes.last().target(),
                                &draw,
                                transform,
                                origin,
                            )?;
                            current.cursor.next += fill.consumed;
                            continue;
                        }
                        GroupStep::Reuse {
                            canonical,
                            end,
                            last,
                        } => {
                            let item = current.reuse_source(canonical, end);
                            self.defer_composite(current, item, last, false)?;
                            continue;
                        }
                        GroupStep::Enter(batch) => batch.copied(),
                    };
                    let parent = current.source_parent(group, self.size);
                    let max_dimension = self.gpu.device.limits().max_texture_dimension_2d;
                    let mut scope = current.group_scope(
                        group,
                        &parent,
                        batch.as_ref(),
                        self.glyph_plan.group_ink(group),
                        max_dimension,
                    );
                    let writer = current.group_source(
                        &mut scope,
                        &parent,
                        &self.offscreen,
                        max_dimension,
                        self.capture || self.quality.samples != 1,
                        |drawing, output, size| {
                            crate::common::effect_plan::roi::source_scissor(
                                drawing,
                                group,
                                parent.effect_transform,
                                parent.size,
                                output,
                                size,
                                self.offscreen.storage_size(size),
                            )
                        },
                    )?;
                    if scope.source_parent.is_some() {
                        self.flush_draws()?;
                        current.enter_source(&writer, &mut self.size, &mut self.mesh_clip);
                    }
                    let selected_input = current
                        .select_effect_input(&mut scope, &self.offscreen)
                        .map(|entry| self.effect_input(entry));
                    if self.cached_source(current, &mut scope, writer.crop)? {
                        continue;
                    }
                    scope.feedback_checkpoint = self.feedback_provenance.checkpoint();
                    scope.mesh_clip = self.mesh_clip;
                    scope.early_reusable |= scope.effect_input.is_some() && scope.forward_source;
                    scope.target = if scope.effect_input.is_some() {
                        selected_input
                    } else if writer.deferred {
                        current.scopes.last().target.clone()
                    } else if let Some(crop) = writer.crop {
                        Some(self.cropped_target(crop)?)
                    } else if scope.forward_source {
                        current.scopes.last().target.clone()
                    } else if batch.is_some_and(|entry| entry.shared && !entry.first) {
                        Some(
                            current
                                .deferred
                                .last()
                                .expect("active source atlas")
                                .source
                                .clone(),
                        )
                    } else if scope.isolated {
                        Some(self.target()?)
                    } else {
                        current.scopes.last().target.clone()
                    };
                    current.push_group(scope, source_push, at, |bytes| self.transient(bytes))?;
                }
                FrameOp::PopClip | FrameOp::PopGroup => {
                    let entry = current.pop_scope(command)?;
                    let mut group = entry.value;
                    if group.isolated {
                        self.flush_draws()?;
                    }
                    let source = current.local_source(&mut group, entry.at, self)?;
                    current.restore_parent(
                        &group,
                        &mut self.size,
                        &mut self.scissor,
                        &mut self.mesh_clip,
                    );
                    if !group.isolated {
                        continue;
                    }
                    let options = replay::EffectOptions {
                        source_size: source.size,
                        samples: self.quality.samples,
                        capture: self.capture,
                        reuse_commands: !self.capture,
                    };
                    let Some(mut output) = current.finish_source(
                        &group,
                        source,
                        options,
                        self.scissor,
                        entry.at,
                        self,
                    )?
                    else {
                        continue;
                    };
                    if let Some(view) = group.source_view {
                        if group.direct_mask_projection {
                            self.project_source(
                                current.scopes.last().target(),
                                &output.source,
                                view.parent_to_source,
                                group.composite.alpha,
                                entry.at,
                            )?;
                            self.recycle_target(output.source)?;
                            continue;
                        }
                        let projected = self.target()?;
                        self.project_source(
                            &projected,
                            &output.source,
                            view.parent_to_source,
                            1.,
                            entry.at,
                        )?;
                        self.recycle_target(output.source)?;
                        output.source = projected;
                    }
                    output.source = current.finish_feedback(
                        &mut group,
                        output.source,
                        entry.at,
                        self.capture,
                        self,
                        Self::apply_feedback,
                    )?;
                    if let Some(clip) = group.clip {
                        let single = self.offscreen.coverage_enabled()
                            && crate::common::target_plan::single_clip(
                                group.group,
                                group.delayed.is_some(),
                            );
                        let coverage = if single {
                            self.coverage_target()?
                        } else {
                            self.target()?
                        };
                        self.clip(&coverage, clip, current.transform, entry.at)?;
                        if group.delayed.is_some() {
                            self.scissor = self.scissor.intersect(group.scissor);
                        }
                        let Some(clipped) = current.finish_clip(&group, output, coverage, self)?
                        else {
                            continue;
                        };
                        output = clipped;
                    }
                    if let Some(mask) = group.mask {
                        let child_source =
                            current.begin_mask(mask, &group, output, self.scissor, at)?;
                        let child = self.start_stream(child_source, current.feedback_live)?;
                        push_stack(&mut streams, child, |bytes| self.transient(bytes))?;
                    } else {
                        self.combine_group(
                            current.scopes.last().target(),
                            &output.source,
                            None,
                            group.paint(),
                        )?;
                        self.recycle_target(output.source)?;
                    }
                }
                FrameOp::Draw(_) => current.replay_draw(self.capture, self)?,
                FrameOp::External(_) => {
                    return Err(GpuError::Unsupported {
                        at,
                        record: "external producer",
                    });
                }
            }
        }
    }
    pub(super) fn combine(
        &mut self,
        target: &Target,
        source: &wgpu::TextureView,
        mask: &wgpu::TextureView,
        alpha: f32,
        invert: f32,
        operation: CompositeOperation,
    ) -> Result<(), GpuError> {
        self.flush_draws()?;
        if self.scissor.empty() {
            return Ok(());
        }
        self.transient(super::pipeline::COMPOSITE_BYTES)?;
        self.ensure_sampled(source);
        if !matches!(operation, CompositeOperation::SourceOver) {
            self.ensure_sampled(mask);
        }
        self.pipelines.composite(
            self.gpu,
            &mut self.encoder,
            target,
            super::pipeline::CompositeInputs {
                source,
                mask,
                backdrop: source,
            },
            super::pipeline::CompositeParams {
                clear: self.target_writes.take(target.slot),
                scissor: self.scissor,
                opacity: alpha,
                invert,
                operation,
                blend: 0,
                source_origin: [0; 2],
                backdrop_origin: [0; 2],
            },
        );
        Ok(())
    }
    pub(super) fn transient(&mut self, bytes: u64) -> Result<(), GpuError> {
        self.tickets.push(reserve(
            &self.budgets.transient,
            &self.budget_scope.transient,
            bytes,
            self.gpu.limits.transient_bytes,
            "transient",
        )?);
        Ok(())
    }
}

pub(super) use crate::common::blend::code as blend_code;
