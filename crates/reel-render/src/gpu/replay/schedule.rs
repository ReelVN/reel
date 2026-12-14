//! Execute admitted parent operations in original order after their sources.
use super::*;

impl Context<'_> {
    pub(super) fn combine_view(
        &mut self,
        target: &Target,
        source: &Target,
        view: crate::common::source_view::SourceView,
        alpha: f32,
        invert: f32,
    ) -> Result<(), GpuError> {
        self.flush_draws()?;
        if self.scissor.empty() {
            return Ok(());
        }
        self.transient(super::super::pipeline::COMPOSITE_BYTES)?;
        self.ensure_sampled(&source.view);
        self.pipelines.composite(
            self.gpu,
            &mut self.encoder,
            target,
            super::super::pipeline::CompositeInputs {
                source: &source.view,
                mask: &source.view,
                backdrop: &source.view,
            },
            super::super::pipeline::CompositeParams {
                clear: self.target_writes.take(target.slot),
                scissor: self.scissor,
                opacity: alpha,
                invert,
                operation: CompositeOperation::SourceOver,
                blend: 0,
                source_origin: view.origin(),
                backdrop_origin: [0; 2],
            },
        );
        Ok(())
    }
}
impl Context<'_> {
    fn combine_views(
        &mut self,
        drawing: &FrameDrawing,
        target: &Target,
        pending: &[DeferredComposite<'_>],
    ) -> Result<(), GpuError> {
        let saved = (self.size, self.scissor, self.mesh_clip);
        let mut next = 0;
        while next < pending.len() {
            let item = &pending[next];
            if let Some((effect, transform, at)) = item.effect {
                self.size = item.size;
                self.scissor = item.scissor;
                self.mesh_clip = item.mesh_clip;
                self.effect_into(
                    drawing,
                    effect,
                    transform,
                    &item.source,
                    target,
                    item.opacity,
                    None,
                    at,
                )?;
                next += 1;
            } else {
                let end = next
                    + pending[next..]
                        .iter()
                        .position(|item| item.effect.is_some())
                        .unwrap_or(pending.len() - next);
                self.combine_plain_views(target, &pending[next..end])?;
                next = end;
            }
        }
        (self.size, self.scissor, self.mesh_clip) = saved;
        Ok(())
    }

    fn combine_plain_views(
        &mut self,
        target: &Target,
        pending: &[DeferredComposite<'_>],
    ) -> Result<(), GpuError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::CompositeBatch);
        self.flush_draws()?;
        self.transient(super::super::pipeline::COMPOSITE_BYTES * pending.len() as u64)?;
        let clear = self.target_writes.take(target.slot);
        self.pipelines.composite_batch(
            self.gpu,
            &mut self.encoder,
            target,
            clear,
            pending.iter().map(|item| {
                (
                    super::super::pipeline::CompositeInputs {
                        source: &item.source.view,
                        mask: &item.source.view,
                        backdrop: &item.source.view,
                    },
                    super::super::pipeline::CompositeParams {
                        clear: false,
                        scissor: item.scissor,
                        opacity: item.opacity,
                        invert: item.invert,
                        operation: CompositeOperation::SourceOver,
                        blend: 0,
                        source_origin: item.view.expect("ordinary scheduled source view").origin(),
                        backdrop_origin: [0; 2],
                    },
                )
            }),
        );
        Ok(())
    }
}

impl ParentReplay for Context<'_> {
    type Target = Target;
    type Operation = CompositeOperation;
    type Blend = ();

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
        self.scissor = current.scopes.last().scissor;
        self.mesh_clip = current.scopes.last().mesh_clip;
        let command = &current.commands[start];
        let FrameOp::Draw(draw) = &command.op else {
            unreachable!("planned parent draw")
        };
        let consumed =
            self.image_batch(target, &current.commands[start..end], current.transform)?;
        if consumed > 0 {
            return Ok(consumed);
        }
        self.draw(
            current.drawing,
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
