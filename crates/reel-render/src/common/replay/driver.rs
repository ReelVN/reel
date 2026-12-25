//! One walk over the drawing. Native encoders own device errors, render passes,
//! synchronization and the concrete lifetimes of render targets.
use super::*;
use crate::common::{feedback, scopes::Kind};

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
    fn paint(
        &mut self,
        current: &Stream<'_, T>,
        draw: &reel_ui::frame::FrameDraw,
        origin: reel_ui::frame::CommandOrigin,
    ) -> Result<(), GpuError>;
    fn ink(&self, group: &FrameGroup) -> InkBounds;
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
        let first = backend.start_stream(source, publish_feedback)?;
        let mut streams = vec![first];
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
                    streams.push(child);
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
                    current.scopes.push(Kind::Clip, at, scope);
                }
                FrameOp::PushGroup(group) => current.open_group(backend, group, at, options)?,
                FrameOp::PopClip | FrameOp::PopGroup => {
                    if let Some(child) = current.close_scope(backend, command, options)? {
                        streams.push(child);
                    }
                }
                FrameOp::Draw(draw) => {
                    if current.draw_selected(backend.selection(), current.cursor.next - 1) {
                        backend.paint(current, draw, command.origin)?;
                    }
                }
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
        match self.replay_group(group, samples, capture, at, backend)? {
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
                let parent = backend.state().scissor;
                backend.state().scissor = parent.intersect(fill.scissor);
                let (draw, origin) = fill.materialize();
                backend.paint(self, &draw, origin)?;
                backend.state().scissor = parent;
                self.cursor.next += fill.consumed;
                return Ok(());
            }
            GroupStep::Enter => (),
        };
        let parent = self.source_parent(group, self.size);
        let mut scope = self.group_scope(group, &parent, backend.ink(group), max_dimension);
        let writer = self.group_source(&mut scope, &parent, max_dimension)?;
        if scope.source_parent.is_some() {
            backend.flush()?;
            let state = backend.state();
            self.enter_source(&writer, &mut state.size, &mut state.mesh_clip);
        }
        scope.target = if scope.isolated && !scope.forward_source {
            Some(backend.blank()?)
        } else {
            self.scopes.last().target.clone()
        };
        let state = backend.state();
        scope.feedback_checkpoint = state.provenance.checkpoint();
        scope.mesh_clip = state.mesh_clip;
        self.push_group(scope, push, at);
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
        let view = B::effect_source(&source);
        let effect = EffectOptions {
            source_size: view.size,
            samples: options.samples,
            capture: options.capture,
        };
        let Some(mut output) = self.finish_source(&group, source, effect, entry.at, backend)?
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
            let (child, mask) = self.begin_mask(mask, &group, output, scissor, at)?;
            if let Some(coverage) = backend.scratch().mask(mask.key) {
                self.finish_mask(mask, coverage, backend)?;
                return Ok(None);
            }
            self.pending = Some(Pending::Mask(mask));
            return backend.start_stream(child, self.feedback_live).map(Some);
        }
        backend.combine_group(
            self.scopes.last().target(),
            &output.source,
            None,
            group.paint(),
        )?;
        backend.recycle_source(output.source)?;
        Ok(None)
    }
}
