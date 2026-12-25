//! Start child streams while keeping target setup and pinning device-specific.
use super::*;

use crate::common::{offscreen, scopes::InlineFill};
use reel_ui::{
    frame::{FrameGroup, InkBounds},
    imaging::record::Clip,
};

impl Replay<Target> for Context<'_> {
    fn state(&mut self) -> &mut replay::State {
        &mut self.state
    }
    fn start_stream<'a>(
        &mut self,
        source: replay::StreamSource<'a>,
        feedback_live: bool,
    ) -> Result<Stream<'a>, GpuError> {
        let mut output = self.target()?;
        if self.programs.srgb_output.get() {
            output.set_encoding(self.gpu, native::SurfaceEncoding::Srgb)?;
            self.targets[output.slot] = output.clone();
        }
        let cached = self
            .offscreen
            .groups(source.cursor.commands, source.cursor.transitions_enabled());
        let groups = source.groups(cached, self.capture, |bytes| self.transient(bytes))?;
        Ok(Stream::new(
            source,
            groups,
            output,
            self.state.size,
            self.state.provenance.checkpoint(),
            feedback_live,
        ))
    }

    fn begin_transition<'a>(
        &mut self,
        parent: &mut Stream<'a>,
        definition: &'a SceneTransition,
    ) -> Result<Stream<'a>, GpuError> {
        self.state.provenance.mark(!definition.capture_included);
        let mut pin = None;
        let pass = parent.cursor.transition(
            definition,
            &self.selection,
            parent.transform,
            parent.scopes.last().scissor,
            |input| {
                let (previous, excluded) = self.retained_cache.output(input);
                self.state.provenance.mark(excluded);
                pin = Some(previous.clone());
                previous
            },
        );
        if let Some(previous) = pin {
            let mut inputs = std::mem::take(&mut self.retained_inputs);
            let result = push_stack(&mut inputs, previous, |bytes| self.transient(bytes));
            self.retained_inputs = inputs;
            result?;
        }
        parent.transition_stream(pass, self)
    }
    fn flush(&mut self) -> Result<(), GpuError> {
        self.flush_draws()
    }
    fn sampled(&mut self, output: &Target) -> Result<(), GpuError> {
        self.ensure_sampled(&output.view)
    }
    fn blank(&mut self) -> Result<Target, GpuError> {
        self.target()
    }
    fn inline(&mut self, current: &Stream<'_>, fill: &InlineFill<'_>) -> Result<(), GpuError> {
        let (draw, origin) = fill.materialize();
        self.draw(
            current.cursor.drawing,
            current.scopes.last().target(),
            &draw,
            current.transform,
            origin,
        )
    }
    fn ink(&self, group: &FrameGroup) -> InkBounds {
        self.glyph_plan.group_ink(group)
    }
    fn open_source<'a>(
        &mut self,
        current: &mut Stream<'a>,
        scope: &mut replay::Scope<'a, Target>,
        writer: replay::GroupSource,
        batch: Option<offscreen::Entry>,
        source_initialize: Option<Scissor>,
    ) -> Result<bool, GpuError> {
        let selected_input = current
            .select_effect_input(scope, &self.offscreen)
            .map(|entry| entry.output(&self.effect_inputs));
        if self.cached_source(current, scope, writer.crop)? {
            return Ok(false);
        }
        let group = scope.group.unwrap();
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
        scope.target = source_target;
        Ok(true)
    }
    fn project(
        &mut self,
        target: &Target,
        source: &Target,
        transform: Affine,
        alpha: f32,
        at: RecordLocation,
    ) -> Result<(), GpuError> {
        self.project_source(target, source, transform, alpha, at)
    }
    fn feedback(
        &mut self,
        pass: replay::FeedbackPass<'_>,
        source: Target,
    ) -> Result<Target, GpuError> {
        self.apply_feedback(pass, source)
    }
    fn coverage(
        &mut self,
        group: &replay::Scope<'_, Target>,
        clip: &Clip,
        transform: Affine,
        at: RecordLocation,
    ) -> Result<Target, GpuError> {
        let coverage = self.clip_target(group.group, group.delayed.is_some())?;
        self.clip(&coverage, clip, transform, at)?;
        Ok(coverage)
    }
    fn reuse_commands(&self, drawing: &FrameDrawing) -> bool {
        drawing.transitions().is_empty() && drawing.capture_exclusions().is_empty()
    }
}
