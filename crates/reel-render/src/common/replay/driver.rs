//! One walk over the drawing. Native encoders own device errors, render passes,
//! synchronization and the concrete lifetimes of render targets.
use super::*;
use crate::common::{
    feedback, offscreen,
    scopes::{InlineFill, Kind, push_stack},
};

pub(crate) struct State {
    pub size: [u32; 2],
    pub scissor: Scissor,
    pub mesh_clip: Option<RectClip>,
    pub at: Option<RecordLocation>,
    pub provenance: feedback::CaptureProvenance,
    pub warmed: Option<bool>,
}

impl State {
    pub fn new(size: [u32; 2]) -> Self {
        Self {
            size,
            scissor: Scissor::full(size),
            mesh_clip: None,
            at: None,
            provenance: Default::default(),
            warmed: None,
        }
    }
}

/// Operations at stream and group boundaries. Scheduled parent batches and
/// shader passes keep their existing, narrower encoding interfaces.
pub(crate) trait Replay<T> {
    fn state(&mut self) -> &mut State;
    fn start_stream<'a>(
        &mut self,
        source: StreamSource<'a>,
        live: bool,
    ) -> Result<Stream<'a, T>, GpuError>;
    fn begin_transition<'a>(
        &mut self,
        parent: &mut Stream<'a, T>,
        scene: &'a SceneTransition,
    ) -> Result<Stream<'a, T>, GpuError>;
    fn flush(&mut self) -> Result<(), GpuError>;
    fn sampled(&mut self, output: &T) -> Result<(), GpuError>;
    fn blank(&mut self) -> Result<T, GpuError>;
    fn inline(&mut self, current: &Stream<'_, T>, fill: &InlineFill<'_>) -> Result<(), GpuError>;
    fn ink(&self, group: &FrameGroup) -> InkBounds;
    fn open_source<'a>(
        &mut self,
        current: &mut Stream<'a, T>,
        scope: &mut Scope<'a, T>,
        writer: GroupSource,
        batch: Option<offscreen::Entry>,
        initialize: Option<Scissor>,
    ) -> Result<bool, GpuError>;
    fn project(
        &mut self,
        target: &T,
        source: &T,
        transform: Affine,
        alpha: f32,
        at: RecordLocation,
    ) -> Result<(), GpuError>;
    fn feedback(&mut self, pass: FeedbackPass<'_>, source: T) -> Result<T, GpuError>;
    fn coverage(
        &mut self,
        group: &Scope<'_, T>,
        clip: &Clip,
        transform: Affine,
        at: RecordLocation,
    ) -> Result<T, GpuError>;
    fn reuse_commands(&self, drawing: &FrameDrawing) -> bool;
}

#[derive(Clone, Copy)]
struct Options {
    samples: u32,
    capture: bool,
    max_dimension: u32,
}

impl<'a, T: Clone> Stream<'a, T> {
    pub(crate) fn run<B: Replay<T> + ChildOutput<Target = T> + GroupEffects>(
        backend: &mut B,
        frame: &'a FrameDrawing,
        transform: Affine,
        publish_feedback: bool,
        capture: bool,
        samples: u32,
        max_dimension: u32,
    ) -> Result<T, GpuError> {
        let options = Options {
            samples,
            capture,
            max_dimension,
        };
        let source =
            StreamSource::drawing(frame, transform, Scissor::full(backend.state().size), 0);
        let mut first = backend.start_stream(source, publish_feedback)?;
        first.scheduled = !backend.plan().is_empty();
        let mut streams = Vec::new();
        push_stack(&mut streams, first, |bytes| backend.transient(bytes))?;
        loop {
            let current = streams.last_mut().expect("active replay stream");
            let command = match current.cursor.step(capture) {
                Step::Command(command) => command,
                Step::Excluded { command } => {
                    backend.state().provenance.mark(command.is_none());
                    if Self::inside_feedback(&streams) {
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
                Step::Transition(scene) => {
                    let child = backend.begin_transition(current, scene)?;
                    push_stack(&mut streams, child, |bytes| backend.transient(bytes))?;
                    continue;
                }
                Step::End => {
                    backend.flush()?;
                    let stream = streams.pop().unwrap();
                    let (finished, excluded) = stream.finish(&mut backend.state().provenance)?;
                    backend.sampled(&finished)?;
                    let Some(parent) = streams.last() else {
                        return Ok(finished);
                    };
                    let state = backend.state();
                    (state.size, state.scissor, state.mesh_clip) = parent.resumed_raster();
                    if let Some(warm) = Self::resume_child(&mut streams, finished, backend)? {
                        backend.state().warmed = Some(excluded);
                        return Ok(warm);
                    }
                    continue;
                }
            };
            let at = command.origin.at;
            let state = backend.state();
            state.at = Some(at);
            state.scissor = current.scopes.last().scissor;
            state.mesh_clip = current.scopes.last().mesh_clip;
            match command.op {
                FrameOp::PushContext(_) | FrameOp::PopContext => (),
                FrameOp::PushClip(clip) => {
                    let scope =
                        current.clip_scope(clip, current.size, samples, capture, |isolated| {
                            if isolated {
                                backend.blank().map(Some)
                            } else {
                                Ok(current.scopes.last().target.clone())
                            }
                        })?;
                    current
                        .scopes
                        .push(Kind::Clip, at, scope, |bytes| backend.transient(bytes))?;
                }
                FrameOp::PushGroup(group) => current.open_group(backend, group, at, options)?,
                FrameOp::PopClip | FrameOp::PopGroup => {
                    if let Some(child) = current.close_scope(backend, command, options)? {
                        push_stack(&mut streams, child, |bytes| backend.transient(bytes))?;
                    }
                }
                FrameOp::Draw(_) => current.replay_draw(capture, backend)?,
            }
        }
    }

    fn open_group<B: Replay<T> + ChildOutput<Target = T> + GroupEffects>(
        &mut self,
        backend: &mut B,
        group: &'a FrameGroup,
        at: RecordLocation,
        options: Options,
    ) -> Result<(), GpuError> {
        let Options {
            samples,
            capture,
            max_dimension,
        } = options;
        let push = self.cursor.next - 1;
        let batch = match self.replay_group(group, samples, capture, at, backend)? {
            GroupStep::Skip(end) => {
                self.cursor.next = end;
                return Ok(());
            }
            GroupStep::SourceFree(end) => {
                backend.flush()?;
                let plan = source_free::prepare(
                    self,
                    group,
                    self.size,
                    backend.state().scissor,
                    max_dimension,
                    samples,
                    at,
                )?;
                let scissor = std::mem::replace(&mut backend.state().scissor, plan.scissor);
                plan.draw(self, group.composite, at, backend)?;
                backend.state().scissor = scissor;
                self.cursor.next = end;
                return Ok(());
            }
            GroupStep::Inline(fill) => {
                let state = backend.state();
                state.scissor = state.scissor.intersect(fill.scissor);
                backend.inline(self, &fill)?;
                self.cursor.next += fill.consumed;
                return Ok(());
            }
            GroupStep::Reuse {
                canonical,
                end,
                last,
            } => {
                let item = self.reuse_source(canonical, end);
                return backend.defer_composite(self, item, last, false);
            }
            GroupStep::Enter(batch) => batch.copied(),
        };
        let parent = self.source_parent(group, self.size);
        let mut scope = self.group_scope(
            group,
            &parent,
            batch.as_ref(),
            backend.ink(group),
            max_dimension,
        );
        let mut initialize = None;
        let writer = self.group_source(
            &mut scope,
            &parent,
            backend.plan(),
            max_dimension,
            capture || samples != 1,
            |drawing, output, size| {
                crate::common::effect_plan::roi::source_demand(
                    drawing,
                    group,
                    parent.effect_transform,
                    parent.size,
                    output,
                    size,
                    backend.plan().storage_size(size),
                )
                .map_or(Scissor::full(size), |demand| {
                    initialize = Some(demand.initialize);
                    demand.draw
                })
            },
        )?;
        if scope.source_parent.is_some() {
            backend.flush()?;
            let state = backend.state();
            self.enter_source(&writer, &mut state.size, &mut state.mesh_clip);
        }
        if backend.open_source(self, &mut scope, writer, batch, initialize)? {
            let state = backend.state();
            scope.feedback_checkpoint = state.provenance.checkpoint();
            scope.mesh_clip = state.mesh_clip;
            self.push_group(scope, push, at, |bytes| backend.transient(bytes))?;
        }
        Ok(())
    }

    fn close_scope<B: Replay<T> + ChildOutput<Target = T> + GroupEffects>(
        &mut self,
        backend: &mut B,
        command: reel_ui::frame::CommandRef<'a>,
        options: Options,
    ) -> Result<Option<Self>, GpuError> {
        let at = command.origin.at;
        let entry = self.pop_scope(command)?;
        let mut group = entry.value;
        if group.isolated {
            backend.flush()?;
        }
        let source = self.local_source(&mut group, entry.at, backend)?;
        let state = backend.state();
        self.restore_parent(
            &group,
            &mut state.size,
            &mut state.scissor,
            &mut state.mesh_clip,
        );
        if !group.isolated {
            return Ok(None);
        }
        let scissor = state.scissor;
        // Route on the cropped raster used by target planning. Only the shader
        // sees the original logical source size.
        let view = B::effect_source(&source);
        let effect = EffectOptions {
            source_size: view.crop.map_or(view.size, |crop| crop.size),
            samples: options.samples,
            capture: options.capture,
            reuse_commands: !options.capture && backend.reuse_commands(self.cursor.drawing),
        };
        let Some(mut output) =
            self.finish_source(&group, source, effect, scissor, entry.at, backend)?
        else {
            return Ok(None);
        };
        if let Some(view) = group.source_view {
            if group.direct_mask_projection {
                backend.project(
                    self.scopes.last().target(),
                    &output.source,
                    view.parent_to_source,
                    group.composite.alpha,
                    entry.at,
                )?;
                backend.recycle_source(output.source)?;
                return Ok(None);
            }
            let projected = backend.blank()?;
            backend.project(
                &projected,
                &output.source,
                view.parent_to_source,
                1.,
                entry.at,
            )?;
            backend.recycle_source(output.source)?;
            output.source = projected;
        }
        output.source = self.finish_feedback(
            &mut group,
            output.source,
            entry.at,
            options.capture,
            backend,
            B::feedback,
        )?;
        if let Some(clip) = group.clip {
            let coverage = backend.coverage(&group, clip, self.transform, entry.at)?;
            if group.delayed.is_some() {
                let state = backend.state();
                state.scissor = state.scissor.intersect(group.scissor);
            }
            let Some(clipped) = self.finish_clip(&group, output, coverage, backend)? else {
                return Ok(None);
            };
            output = clipped;
        }
        let scissor = backend.state().scissor;
        if let Some(mask) = group.mask {
            let child = self.begin_mask(mask, &group, output, scissor, at)?;
            return backend.start_stream(child, self.feedback_live).map(Some);
        }
        if let Some(last) = group.scheduled {
            let paint = DeferredPaint::View {
                view: None,
                composite: group.composite,
                invert: group.invert,
            };
            self.defer_output(&group, output.source, paint, scissor, last, backend)?;
        } else {
            backend.combine_group(
                self.scopes.last().target(),
                &output.source,
                None,
                group.paint(),
            )?;
            backend.recycle_source(output.source)?;
        }
        Ok(None)
    }
}
