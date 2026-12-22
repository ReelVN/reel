//! Replay a deferred parent in command order once its sources are initialized.
use super::{DeferredComposite, Stream};
use crate::common::{GpuError, offscreen, retained, scopes::push_stack};
use reel_ui::frame::FrameDrawing;

impl<T, O, B> Stream<'_, T, O, B> {
    /// The command loop has already consumed the first draw. An image batch
    /// must stop before a transition, a capture exclusion or a hidden draw.
    pub(crate) fn replay_draw(
        &mut self,
        capture: bool,
        backend: &mut impl ParentReplay<Target = T, Operation = O, Blend = B>,
    ) -> Result<(), GpuError> {
        let start = self.next - 1;
        if !self.draw_selected(backend.selection(), start)
            || self.scheduled && backend.plan().defer_draw(start)
        {
            return Ok(());
        }

        let mut end = self.commands.len();
        if self.transitions_enabled
            && let Some(transition) = self.drawing.transitions().get(self.transition_next)
        {
            end = end.min(
                transition
                    .commands
                    .start
                    .saturating_sub(self.offset.unwrap()),
            );
        }
        if capture && let Some(offset) = self.offset {
            let exclusions = self.drawing.capture_exclusions();
            let next = exclusions.partition_point(|range| range.end < offset + self.next);
            if let Some(range) = exclusions.get(next) {
                end = end.min(range.start.saturating_sub(offset));
            }
        }
        let end = self.draw_batch_end(backend.selection(), start, end);
        self.next = start + backend.draw_parent(self, self.scopes.last().target(), start, end)?;
        Ok(())
    }
}

/// Device operations needed by a scheduled parent. The schedule controls draw
/// boundaries and target lifetimes, while the backend chooses how to encode them.
pub(crate) trait ParentReplay {
    type Target;
    type Operation;
    type Blend;

    fn plan(&self) -> &offscreen::Plan;
    fn selection(&self) -> &retained::Plan;
    fn transient(&mut self, bytes: u64) -> Result<(), GpuError>;
    fn initialize_sources(
        &mut self,
        pending: &[DeferredComposite<'_, Self::Target, Self::Blend>],
    ) -> Result<(), GpuError>;
    fn composite_sources(
        &mut self,
        drawing: &FrameDrawing,
        target: &Self::Target,
        pending: &[DeferredComposite<'_, Self::Target, Self::Blend>],
    ) -> Result<(), GpuError>;
    /// Write one image batch or one ordinary draw, returning the number of commands used.
    fn draw_parent(
        &mut self,
        current: &Stream<'_, Self::Target, Self::Operation, Self::Blend>,
        target: &Self::Target,
        start: usize,
        end: usize,
    ) -> Result<usize, GpuError>;
    fn recycle_source(&mut self, source: Self::Target) -> Result<(), GpuError>;

    fn defer_composite<'a>(
        &mut self,
        current: &mut Stream<'a, Self::Target, Self::Operation, Self::Blend>,
        item: DeferredComposite<'a, Self::Target, Self::Blend>,
        last: bool,
        shared: bool,
    ) -> Result<(), GpuError> {
        push_stack(&mut current.deferred, item, |bytes| self.transient(bytes))?;
        if !last {
            return Ok(());
        }

        let mut pending = std::mem::take(&mut current.deferred);
        self.initialize_sources(&pending)?;
        let target = current.scopes.last().target();
        let mut cursor = self.plan().parent_cursor(pending[0].push);
        while let Some(step) = self.plan().next_parent(current.commands, &mut cursor) {
            match step {
                offscreen::ParentStep::Sources(range) => {
                    self.composite_sources(current.drawing, target, &pending[range])?;
                }
                offscreen::ParentStep::Draws(range) => {
                    let mut next = range.start;
                    while next < range.end {
                        if !current.draw_selected(self.selection(), next) {
                            next += 1;
                            continue;
                        }
                        let end = current.draw_batch_end(self.selection(), next, range.end);
                        next += self.draw_parent(current, target, next, end)?;
                    }
                }
            }
        }
        for (index, item) in pending.drain(..).enumerate() {
            if (!shared || index == 0)
                && self
                    .plan()
                    .entry(item.push)
                    .unwrap()
                    .canonical_push
                    .is_none()
            {
                self.recycle_source(item.source)?;
            }
        }
        current.deferred = pending;
        Ok(())
    }
}
