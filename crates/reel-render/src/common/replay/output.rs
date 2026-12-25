//! Complete an isolated source in raster order: local color and coverage,
//! parent effect, feedback, then clip and parent composition.
use super::{
    Affine, ChildOutput, EffectOutput, EffectPass, FrameDrawing, FrameEffect, GpuError,
    GroupEffects, RecordLocation, Scope, Stream,
};
use crate::common::{effect_plan, feedback};
use reel_ui::{core::WidgetId, frame::FrameFeedback, imaging::MaskMode};

impl<'a, T> Stream<'a, T> {
    /// Run local coverage before leaving the child raster. A feedback group
    /// applies its mask to the accumulated result in the parent raster instead.
    pub(crate) fn local_source(
        &self,
        group: &mut Scope<'a, T>,
        at: RecordLocation,
        backend: &mut impl GroupEffects<Target = T>,
    ) -> Result<T, GpuError> {
        let mut source = group.target.take().expect("completed group source");
        let Some((coverage, transform)) = group.mask_effect.filter(|_| !group.has_feedback())
        else {
            return Ok(source);
        };
        let view = group.source_view.expect("local coverage source");
        if let Some((effect, transform)) = group.effect {
            let processed = backend.effect(
                self.cursor.drawing,
                effect,
                view.parent_to_source * transform,
                &source,
                at,
            )?;
            backend.recycle_source(source)?;
            source = processed;
        }
        self.cover_source(
            source,
            coverage,
            view.parent_to_source * transform,
            at,
            backend,
        )
    }

    fn cover_source<B: GroupEffects<Target = T>>(
        &self,
        source: T,
        coverage: &FrameEffect,
        transform: Affine,
        at: RecordLocation,
        backend: &mut B,
    ) -> Result<T, GpuError> {
        let covered = backend.draw_effect(EffectPass {
            drawing: self.cursor.drawing,
            effect: coverage,
            transform,
            source: B::effect_source(&source),
            output: EffectOutput::Coverage(Affine::IDENTITY),
            at,
        })?;
        backend.recycle_source(source)?;
        Ok(covered)
    }

    /// After restoring the parent, either transfer the source to its final
    /// destination or return the remaining pixels and their pending effect.
    pub(crate) fn finish_source<B: ChildOutput<Target = T> + GroupEffects>(
        &mut self,
        group: &Scope<'a, T>,
        source: T,
        samples: u32,
        capture: bool,
        at: RecordLocation,
        backend: &mut B,
    ) -> Result<Option<T>, GpuError> {
        if group.forward_source {
            let (effect, transform) = group.effect.expect("forwarded effect");
            let processed = backend.effect(self.cursor.drawing, effect, transform, &source, at)?;
            backend.recycle_source(source)?;
            self.scopes.last_mut().target = Some(processed);
            return Ok(None);
        }

        if let Some(view) = group.source_view {
            if group.mask_effect.is_some() {
                // The local result still needs projection into the parent.
                return Ok(Some(source));
            }
            backend.combine_view(
                self.scopes.last().target(),
                &source,
                view,
                group.composite,
                group.invert,
            )?;
            backend.recycle_source(source)?;
            return Ok(None);
        }

        let Some((effect, transform)) = group.effect else {
            return Ok(Some(source));
        };
        let boundary = capture || !self.cursor.drawing.transitions().is_empty();
        let direct = group
            .group
            .is_some_and(|g| effect_plan::terminal_composite(g, samples, boundary));
        let output = if direct {
            EffectOutput::Terminal(effect_plan::Terminal {
                target: self.scopes.last().target(),
                opacity: group.composite.alpha,
            })
        } else {
            EffectOutput::Color
        };
        let processed = backend.draw_effect(EffectPass {
            drawing: self.cursor.drawing,
            effect,
            transform,
            source: B::effect_source(&source),
            output,
            at,
        })?;
        backend.recycle_source(source)?;
        Ok((!direct).then_some(processed))
    }

    /// A following mask requires a clipped source. Otherwise apply coverage
    /// and opacity once while writing the parent and release both inputs.
    pub(crate) fn finish_clip(
        &self,
        group: &Scope<'a, T>,
        source: T,
        coverage: T,
        backend: &mut impl ChildOutput<Target = T>,
    ) -> Result<Option<T>, GpuError> {
        let next = if group.mask.is_none() {
            backend.combine_group(
                self.scopes.last().target(),
                &source,
                Some((&coverage, &MaskMode::Alpha)),
                group.paint(),
            )?;
            None
        } else {
            Some(backend.clip_source(&source, &coverage)?)
        };
        backend.recycle_source(source)?;
        backend.recycle_source(coverage)?;
        Ok(next)
    }
}

/// The source range and frame identity must be captured before the parent cursor
/// advances. Each backend supplies its own storage format and device targets.
pub(crate) struct FeedbackPass<'a> {
    owner: WidgetId,
    drawing: &'a FrameDrawing,
    size: [u32; 2],
    transform: Affine,
    checkpoint: usize,
    commands: Option<(usize, usize)>,
    pub feedback: &'a FrameFeedback,
    pub invert: f32,
    pub mode: feedback::Mode,
    pub at: RecordLocation,
}

impl FeedbackPass<'_> {
    pub(crate) fn begin<T: Clone>(
        &self,
        cache: &feedback::Cache<T>,
        quality: [u32; 2],
        surface: reel_core::identity::SurfaceEpoch,
        provenance: &mut feedback::CaptureProvenance,
    ) -> Result<(feedback::Grid, feedback::Request<T>, bool), GpuError> {
        let excluded = provenance.source_excluded(self.checkpoint, self.drawing, self.commands);
        let grid = feedback::Grid::new(
            self.feedback,
            surface,
            self.size,
            self.size,
            quality,
            self.transform,
        );
        let request =
            cache.begin_frame(self.owner, self.feedback, grid, self.drawing, self.mode)?;
        if self.mode == feedback::Mode::Capture && excluded {
            return Err(GpuError::Readback(
                "capture exclusion inside feedback".into(),
            ));
        }
        provenance.mark(excluded || request.capture_excluded);
        Ok((grid, request, excluded))
    }
}

impl<'a, T> Stream<'a, T> {
    /// Excluded content in a mask or an old drawing can cross a feedback
    /// boundary in any suspended ancestor.
    pub(crate) fn inside_feedback(streams: &[Self]) -> bool {
        streams.iter().any(|stream| stream.feedback_depth != 0)
    }

    pub(crate) fn finish_feedback<Backend: GroupEffects<Target = T>>(
        &self,
        group: &mut Scope<'a, T>,
        source: T,
        at: RecordLocation,
        capture: bool,
        backend: &mut Backend,
        accumulate: impl FnOnce(&mut Backend, FeedbackPass<'a>, T) -> Result<T, GpuError>,
    ) -> Result<T, GpuError> {
        let Some((owner, feedback)) = group
            .group
            .and_then(|g| g.feedback.as_ref().map(|feedback| (g.owner, feedback)))
        else {
            return Ok(source);
        };
        let pass = FeedbackPass {
            owner,
            feedback,
            drawing: self.cursor.drawing,
            size: self.size,
            transform: self.transform,
            invert: std::mem::take(&mut group.invert),
            checkpoint: group.feedback_checkpoint,
            commands: group
                .source_input
                .zip(self.cursor.offset().map(|offset| offset + self.cursor.next)),
            mode: if capture {
                feedback::Mode::Capture
            } else if self.feedback_live {
                feedback::Mode::Live
            } else {
                feedback::Mode::Retained
            },
            at,
        };
        let accumulated = accumulate(backend, pass, source)?;
        match group.mask_effect {
            Some((coverage, transform)) => {
                self.cover_source(accumulated, coverage, transform, at, backend)
            }
            None => Ok(accumulated),
        }
    }
}
