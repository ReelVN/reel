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
        let scissor = self.state.scissor;
        let size = self.state.size;
        let mesh_clip = self.state.mesh_clip;
        for item in pending {
            self.state.scissor = item.scissor;
            self.state.size = item.size;
            self.state.mesh_clip = item.mesh_clip;
            match item.paint {
                DeferredPaint::Effect(terminal) => {
                    self.terminal_effect(drawing, target, &item.source, terminal, None)?;
                }
                DeferredPaint::View {
                    view: Some(view),
                    composite,
                    invert,
                } => {
                    self.combine_view(target, &item.source, view, composite, invert)?;
                }
                DeferredPaint::View {
                    view: None,
                    composite,
                    invert,
                } => {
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
        self.state.scissor = scissor;
        self.state.size = size;
        self.state.mesh_clip = mesh_clip;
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
            #[cfg(feature = "profiling")]
            if self
                .offscreen
                .entry(item.push)
                .is_some_and(|e| e.canonical_push.is_some())
            {
                item.source.trace_event(
                    crate::profiling::TraceKind::SourceReuse,
                    "same-frame-source",
                );
            }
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
