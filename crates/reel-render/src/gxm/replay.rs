use super::*;
use super::{programs::Values, resources::Target};
use crate::common::{
    renderer::{Budgets, Reservation, reserve},
    replay::{
        self, ChildOutput, DeferredPaint, GroupEffects, GroupPaint, GroupStep,
        schedule::ParentReplay,
    },
    scissor::Scissor,
    scopes::{Kind, push_stack},
};
use reel_ui::{
    frame::{FrameDrawing, FrameOp, RecordLocation, SceneTransition},
    imaging::{Composite, MaskMode},
    kurbo::Affine,
};
pub(super) const EFFECT_QUALITY: [u32; 2] = [0, 1];

#[derive(Clone, Copy)]
pub(super) enum CompositeOperation {
    SourceOver,
    AlphaMask,
    LuminanceMask,
    Transition(f32),
    MaskedTransition(f32),
}
struct Composition<'a> {
    source: &'a Target,
    mask: &'a Target,
    backdrop: &'a Target,
    backdrop_origin: [i32; 2],
    alpha: f32,
    invert: f32,
    operation: CompositeOperation,
    blend: u32,
    expression: Option<&'a Target>,
    source_origin: [i32; 2],
}
pub(super) struct Context<'a> {
    pub capture: bool,
    pub gpu: &'a super::ownership::Device,
    pub programs: &'a programs::Programs,
    pub limits: crate::common::GpuLimits,
    pub size: [u32; 2],
    pub budgets: &'a Budgets,
    pub budget_scope: Budgets,
    pub tickets: Vec<Reservation>,
    pub failed_native: Vec<super::ownership::NativeTicket>,
    pub images: HashMap<ResourceHandle, Rc<Image>>,
    pub image_cache: &'a mut Images,
    pub glyph_cache: &'a mut draw::GlyphCache,
    pub glyphs: Vec<Rc<draw::Glyph>>,
    pub glyph_uploads: crate::common::glyph_upload::Batch<Rc<draw::Glyph>>,
    pub glyph_plan: crate::common::glyph_plan::Plan,
    pub offscreen: crate::common::offscreen::Plan,
    pub effect_cache: &'a mut super::effect::Cache,
    pub mask_cache: &'a mut crate::common::mask::split::Cache,
    pub effects: Vec<Rc<super::effect::Compiled>>,
    pub effect_results: &'a crate::common::effect_result::Cache<Target>,
    pub frame_effects: crate::common::effect_result::FrameEffects<Target>,
    pub feedback_cache: &'a crate::common::feedback::Cache<Target>,
    pub feedback_pending: Vec<crate::common::feedback::Pending<Target>>,
    pub feedback_provenance: crate::common::feedback::CaptureProvenance,
    pub feedback_inputs: Vec<Target>,
    effect_inputs: Vec<(crate::common::effect_result::Token, Target)>,
    pub effect_replacements: super::targets::Replacements,
    pub macrotile_outputs: Vec<(usize, Target)>,
    macrotile_sources: Vec<macrotile::Source>,
    pub planned_targets: Option<crate::common::target_plan::Requirements>,
    pub preparing_targets: bool,
    pub staged_targets: Vec<Target>,
    pub target_cache: &'a mut super::target_cache::Cache,
    pub coverage_target_cache: &'a mut super::target_cache::Cache,
    pub retained_cache: &'a crate::common::retained::Cache<Target, u8>,
    pub selection: std::sync::Arc<crate::common::retained::Plan>,
    pub retained_inputs: Vec<Target>,
    pub warm: Option<usize>,
    pub warmed: bool,
    pub warmed_capture_excluded: bool,
    pub targets: Vec<Target>,
    pub available_targets: Vec<Target>,
    pub target_writes: crate::common::target_writes::TargetWrites,
    pub target_storage: native::TargetStorage,
    pub geometry_cache: &'a mut super::geometry::Cache,
    pub buffers: Vec<super::geometry::Storage>,
    pub paint_batch: Option<draw::PaintBatch>,
    pub instance_batch: Option<draw::InstanceBatch>,
    pub scissor: Scissor,
    pub mesh_clip: Option<crate::common::mesh::RectClip>,
    pub at: Option<RecordLocation>,
}
pub(super) struct Work {
    pub stream_started: bool,
    _tickets: Vec<Reservation>,
    _failed_native: Vec<super::ownership::NativeTicket>,
    _images: HashMap<ResourceHandle, Rc<Image>>,
    _glyphs: Vec<Rc<draw::Glyph>>,
    _effects: Vec<Rc<super::effect::Compiled>>,
    effect_pending: std::cell::RefCell<Vec<crate::common::effect_result::Pending<Target>>>,
    feedback_pending: std::cell::RefCell<Vec<crate::common::feedback::Pending<Target>>>,
    _feedback_inputs: Vec<Target>,
    _effect_pins: Vec<Target>,
    _effect_inputs: Vec<(crate::common::effect_result::Token, Target)>,
    _targets: Vec<Target>,
    _retained_inputs: Vec<Target>,
    buffers: std::cell::RefCell<Vec<super::geometry::Storage>>,
}
pub(super) struct Prepared {
    pub output: Target,
    pub retained: Option<usize>,
    pub retained_capture_excluded: bool,
    _work: Work,
    pub(super) readback: Option<crate::common::resources::ReadbackLease>,
}
impl Prepared {
    pub fn images(&self) -> &HashMap<ResourceHandle, Rc<Image>> {
        &self._work._images
    }
    pub fn take_effect_pending(&self) -> Vec<crate::common::effect_result::Pending<Target>> {
        std::mem::take(&mut *self._work.effect_pending.borrow_mut())
    }
    pub fn validate_feedback(
        &self,
        cache: &crate::common::feedback::Cache<Target>,
    ) -> Result<(), GpuError> {
        cache.validate(&self._work.feedback_pending.borrow())
    }
    pub fn take_feedback_pending(&self) -> Vec<crate::common::feedback::Pending<Target>> {
        std::mem::take(&mut *self._work.feedback_pending.borrow_mut())
    }
    pub fn targets(&self) -> &[Target] {
        &self._work._targets
    }
    pub fn recycle_geometry(&self, cache: &mut super::geometry::Cache) {
        for storage in self._work.buffers.borrow_mut().drain(..) {
            cache.put(storage);
        }
    }
}
pub(super) struct Caches<'a> {
    pub images: &'a mut Images,
    pub glyphs: &'a mut draw::GlyphCache,
    pub effects: &'a mut super::effect::Cache,
    pub effect_results: &'a crate::common::effect_result::Cache<Target>,
    pub effect_results_enabled: bool,
    pub feedback: &'a crate::common::feedback::Cache<Target>,
    pub masks: &'a mut crate::common::mask::split::Cache,
    pub targets: &'a mut super::target_cache::Cache,
    pub coverage_targets: &'a mut super::target_cache::Cache,
    pub geometry: &'a mut super::geometry::Cache,
    pub retained: &'a crate::common::retained::Cache<Target, u8>,
}

#[path = "replay/prepare.rs"]
mod prepare;
#[path = "replay/stream.rs"]
mod stream;
pub(super) use prepare::prepare;

type DeferredComposite<'a> = replay::DeferredComposite<'a, Target>;
type Stream<'a> = replay::Stream<'a, Target>;
impl Context<'_> {
    pub(super) fn stream(
        &mut self,
        frame: &FrameDrawing,
        transform: Affine,
    ) -> Result<Target, GpuError> {
        let source = replay::StreamSource::drawing(frame, transform, Scissor::full(self.size), 0);
        let mut first = self.start_stream(source, true)?;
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
                        return Err(GpuError::Readback(
                            "capture exclusion inside feedback".into(),
                        ));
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
                    self.ensure_sampled(&finished.view)?;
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
            self.at = Some(at);
            let transform = current.transform;
            self.scissor = current.scopes.last().scissor;
            self.mesh_clip = current.scopes.last().mesh_clip;
            match &command.op {
                FrameOp::PushContext(_) | FrameOp::PopContext => (),
                FrameOp::PushClip(clip) => {
                    let scope =
                        current.clip_scope(clip, self.size, 1, self.capture, |isolated| {
                            if isolated {
                                self.target().map(Some)
                            } else {
                                Ok(Some(current.scopes.last().target().clone()))
                            }
                        })?;
                    current
                        .scopes
                        .push(Kind::Clip, at, scope, |bytes| self.transient(bytes))?;
                }
                FrameOp::PushGroup(group) => {
                    let source_push = current.cursor.next - 1;
                    let batch = match current.replay_group(group, 1, self.capture, at, self)? {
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
                            #[cfg(feature = "profiling")]
                            item.source.trace_event(
                                crate::profiling::TraceKind::SourceReuse,
                                "same-frame-source",
                            );
                            self.defer_composite(current, item, last, false)?;
                            continue;
                        }
                        GroupStep::Enter(batch) => batch.copied(),
                    };
                    let parent = current.source_parent(group, self.size);
                    let max_dimension = self.gpu.capabilities().max_texture_size;
                    let mut scope = current.group_scope(
                        group,
                        &parent,
                        batch.as_ref(),
                        self.glyph_plan.group_ink(group),
                        max_dimension,
                    );
                    let mut source_initialize = None;
                    let writer = current.group_source(
                        &mut scope,
                        &parent,
                        &self.offscreen,
                        max_dimension,
                        self.capture,
                        |drawing, output, size| {
                            let demand = crate::common::effect_plan::roi::source_demand(
                                drawing,
                                group,
                                parent.effect_transform,
                                parent.size,
                                output,
                                size,
                                self.offscreen.storage_size(size),
                            );
                            demand.map_or(Scissor::full(size), |demand| {
                                source_initialize = Some(demand.initialize);
                                demand.draw
                            })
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
                    let macrotile_source = if scope.effect_input.is_none()
                        && group.feedback.is_none()
                        && scope.isolated
                        && scope.source_view.is_none()
                        && batch.is_none_or(|entry| entry.view.is_none())
                    {
                        self.macrotile_source(current)?
                    } else {
                        None
                    };
                    let mut source_target = if scope.effect_input.is_some() {
                        selected_input
                    } else {
                        Some(if writer.deferred {
                            current.scopes.last().target().clone()
                        } else if let Some(crop) = writer.crop {
                            self.cropped_target(crop)?
                        } else if let Some(source) = macrotile_source {
                            source
                        } else if scope.forward_source {
                            current.scopes.last().target().clone()
                        } else if batch.is_some_and(|entry| entry.shared && !entry.first) {
                            current
                                .deferred
                                .last()
                                .expect("active source atlas")
                                .source
                                .clone()
                        } else if scope.isolated {
                            self.target()?
                        } else {
                            current.scopes.last().target().clone()
                        })
                    };
                    if scope.effect_input.is_none()
                        && scope.isolated
                        && batch.is_none()
                        && scope.source_view.is_none()
                        && writer.crop.is_none()
                        && !writer.deferred
                        && let Some(initialize) = source_initialize
                        && let Some(target) = &mut source_target
                    {
                        self.restrict_source_initialization(target, initialize, current)?;
                    }
                    scope.feedback_checkpoint = self.feedback_provenance.checkpoint();
                    scope.mesh_clip = self.mesh_clip;
                    scope.target = source_target;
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
                        samples: 1,
                        capture: self.capture,
                        reuse_commands: !self.capture
                            && current.cursor.drawing.transitions().is_empty()
                            && current.cursor.drawing.capture_exclusions().is_empty(),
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
                        let coverage = self.clip_target(group.group, group.delayed.is_some())?;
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
                    } else if let Some(last) = group.scheduled {
                        current.defer_output(
                            &group,
                            output.source,
                            DeferredPaint::Full {
                                composite: group.composite,
                                invert: group.invert,
                            },
                            self.scissor,
                            last,
                            self,
                        )?;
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
    pub fn transient(&mut self, bytes: u64) -> Result<(), GpuError> {
        self.tickets.push(reserve(
            &self.budgets.transient,
            &self.budget_scope.transient,
            bytes,
            self.limits.transient_bytes,
            "transient",
        )?);
        Ok(())
    }
    pub fn composite_supported(
        &self,
        composite: Composite,
        at: RecordLocation,
    ) -> Result<(), GpuError> {
        if composite.blend != Composite::default().blend {
            Err(GpuError::Unsupported {
                at,
                record: "blend mode",
            })
        } else {
            Ok(())
        }
    }
    pub fn native_scissor(&self) -> Option<[u32; 4]> {
        Some([
            self.scissor.x,
            self.scissor.y,
            self.scissor.width,
            self.scissor.height,
        ])
    }
}
pub(super) use crate::common::blend::code as blend_code;

#[path = "replay/composition.rs"]
mod composition;
#[path = "replay/schedule.rs"]
mod schedule;
#[path = "replay/source_free.rs"]
mod source_free;

#[path = "replay/effect_cache.rs"]
mod effect_cache;
#[path = "replay/effect_inputs.rs"]
mod effect_inputs;
#[path = "replay/feedback.rs"]
mod feedback;
#[path = "replay/macrotile.rs"]
mod macrotile;
#[path = "replay/source_initialization.rs"]
mod source_initialization;
