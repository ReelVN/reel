//! A parent suspends exactly once per mask or transition pass. It owns the
//! intermediate targets until the final draw has consumed them.
use super::{
    Affine, FrameImageMask, GpuError, GroupEffects, MaskPaint, Pending, Previous, RectClip,
    SceneTransition, Scissor, SourceView, Stream, StreamSource, Transition, TransitionPass,
    schedule::ParentReplay, scopes::push_stack,
};
use reel_ui::{frame::GroupComposite, imaging::MaskMode};

pub(crate) struct GroupPaint<'a> {
    pub composite: GroupComposite,
    pub invert: f32,
    pub image_mask: Option<(&'a FrameImageMask, Affine)>,
}

/// Device encoders borrow the input surfaces. Replay decides which targets
/// return to the pool, including the old side of a cached transition.
pub(crate) trait ChildOutput: ParentReplay {
    fn transition_target<'a>(
        &mut self,
        source: StreamSource<'a>,
        feedback_live: bool,
        base: &Self::Target,
    ) -> Result<Stream<'a, Self::Target>, GpuError>;

    fn combine_transition(
        &mut self,
        target: &Self::Target,
        old: &Self::Target,
        new: &Self::Target,
        transition: &SceneTransition,
        outer: Affine,
    ) -> Result<(), GpuError>;

    fn combine_group(
        &mut self,
        target: &Self::Target,
        source: &Self::Target,
        coverage: Option<(&Self::Target, &MaskMode)>,
        paint: GroupPaint<'_>,
    ) -> Result<(), GpuError>;

    fn combine_view(
        &mut self,
        target: &Self::Target,
        source: &Self::Target,
        view: SourceView,
        composite: GroupComposite,
        invert: f32,
    ) -> Result<(), GpuError>;

    fn clip_source(
        &mut self,
        source: &Self::Target,
        coverage: &Self::Target,
    ) -> Result<Self::Target, GpuError>;
}

impl<'a, T> Stream<'a, T> {
    pub(crate) fn transition_stream(
        &mut self,
        pass: TransitionPass<'a, T>,
        backend: &mut impl ChildOutput<Target = T>,
    ) -> Result<Self, GpuError> {
        let live = self.feedback_live && matches!(pass.resume, Transition::Incoming { .. });
        let child = backend.transition_target(pass.source, live, self.scopes.last().target())?;
        self.pending = Some(Pending::Transition(pass.resume));
        Ok(child)
    }

    pub(crate) fn resumed_raster(&self) -> ([u32; 2], Scissor, Option<RectClip>) {
        let parent = self.scopes.last();
        let scissor = match &self.pending {
            Some(Pending::Mask(mask)) => parent.scissor.intersect(mask.scissor),
            _ => parent.scissor,
        };
        (self.size, scissor, parent.mesh_clip)
    }

    /// Only a warm-up transfers the finished child directly to the caller.
    /// All other passes resume the parent or replace the child with its next pass.
    pub(crate) fn resume_child(
        streams: &mut Vec<Self>,
        finished: T,
        backend: &mut (impl ChildOutput<Target = T> + GroupEffects),
    ) -> Result<Option<T>, GpuError> {
        let parent = streams.last_mut().expect("parent stream");
        match parent.pending.take().expect("suspended composition") {
            Pending::Mask(mask) => {
                let target = parent.scopes.last().target();
                match mask.paint {
                    MaskPaint::Effect(terminal) => backend.terminal_effect(
                        parent.cursor.drawing,
                        target,
                        &mask.source,
                        terminal,
                        Some((&finished, false)),
                    )?,
                    MaskPaint::Group(paint, mode) => {
                        backend.combine_group(
                            target,
                            &mask.source,
                            Some((&finished, mode)),
                            paint,
                        )?;
                    }
                }
                backend.recycle_source(mask.source)?;
                backend.recycle_source(finished)?;
            }
            Pending::Transition(Transition::Warm) => return Ok(Some(finished)),
            Pending::Transition(Transition::Previous(definition)) => {
                let pass = parent.cursor.incoming(
                    definition,
                    parent.transform,
                    parent.scopes.last().scissor,
                    Previous::Rendered(finished),
                );
                let child = parent.transition_stream(pass, backend)?;
                push_stack(streams, child, |bytes| backend.transient(bytes))?;
            }
            Pending::Transition(Transition::Incoming {
                definition,
                previous,
            }) => {
                backend.combine_transition(
                    parent.scopes.last().target(),
                    previous.target(),
                    &finished,
                    definition,
                    parent.transform,
                )?;
                if let Previous::Rendered(target) = previous {
                    backend.recycle_source(target)?;
                }
                backend.recycle_source(finished)?;
            }
        }
        Ok(None)
    }
}
