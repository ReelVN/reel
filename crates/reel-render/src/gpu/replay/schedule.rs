//! Execute admitted parent operations in original order after their sources.
use super::*;

impl Context<'_> {
    fn combine_views(
        &mut self,
        drawing: &FrameDrawing,
        target: &Target,
        pending: &[DeferredComposite<'_>],
    ) -> Result<(), GpuError> {
        let saved = (self.state.size, self.state.scissor, self.state.mesh_clip);
        let mut next = 0;
        while next < pending.len() {
            let item = &pending[next];
            if let DeferredPaint::Effect(terminal) = item.paint {
                self.state.size = item.size;
                self.state.scissor = item.scissor;
                self.state.mesh_clip = item.mesh_clip;
                self.terminal_effect(drawing, target, &item.source, terminal, None)?;
                next += 1;
            } else {
                let end = next
                    + pending[next..]
                        .iter()
                        .position(|item| matches!(item.paint, DeferredPaint::Effect(_)))
                        .unwrap_or(pending.len() - next);
                self.combine_plain_views(target, &pending[next..end])?;
                next = end;
            }
        }
        (self.state.size, self.state.scissor, self.state.mesh_clip) = saved;
        Ok(())
    }

    fn combine_plain_views(
        &mut self,
        target: &Target,
        pending: &[DeferredComposite<'_>],
    ) -> Result<(), GpuError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::CompositeBatch);
        self.flush_draws()?;
        let clear = self.target_writes.take(target.slot);
        self.pipelines.composite_batch(
            &mut self.uniforms,
            &mut self.encoder,
            target,
            clear,
            pending.iter().map(|item| {
                let DeferredPaint::View {
                    view,
                    composite,
                    invert,
                } = item.paint
                else {
                    unreachable!("ordinary scheduled source view")
                };
                debug_assert_eq!(composite.blend, Default::default());
                (
                    super::super::pipeline::CompositeInputs {
                        source: &item.source.view,
                        mask: &item.source.view,
                        backdrop: &item.source.view,
                    },
                    super::super::pipeline::CompositeParams {
                        clear: false,
                        scissor: item.scissor,
                        opacity: composite.alpha,
                        invert,
                        operation: CompositeOperation::SourceOver,
                        blend: 0,
                        source_origin: view.map_or([0; 2], |v| v.origin()),
                        backdrop_origin: [0; 2],
                    },
                )
            }),
        )?;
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
        self.flush_draws()?;
        for item in pending {
            self.ensure_sampled(&item.source.view);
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
        let FrameOp::Draw(draw) = &command.op else {
            unreachable!("planned parent draw")
        };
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
