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
        self.composition(
            target,
            Composition {
                source,
                mask: source,
                backdrop: source,
                backdrop_origin: [0; 2],
                alpha,
                invert,
                operation: CompositeOperation::SourceOver,
                blend: 0,
                expression: None,
                source_origin: view.origin(),
            },
        )
    }
}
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
            if let Some((effect, transform, at)) = item.effect {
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
                continue;
            }
            let composite = reel_ui::frame::GroupComposite {
                alpha: item.opacity,
                blend: item.blend,
            };
            if let Some(view) = item.view {
                if item.blend == Default::default() {
                    self.combine_view(target, &item.source, view, item.opacity, item.invert)?;
                } else {
                    self.combine_cropped(target, &item.source, view, composite, item.invert)?;
                }
            } else {
                self.combine_group(
                    target,
                    &item.source,
                    &item.source,
                    GroupPaint {
                        source_origin: [0; 2],
                        composite,
                        invert: item.invert,
                        operation: CompositeOperation::SourceOver,
                        image_mask: None,
                    },
                )?;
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
    type Operation = CompositeOperation;
    type Blend = reel_ui::frame::BlendMode;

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
        let command = &current.commands[start];
        let FrameOp::Draw(draw) = &command.op else {
            unreachable!("planned parent draw")
        };
        self.at = Some(command.origin.at);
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
