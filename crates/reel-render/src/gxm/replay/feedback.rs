//! Queue-owned feedback pixels, independent of reusable color-effect outputs.
use super::*;

impl Context<'_> {
    pub(super) fn apply_feedback(
        &mut self,
        pass: replay::FeedbackPass<'_>,
        source: Target,
    ) -> Result<Target, GpuError> {
        let (grid, request, source_excluded) = pass.begin(
            self.feedback_cache,
            &self.offscreen,
            [8, 1],
            self.surface,
            &mut self.state.provenance,
        )?;
        if let Some((completed, source_grid)) = &request.completed {
            let mut inputs = std::mem::take(&mut self.feedback_inputs);
            let result = push_stack(&mut inputs, completed.clone(), |bytes| {
                self.transient(bytes)
            });
            self.feedback_inputs = inputs;
            result?;
            let output = self.target()?;
            let scissor = self.state.scissor;
            self.state.scissor = Scissor::full(self.state.size);
            self.project_source(
                &output,
                completed,
                grid.parent_to_source(*source_grid),
                1.,
                pass.at,
            )?;
            self.state.scissor = scissor;
            self.recycle_target(source)?;
            return Ok(output);
        }
        let baseline = request.baseline.clone();
        let output = self.target()?;
        // Retain all sampled/produced owners before encoding their draws. If a
        // later command fails, the work owner keeps them through the drain.
        if let Some(baseline) = &baseline {
            let mut inputs = std::mem::take(&mut self.feedback_inputs);
            let result = push_stack(&mut inputs, baseline.clone(), |bytes| self.transient(bytes));
            self.feedback_inputs = inputs;
            result?;
        }
        if pass.mode == crate::common::feedback::Mode::Live && self.warm.is_none() {
            let pinned = output.pin_feedback(&self.budgets.transient)?;
            let pending = request.finish(pinned, source_excluded);
            let mut entries = std::mem::take(&mut self.feedback_pending);
            let result = push_stack(&mut entries, pending, |bytes| self.transient(bytes));
            self.feedback_pending = entries;
            result?;
        }
        // Copying first preserves a cached color-effect source. Both passes
        // affect premultiplied RGBA; transparent history decays as well.
        self.combine(
            &output,
            &source,
            &source,
            1.,
            pass.invert,
            CompositeOperation::SourceOver,
        )?;
        self.recycle_target(source)?;
        if let Some(baseline) = &baseline {
            self.combine(
                &output,
                baseline,
                baseline,
                pass.feedback.alpha,
                0.,
                CompositeOperation::SourceOver,
            )?;
        }
        Ok(output)
    }
}
