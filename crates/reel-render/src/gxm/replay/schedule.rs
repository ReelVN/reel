//! Execute admitted parent operations in original order after their sources.
use super::*;

impl Context<'_> {
    fn combine_views(
        &mut self,
        drawing: &FrameDrawing,
        target: &Target,
        pending: &[DeferredComposite<'_>],
    ) -> Result<(), GpuError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::CompositeBatch);
        let scissor = self.scissor;
        let size = self.size;
        let mesh_clip = self.mesh_clip;
        for item in pending {
            self.scissor = item.scissor;
            self.size = item.size;
            self.mesh_clip = item.mesh_clip;
            match item.paint {
                DeferredPaint::Effect(terminal) => {
                    self.terminal_effect(drawing, target, &item.source, terminal, None)?;
                }
                DeferredPaint::View {
                    view,
                    composite,
                    invert,
                } => {
                    self.combine_view(target, &item.source, view, composite, invert)?;
                }
                DeferredPaint::Full { composite, invert } => {
                    self.combine_group(
                        target,
                        &item.source,
                        None,
                        GroupPaint {
                            composite,
                            invert,
                            image_mask: None,
                        },
                    )?;
                }
            }
        }
        self.scissor = scissor;
        self.size = size;
        self.mesh_clip = mesh_clip;
        Ok(())
    }
}

impl ParentReplay for Context<'_> {
    type Target = Target;

    fn plan(&self) -> &crate::common::offscreen::Plan {
        &self.offscreen
    }

    fn selection(&self) -> &crate::common::retained::Plan {
        &self.selection
    }

    fn transient(&mut self, bytes: u64) -> Result<(), GpuError> {
        Context::transient(self, bytes)
    }

    fn initialize_sources(&mut self, pending: &[DeferredComposite<'_>]) -> Result<(), GpuError> {
        // Initialize empty sources before the parent phase starts writing.
        for item in pending {
            self.ensure_sampled(&item.source.view)?;
        }
        Ok(())
    }

    fn composite_sources(
        &mut self,
        drawing: &FrameDrawing,
        target: &Target,
        pending: &[DeferredComposite<'_>],
    ) -> Result<(), GpuError> {
        self.combine_views(drawing, target, pending)
    }

    fn draw_parent(
        &mut self,
        current: &Stream<'_>,
        target: &Target,
        start: usize,
        end: usize,
    ) -> Result<usize, GpuError> {
        self.scissor = current.scopes.last().scissor;
        self.mesh_clip = current.scopes.last().mesh_clip;
        let command = current.cursor.commands.at(start);
        let FrameOp::Draw(draw) = command.op else {
            unreachable!("planned parent draw")
        };
        self.at = Some(command.origin.at);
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
