//! Queue-ordered scratch allocation and initialization for GXM replay.
use super::{GpuError, native, replay::Context, resources::Target};
impl Context<'_> {
    pub fn target(&mut self) -> Result<Target, GpuError> {
        self.target_for(self.state.size, false)
    }
    pub fn coverage_target(&mut self) -> Result<Target, GpuError> {
        self.target_for(self.state.size, true)
    }
    pub(super) fn clip_target(&mut self, scalar: bool) -> Result<Target, GpuError> {
        self.target_for(self.state.size, scalar)
    }
    pub(super) fn target_for(
        &mut self,
        size: [u32; 2],
        coverage: bool,
    ) -> Result<Target, GpuError> {
        self.flush_draws()?;
        let format = if coverage {
            native::TargetFormat::Coverage8
        } else {
            native::TargetFormat::Rgba8
        };
        let layout = crate::gxm::target_storage().layout(size, format)?;
        let matches = |target: &Target| {
            let color = matches!(
                target.view.format(),
                native::TextureFormat::Rgba8 | native::TextureFormat::SrgbRgba8
            );
            target.view.size() == size
                && (if coverage {
                    target.view.format() == native::TextureFormat::Coverage8
                } else {
                    color
                })
                && target.view.target_storage() == Some(layout.storage)
        };
        let mut target = if let Some(index) = self.available_targets.iter().rposition(matches) {
            self.available_targets.swap_remove(index)
        } else {
            self.target_bytes = self
                .target_bytes
                .checked_add(layout.texture_bytes)
                .ok_or(GpuError::InvalidSize)?;
            if self.target_bytes > self.limits.target_bytes {
                return Err(GpuError::Budget {
                    domain: "offscreen targets",
                    category: Some(reel_core::budget::Domain::Target),
                    requested: self.target_bytes,
                    available: self.limits.target_bytes,
                });
            }
            let mut target = if let Some(target) = self
                .target_cache
                .take(size, |target| matches(target) && !target.is_pinned())
            {
                target
            } else {
                loop {
                    match Target::new(self.gpu, size, format, layout.storage) {
                        Err(error)
                            if error.is_memory_pressure()
                                && self.target_cache.evict(Target::cache_only) =>
                        {
                            continue;
                        }
                        result => break result?,
                    }
                }
            };
            target.slot = self.targets.len();
            self.targets.push(target.clone());
            target
        };
        target.set_encoding(self.gpu, native::SurfaceEncoding::Linear)?;
        self.targets[target.slot] = target.clone();
        self.target_writes.begin(target.slot);
        Ok(target)
    }
    pub(super) fn ensure_target(&mut self, target: &Target) -> Result<(), GpuError> {
        self.initialize_target(target, None)
    }
    pub(super) fn initialize_target(
        &mut self,
        target: &Target,
        overwrite: Option<crate::common::target_writes::FullOverwrite>,
    ) -> Result<(), GpuError> {
        if self.target_writes.write(target.slot, overwrite) {
            self.gpu
                .clear(native::Target::Framebuffer(&target.framebuffer), [0.; 4])?;
        }
        Ok(())
    }
    pub(super) fn ensure_sampled(&mut self, source: &native::Texture) -> Result<(), GpuError> {
        if let Some(slot) = self
            .targets
            .iter()
            .position(|target| target.view == *source)
            && self.target_writes.take(slot)
        {
            self.gpu.clear(
                native::Target::Framebuffer(&self.targets[slot].framebuffer),
                [0.; 4],
            )?;
        }
        Ok(())
    }
    pub(super) fn recycle_target(&mut self, target: Target) -> Result<(), GpuError> {
        if !target.is_pinned() {
            self.available_targets.push(target);
        }
        Ok(())
    }
}
