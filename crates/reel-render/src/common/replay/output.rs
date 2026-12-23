//! Complete an isolated source in raster order: local color and coverage,
//! parent effect, feedback, then clip and parent composition.
use super::{
    Affine, ChildOutput, DeferredPaint, EffectOutput, EffectPass, EffectRoute, FrameDrawing,
    FrameEffect, GpuError, GroupEffects, RecordLocation, Scissor, Scope, Stream, TerminalEffect,
};
use crate::common::{feedback, offscreen};
use reel_core::budget::BudgetPool;
use reel_ui::{core::WidgetId, frame::FrameFeedback, imaging::MaskMode};

pub(crate) struct EffectOptions {
    pub source_size: [u32; 2],
    pub samples: u32,
    pub capture: bool,
    pub reuse_commands: bool,
}

pub(crate) struct GroupOutput<'a, T> {
    pub source: T,
    pub(super) terminal: Option<TerminalEffect<'a>>,
}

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
                None,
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
    pub(crate) fn finish_source(
        &mut self,
        group: &Scope<'a, T>,
        source: T,
        options: EffectOptions,
        scissor: Scissor,
        at: RecordLocation,
        backend: &mut (impl ChildOutput<Target = T> + GroupEffects),
    ) -> Result<Option<GroupOutput<'a, T>>, GpuError> {
        if group.forward_source {
            let (effect, transform) = group.effect.expect("forwarded effect");
            let processed = backend.effect(
                self.cursor.drawing,
                effect,
                transform,
                &source,
                self.source_commands(group, options.reuse_commands),
                at,
            )?;
            backend.recycle_source(source)?;
            self.scopes.last_mut().target = Some(processed);
            return Ok(None);
        }

        let mut output = GroupOutput {
            source,
            terminal: group.delayed,
        };
        if let Some(view) = group.source_view {
            if group.mask_effect.is_some() {
                // The local result still needs projection into the parent.
                return Ok(Some(output));
            }
            if let Some(last) = group.scheduled {
                let paint = DeferredPaint::View {
                    view,
                    composite: group.composite,
                    invert: group.invert,
                };
                self.defer_output(group, output.source, paint, scissor, last, backend)?;
            } else {
                backend.combine_view(
                    self.scopes.last().target(),
                    &output.source,
                    view,
                    group.composite,
                    group.invert,
                )?;
                backend.recycle_source(output.source)?;
            }
            return Ok(None);
        }

        let Some((effect, transform)) = group.effect else {
            return Ok(Some(output));
        };
        let terminal = TerminalEffect {
            effect,
            transform,
            at,
            opacity: group.composite.alpha,
        };
        match self.cursor.effect_route(
            group.group,
            self.scopes.last().clip_child,
            options.source_size,
            self.size,
            options.samples,
            options.capture,
        ) {
            EffectRoute::ParentClip => {
                let empty = self.delay_to_clip(output.source, terminal);
                backend.recycle_source(empty)?;
                Ok(None)
            }
            EffectRoute::Composite => {
                if let Some(last) = group.scheduled {
                    self.defer_output(
                        group,
                        output.source,
                        DeferredPaint::Effect(terminal),
                        scissor,
                        last,
                        backend,
                    )?;
                } else {
                    backend.terminal_effect(
                        self.cursor.drawing,
                        self.scopes.last().target(),
                        &output.source,
                        terminal,
                        None,
                    )?;
                    backend.recycle_source(output.source)?;
                }
                Ok(None)
            }
            EffectRoute::Coverage => {
                output.terminal = Some(terminal);
                Ok(Some(output))
            }
            EffectRoute::Separate => {
                let processed = backend.effect(
                    self.cursor.drawing,
                    effect,
                    transform,
                    &output.source,
                    self.source_commands(group, options.reuse_commands),
                    at,
                )?;
                backend.recycle_source(output.source)?;
                output.source = processed;
                Ok(Some(output))
            }
        }
    }

    /// A following mask requires a clipped source. Otherwise apply coverage
    /// and opacity once while writing the parent and release both inputs.
    pub(crate) fn finish_clip(
        &self,
        group: &Scope<'a, T>,
        output: GroupOutput<'a, T>,
        coverage: T,
        backend: &mut (impl ChildOutput<Target = T> + GroupEffects),
    ) -> Result<Option<GroupOutput<'a, T>>, GpuError> {
        let next = if let Some(terminal) = output.terminal {
            backend.terminal_effect(
                self.cursor.drawing,
                self.scopes.last().target(),
                &output.source,
                terminal,
                Some((&coverage, group.delayed.is_some())),
            )?;
            None
        } else if group.mask.is_none() {
            backend.combine_group(
                self.scopes.last().target(),
                &output.source,
                Some((&coverage, &MaskMode::Alpha)),
                group.paint(),
            )?;
            None
        } else {
            Some(GroupOutput {
                source: backend.clip_source(&output.source, &coverage)?,
                terminal: None,
            })
        };
        backend.recycle_source(output.source)?;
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
        plan: &offscreen::Plan,
        quality: [u32; 2],
        transient: &BudgetPool,
        provenance: &mut feedback::CaptureProvenance,
    ) -> Result<(feedback::Grid, feedback::Request<T>, bool), GpuError> {
        let excluded = provenance.source_excluded(self.checkpoint, self.drawing, self.commands);
        let grid = feedback::Grid::new(
            self.feedback,
            self.size,
            plan.storage_size(self.size),
            quality,
            self.transform,
        );
        let request = cache.begin_frame(
            self.owner,
            self.feedback,
            grid,
            self.drawing,
            self.mode,
            transient,
        )?;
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
                .map(|(start, _, _)| start)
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
