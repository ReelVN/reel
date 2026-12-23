//! Replay a deferred parent in command order once its sources are initialized.
use super::{DeferredComposite, DeferredPaint, Scissor, Scope, Stream};
use crate::common::{GpuError, offscreen, retained, scopes::push_stack};
use reel_ui::frame::FrameDrawing;

impl<'a, T> Stream<'a, T> {
    /// Record the completed source in the restored parent raster. Effects
    /// always own their source independently of any scheduled atlas.
    pub(crate) fn defer_output(
        &mut self,
        group: &Scope<'a, T>,
        source: T,
        paint: DeferredPaint<'a>,
        scissor: Scissor,
        last: bool,
        backend: &mut impl ParentReplay<Target = T>,
    ) -> Result<(), GpuError> {
        let item = DeferredComposite {
            push: group.source_input.expect("scheduled group source").0,
            source,
            paint,
            size: self.size,
            mesh_clip: self.scopes.last().mesh_clip,
            scissor,
        };
        let shared = group.shared_source && !matches!(paint, DeferredPaint::Effect(_));
        backend.defer_composite(self, item, last, shared)
    }

    /// The command loop has already consumed the first draw. An image batch
    /// must stop before a transition, a capture exclusion or a hidden draw.
    pub(crate) fn replay_draw(
        &mut self,
        capture: bool,
        backend: &mut impl ParentReplay<Target = T>,
    ) -> Result<(), GpuError> {
        let start = self.cursor.next - 1;
        if !self.draw_selected(backend.selection(), start)
            || self.scheduled && backend.plan().defer_draw(start)
        {
            return Ok(());
        }

        let end = self.cursor.batch_end(capture);
        let end = self.draw_batch_end(backend.selection(), start, end);
        self.cursor.next =
            start + backend.draw_parent(self, self.scopes.last().target(), start, end)?;
        Ok(())
    }
}

/// Device operations needed by a scheduled parent. The schedule controls draw
/// boundaries and target lifetimes, while the backend chooses how to encode them.
pub(crate) trait ParentReplay {
    type Target;

    fn plan(&self) -> &offscreen::Plan;
    fn selection(&self) -> &retained::Plan;
    fn transient(&mut self, bytes: u64) -> Result<(), GpuError>;
    fn initialize_sources(
        &mut self,
        pending: &[DeferredComposite<'_, Self::Target>],
    ) -> Result<(), GpuError>;
    fn composite_sources(
        &mut self,
        drawing: &FrameDrawing,
        target: &Self::Target,
        pending: &[DeferredComposite<'_, Self::Target>],
    ) -> Result<(), GpuError>;
    /// Write one image batch or one ordinary draw, returning the number of commands used.
    fn draw_parent(
        &mut self,
        current: &Stream<'_, Self::Target>,
        target: &Self::Target,
        start: usize,
        end: usize,
    ) -> Result<usize, GpuError>;
    fn recycle_source(&mut self, source: Self::Target) -> Result<(), GpuError>;

    fn defer_composite<'a>(
        &mut self,
        current: &mut Stream<'a, Self::Target>,
        item: DeferredComposite<'a, Self::Target>,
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
        while let Some(step) = self
            .plan()
            .next_parent(current.cursor.commands, &mut cursor)
        {
            match step {
                offscreen::ParentStep::Sources(range) => {
                    self.composite_sources(current.cursor.drawing, target, &pending[range])?;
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
