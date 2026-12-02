//! Feedback reuses the ordinary premultiplied source-over compositor and targets.
use super::*;
use reel_core::budget::BudgetCategory;

impl Context<'_> {
    /// Old-side and mask streams can still be inside an outer feedback group.
    pub(super) fn has_feedback_capture(&self, streams: &[Stream<'_>]) -> bool {
        self.capture && streams.iter().any(|stream| stream.feedback_depth != 0)
    }

    /// Finish the feedback color result before applying its independent coverage.
    #[expect(
        clippy::too_many_arguments,
        reason = "the completed scope, drawing and paint location stay explicit"
    )]
    pub(super) fn finish_feedback(
        &mut self,
        drawing: &FrameDrawing,
        group: &mut Scope<'_>,
        mut source: Target,
        transform: Affine,
        publish: bool,
        command_end: Option<usize>,
        at: RecordLocation,
    ) -> Result<Target, GpuError> {
        if let Some(definition) = group.group.filter(|g| g.feedback.is_some()) {
            let capture_excluded = self.feedback_provenance.source_excluded(
                group.feedback_checkpoint,
                drawing,
                group
                    .source_input
                    .map(|(start, _, _)| start)
                    .zip(command_end),
            );
            source = self.apply_feedback(
                definition,
                drawing,
                source,
                transform,
                group.invert,
                publish,
                capture_excluded,
                at,
            )?;
            group.invert = 0.;
            if let Some((coverage, to_parent)) = group.mask_effect {
                let covered =
                    self.effect_mask(drawing, coverage, to_parent, &source, Affine::IDENTITY, at)?;
                self.recycle_target(source)?;
                source = covered;
            }
        }
        Ok(source)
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
        publish: bool,
        source_excluded: bool,
        at: RecordLocation,
    ) -> Result<Target, GpuError> {
        let feedback = group.feedback.as_ref().expect("feedback group");
        let grid = crate::common::feedback::Grid::new(
            feedback,
            self.size,
            self.offscreen.storage_size(self.size),
            [
                match self.quality.format {
                    wgpu::TextureFormat::Rgba8Unorm => 0,
                    wgpu::TextureFormat::Rgba16Float => 1,
                    _ => return Err(GpuError::InvalidSize),
                },
                self.quality.samples,
            ],
            parent,
        );
        use crate::common::feedback::Mode;
        let mode = if self.capture {
            Mode::Capture
        } else if publish {
            Mode::Live
        } else {
            Mode::Retained
        };
        let request = self.feedback.begin_frame(
            group.owner,
            feedback,
            grid,
            drawing,
            mode,
            &self.budgets.transient,
        )?;
        if self.capture && source_excluded {
            return Err(GpuError::Readback(
                "capture exclusion inside feedback".into(),
            ));
        }
        self.feedback_provenance
            .mark(source_excluded || request.capture_excluded);
        // History includes the whole output and is not clipped by the current
        // source's finite ink. Its own masks/opacity/blend are applied later.
        let scissor = self.scissor;
        self.scissor = Scissor::full(self.size);
        if let Some((completed, source_grid)) = &request.completed {
            let output = self.target()?;
            self.project_source(
                &output,
                completed,
                grid.parent_to_source(*source_grid),
                1.,
                at,
            )?;
            let mut pins = std::mem::take(&mut self.effect_pins);
            let result = push_stack(&mut pins, completed.clone(), |bytes| self.transient(bytes));
            self.effect_pins = pins;
            result?;
            self.recycle_target(source)?;
            self.scissor = scissor;
            return Ok(output);
        }
        // Always materialize separately: a child/effect may already own source
        // pixels, and neither those pixels nor the baseline may be overwritten.
        if let Some(previous) = &request.baseline {
            let bytes = target_bytes(previous.storage_size(), self.quality)?;
            let local = self
                .budget_scope
                .targets
                .reserve(bytes)
                .map_err(|_| GpuError::Budget {
                    domain: "offscreen targets",
                    category: Some(BudgetCategory::Offscreen),
                    requested: bytes,
                    available: self
                        .gpu
                        .limits
                        .target_bytes
                        .saturating_sub(self.budget_scope.targets.usage().bytes),
                })?;
            self.tickets.push(Reservation {
                _shared: None,
                _local: local,
            });
        }
        let output = self.target()?;
        self.combine(
            &output,
            &source.view,
            &source.view,
            1.,
            invert,
            CompositeOperation::SourceOver,
        )?;
        self.recycle_target(source)?;
        let source = output;
        if let Some(previous) = &request.baseline {
            self.combine(
                &source,
                &previous.view,
                &previous.view,
                feedback.alpha,
                0.,
                CompositeOperation::SourceOver,
            )?;
            let mut pins = std::mem::take(&mut self.effect_pins);
            let result = push_stack(&mut pins, previous.clone(), |bytes| self.transient(bytes));
            self.effect_pins = pins;
            result?;
        }
        if publish && !self.capture {
            self.ensure_sampled(&source.view);
            let output = source.pin_feedback(&self.budgets.transient)?;
            let mut pins = std::mem::take(&mut self.effect_pins);
            let result = push_stack(&mut pins, output.clone(), |bytes| self.transient(bytes));
            self.effect_pins = pins;
            result?;
            let mut pending = std::mem::take(&mut self.feedback_pending);
            let result = push_stack(
                &mut pending,
                request.finish(output, source_excluded),
                |bytes| self.transient(bytes),
            );
            self.feedback_pending = pending;
            result?;
        }
        self.scissor = scissor;
        Ok(source)
    }
}
