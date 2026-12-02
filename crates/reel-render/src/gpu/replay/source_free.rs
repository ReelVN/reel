//! Replay the selected color effect while retaining its original output path.
use super::*;
use crate::common::{effect_plan, replay::source_free, source_plan::SourceFreeOutput};
use reel_ui::frame::FrameGroup;

impl Context<'_> {
    pub(super) fn source_free_group(
        &mut self,
        current: &mut Stream<'_>,
        group: &FrameGroup,
        at: RecordLocation,
    ) -> Result<(), GpuError> {
        self.flush_draws()?;
        let plan = source_free::prepare(
            current,
            group,
            self.size,
            self.scissor,
            self.gpu.adapter.limits().max_texture_dimension_2d,
            self.quality.samples,
            at,
        )?;
        let target = current.scopes.last().target().clone();
        let parent_scissor = std::mem::replace(&mut self.scissor, plan.scissor);
        let output = self.effect_draw(
            current.drawing,
            plan.effect,
            plan.transform,
            effect_plan::Source::unused(plan.source_size),
            None,
            plan.terminal(&target, group.composite.alpha),
            None,
            at,
        )?;
        if plan.output == SourceFreeOutput::Forward {
            let previous = current
                .scopes
                .last_mut()
                .target
                .replace(output)
                .expect("source-free parent");
            self.recycle_target(previous)?;
        } else if plan.output == SourceFreeOutput::Composite {
            let processed = output;
            self.combine(
                &target,
                &processed.view,
                &processed.view,
                group.composite.alpha,
                0.,
                CompositeOperation::SourceOver,
            )?;
            self.recycle_target(processed)?;
        }
        self.scissor = parent_scissor;
        Ok(())
    }
}
