//! Replay the selected color effect while retaining its original output path.
use super::*;
use crate::common::replay::source_free;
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
        let parent_scissor = std::mem::replace(&mut self.scissor, plan.scissor);
        let result = plan.draw(current, group.composite, at, self);
        self.scissor = parent_scissor;
        result
    }
}
