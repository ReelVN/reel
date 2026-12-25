//! Start child streams while keeping target setup and pinning device-specific.
use super::*;

use crate::common::scopes::InlineFill;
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
        let groups = source.groups(self.capture);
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
            self.retained_inputs.push(previous);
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
        let coverage = self.clip_target(group.scalar_clip())?;
        self.clip(&coverage, clip, transform, at)?;
        Ok(coverage)
    }
}
