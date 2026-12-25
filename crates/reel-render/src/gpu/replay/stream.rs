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
        let cached = self
            .offscreen
            .groups(source.cursor.commands, source.cursor.transitions_enabled());
        let groups = source.groups(cached, self.capture, |bytes| self.transient(bytes))?;
        Ok(Stream::new(
            source,
            groups,
            self.target()?,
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
                pin = Some(previous.read);
                previous.target
            },
        );
        if let Some(previous) = pin {
            let mut inputs = std::mem::take(&mut self.transition_reads);
            let result = push_stack(&mut inputs, previous, |bytes| self.transient(bytes));
            self.transition_reads = inputs;
            result?;
        }
        parent.transition_stream(pass, self)
    }
    fn flush(&mut self) -> Result<(), GpuError> {
        self.flush_draws()
    }
    fn sampled(&mut self, output: &Target) -> Result<(), GpuError> {
        self.ensure_sampled(&output.view);
        Ok(())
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
        _: Option<Scissor>,
    ) -> Result<bool, GpuError> {
        let selected_input = current
            .select_effect_input(scope, &self.offscreen)
            .map(|entry| entry.output(&self.effect_inputs));
        if self.cached_source(current, scope, writer.crop)? {
            return Ok(false);
        }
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
        let single = self.offscreen.coverage_enabled()
            && crate::common::target_plan::single_clip(group.group, group.delayed.is_some());
        let coverage = if single {
            self.coverage_target()?
        } else {
            self.target()?
        };
        self.clip(&coverage, clip, transform, at)?;
        Ok(coverage)
    }
    fn reuse_commands(&self, _: &FrameDrawing) -> bool {
        true
    }
}
