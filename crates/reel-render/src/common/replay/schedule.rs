use super::Stream;
use crate::common::{GpuError, retained};

impl<'a, T> Stream<'a, T> {
    /// The command loop has already consumed the first draw. An image batch
    /// must stop before a transition, a capture exclusion or a hidden draw.
    pub(crate) fn replay_draw(
        &mut self,
        capture: bool,
        backend: &mut impl ParentReplay<Target = T>,
    ) -> Result<(), GpuError> {
        let start = self.cursor.next - 1;
        if !self.draw_selected(backend.selection(), start) {
            return Ok(());
        }

        let end = self.cursor.batch_end(capture);
        self.cursor.next =
            start + backend.draw_parent(self, self.scopes.last().target(), start, end)?;
        Ok(())
    }
}

pub(crate) trait ParentReplay {
    type Target;
    fn scratch(&mut self) -> &mut crate::common::target_cache::Scratch<Self::Target>;

    fn selection(&self) -> &retained::Plan;
    /// Write one image batch or one ordinary draw, returning the number of commands used.
    fn draw_parent(
        &mut self,
        current: &Stream<'_, Self::Target>,
        target: &Self::Target,
        start: usize,
        end: usize,
    ) -> Result<usize, GpuError>;
    fn recycle_source(&mut self, source: Self::Target) -> Result<(), GpuError>;
}
