use super::*;
impl ParentReplay for Context<'_> {
    type Target = Target;
    fn scratch(&mut self) -> &mut crate::common::target_cache::Scratch<Target> {
        &mut self.available_targets
    }

    fn selection(&self) -> &crate::common::retained::Plan {
        &self.selection
    }

    fn draw_parent(
        &mut self,
        current: &Stream<'_>,
        target: &Target,
        start: usize,
        end: usize,
    ) -> Result<usize, GpuError> {
        self.state.scissor = current.scopes.last().scissor;
        self.state.mesh_clip = current.scopes.last().mesh_clip;
        let command = current.cursor.commands.at(start);
        let FrameOp::Draw(draw) = command.op else {
            unreachable!("planned parent draw")
        };
        self.state.at = Some(command.origin.at);
        let consumed = self.image_batch(
            target,
            current.cursor.commands.slice(start..end),
            current.transform,
        )?;
        if consumed > 0 {
            return Ok(consumed);
        }
        self.draw(
            current.cursor.drawing,
            target,
            draw,
            current.transform,
            command.origin,
        )?;
        Ok(1)
    }

    fn recycle_source(&mut self, source: Target) -> Result<(), GpuError> {
        self.recycle_target(source)
    }
}
