//! Queue-owned feedback pixels, independent of reusable color-effect outputs.
use super::*;

impl Context<'_> {
    /// Old-side and mask streams can still be inside an outer feedback group.
    pub(super) fn has_feedback_capture(&self, streams: &[Stream<'_>]) -> bool {
        self.capture && streams.iter().any(|stream| stream.feedback_depth != 0)
    }

    pub(super) fn check_capture_feedback(&self, inside_feedback: bool) -> Result<(), GpuError> {
        if inside_feedback {
            return Err(GpuError::Readback(
                "capture exclusion inside feedback".into(),
            ));
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "completed feedback replay uses its source drawing and diagnostic location"
    )]
    pub(super) fn apply_feedback(
        &mut self,
        group: &reel_ui::frame::FrameGroup,
        drawing: &FrameDrawing,
        source: Target,
        parent: Affine,
        invert: f32,
        live: bool,
        source_excluded: bool,
        at: RecordLocation,
    ) -> Result<Target, GpuError> {
        let feedback = group.feedback.as_ref().expect("feedback group");
        let grid = crate::common::feedback::Grid::new(
            feedback,
            self.size,
            self.offscreen.storage_size(self.size),
            [8, 1],
            parent,
        );
        use crate::common::feedback::Mode;
        let mode = if self.capture {
            Mode::Capture
        } else if live {
            Mode::Live
        } else {
            Mode::Retained
        };
        let request = self.feedback_cache.begin_frame(
            group.owner,
            feedback,
            grid,
            drawing,
            mode,
            &self.budgets.transient,
        )?;
        self.check_capture_feedback(self.capture && source_excluded)?;
        self.feedback_provenance
            .mark(source_excluded || request.capture_excluded);
        if let Some((completed, source_grid)) = &request.completed {
            let mut inputs = std::mem::take(&mut self.feedback_inputs);
            let result = push_stack(&mut inputs, completed.clone(), |bytes| {
                self.transient(bytes)
            });
            self.feedback_inputs = inputs;
            result?;
            let output = self.target()?;
            let scissor = self.scissor;
            self.scissor = Scissor::full(self.size);
            self.project_source(
                &output,
                completed,
                grid.parent_to_source(*source_grid),
                1.,
                at,
            )?;
            self.scissor = scissor;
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
        if live && !self.capture && self.warm.is_none() {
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
            invert,
            CompositeOperation::SourceOver,
        )?;
        self.recycle_target(source)?;
        if let Some(baseline) = &baseline {
            self.combine(
                &output,
                baseline,
                baseline,
                feedback.alpha,
                0.,
                CompositeOperation::SourceOver,
            )?;
        }
        Ok(output)
    }
}
