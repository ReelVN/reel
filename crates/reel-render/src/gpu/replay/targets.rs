//! Acquire and recycle physical scratch targets under the current frame budget.
use super::*;

impl Context<'_> {
    pub(in crate::gpu) fn target(&mut self) -> Result<Target, GpuError> {
        self.target_for(self.state.size, false)
    }
    pub(in crate::gpu) fn coverage_target(&mut self) -> Result<Target, GpuError> {
        self.target_for(self.state.size, true)
    }
    pub(in crate::gpu) fn target_for(
        &mut self,
        size: [u32; 2],
        coverage: bool,
    ) -> Result<Target, GpuError> {
        self.flush_draws()?;
        let quality = if coverage {
            self.coverage_quality.expect("admitted coverage format")
        } else {
            self.quality
        };
        let mut target = if let Some(index) = self.available_targets.iter().rposition(|target| {
            target.storage_size() == size && target.texture.format() == quality.format
        }) {
            self.available_targets.swap_remove(index)
        } else {
            let cost = target_bytes(size, quality)?;
            self.target_bytes = self
                .target_bytes
                .checked_add(cost)
                .ok_or(GpuError::InvalidSize)?;
            if self.target_bytes > self.gpu.limits.target_bytes {
                return Err(GpuError::Budget {
                    domain: "targets",
                    category: Some(reel_core::budget::Domain::Target),
                    requested: self.target_bytes,
                    available: self.gpu.limits.target_bytes,
                });
            }
            self.target_allocations
                .get(self.gpu, size, quality, self.budgets, cost)?
        };
        target.size = size;
        self.target_writes.begin(target.slot);
        Ok(target)
    }
    pub(in crate::gpu) fn ensure_sampled(&mut self, source: &wgpu::TextureView) {
        if let Some(slot) = self
            .target_allocations
            .slots
            .iter()
            .position(|a| a.target.view == *source)
            && self.target_writes.take(slot)
        {
            let target = &self.target_allocations.slots[slot].target;
            let _pass = self.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("initialize empty source"),
                color_attachments: &[Some(target.attachment(true))],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                multiview_mask: None,
                occlusion_query_set: None,
            });
        }
    }
    /// All reads have been encoded before recycling. Later passes can overwrite
    /// the texture, but its reservation remains live through queue completion.
    pub(super) fn recycle_target(&mut self, target: Target) -> Result<(), GpuError> {
        if target.is_pinned() {
            return Ok(());
        }
        self.available_targets.push(target);
        Ok(())
    }
}
