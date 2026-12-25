//! Feedback reuses the ordinary premultiplied source-over compositor and targets.
use super::*;

impl Context<'_> {
    fn hold_feedback(&mut self, target: Target) -> Result<(), GpuError> {
        self.frame_effects.hold(
            target,
            self.budgets.transient_reservations(
                &self.budget_scope,
                self.gpu.limits.transient_bytes,
                &mut self.tickets,
            ),
        )
    }

    pub(super) fn apply_feedback(
        &mut self,
        pass: replay::FeedbackPass<'_>,
        source: Target,
    ) -> Result<Target, GpuError> {
        let (grid, request, source_excluded) = pass.begin(
            self.feedback,
            &self.offscreen,
            self.quality.raster_key().ok_or(GpuError::InvalidSize)?,
            self.surface,
            &mut self.state.provenance,
        )?;
        // History includes the whole output and is not clipped by the current
        // source's finite ink. Its own masks/opacity/blend are applied later.
        let scissor = self.state.scissor;
        self.state.scissor = Scissor::full(self.state.size);
        if let Some((completed, source_grid)) = &request.completed {
            let output = self.target()?;
            self.project_source(
                &output,
                completed,
                grid.parent_to_source(*source_grid),
                1.,
                pass.at,
            )?;
            self.hold_feedback(completed.clone())?;
            self.recycle_target(source)?;
            self.state.scissor = scissor;
            return Ok(output);
        }
        // Always materialize separately: a child/effect may already own source
        // pixels, and neither those pixels nor the baseline may be overwritten.
        if let Some(previous) = &request.baseline {
            let bytes = target_bytes(previous.storage_size(), self.quality)?;
            self.tickets.push(
                self.budget_scope
                    .borrow_target(bytes, self.gpu.limits.target_bytes)?,
            );
        }
        let output = self.target()?;
        self.combine(
            &output,
            &source.view,
            &source.view,
            1.,
            pass.invert,
            CompositeOperation::SourceOver,
        )?;
        self.recycle_target(source)?;
        let source = output;
        if let Some(previous) = &request.baseline {
            self.combine(
                &source,
                &previous.view,
                &previous.view,
                pass.feedback.alpha,
                0.,
                CompositeOperation::SourceOver,
            )?;
            self.hold_feedback(previous.clone())?;
        }
        if pass.mode == crate::common::feedback::Mode::Live {
            self.ensure_sampled(&source.view);
            let output = source.pin_feedback(&self.budgets.transient)?;
            self.hold_feedback(output.clone())?;
            let mut pending = std::mem::take(&mut self.feedback_pending);
            let result = push_stack(
                &mut pending,
                request.finish(output, source_excluded),
                |bytes| self.transient(bytes),
            );
            self.feedback_pending = pending;
            result?;
        }
        self.state.scissor = scissor;
        Ok(source)
    }
}
