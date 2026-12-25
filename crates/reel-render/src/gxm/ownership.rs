//! Native storage retains its budget ownership after a terminal driver failure.
use super::{GpuError, native, native_error};
use reel_core::budget::{BudgetPool, Domain};
use std::{cell::RefCell, ops::Deref, rc::Rc, sync::Arc};

#[derive(Clone)]
pub(super) struct Device {
    native: native::Context,
    pub pool: BudgetPool,
    fault: Rc<RefCell<Option<Arc<native::DeviceFault>>>>,
}
impl Device {
    #[inline]
    pub fn draw(&self, draw: native::Draw<'_>) -> Result<(), native::Error> {
        #[cfg(feature = "profiling")]
        if crate::profiling::serial_effect_timing() {
            let storage = self.attachment_size(draw.target);
            let [_, _, w, h] = draw.scissor.unwrap_or([0, 0, draw.size[0], draw.size[1]]);
            let references = u64::from(draw.range.end - draw.range.start);
            return self.serial_pass(
                "draw",
                draw.size,
                storage,
                u64::from(w) * u64::from(h),
                references,
                |context| context.draw(draw),
            );
        }
        self.native.draw(draw)
    }

    #[inline]
    pub fn clear(&self, target: native::Target<'_>, color: [f32; 4]) -> Result<(), native::Error> {
        #[cfg(feature = "profiling")]
        if crate::profiling::serial_effect_timing() {
            let size = self.attachment_size(target);
            let pixels = u64::from(size[0]) * u64::from(size[1]);
            return self.serial_pass("clear", size, size, pixels, 3, |context| {
                context.clear(target, color)
            });
        }
        self.native.clear(target, color)
    }

    #[inline]
    pub fn draw_filtered(
        &self,
        draw: native::Draw<'_>,
        filter: native::TextureFilter,
        #[cfg(feature = "profiling")] label: &'static str,
    ) -> Result<(), native::Error> {
        #[cfg(feature = "profiling")]
        if crate::profiling::serial_effect_timing() {
            let storage = self.attachment_size(draw.target);
            let scissor = draw.scissor.unwrap_or([0, 0, draw.size[0], draw.size[1]]);
            let extent = [0, 1].map(|axis| draw.size[axis].min(storage[axis]));
            let covered = [0, 1].map(|axis| {
                scissor[axis]
                    .saturating_add(scissor[axis + 2])
                    .min(extent[axis])
                    .saturating_sub(scissor[axis].min(extent[axis]))
            });
            let pixels = u64::from(covered[0]) * u64::from(covered[1]);
            let instances = draw.instances.as_ref().map_or(1, |instances| {
                instances.range.end.saturating_sub(instances.range.start)
            });
            let references =
                u64::from(draw.range.end.saturating_sub(draw.range.start)) * u64::from(instances);
            return self.serial_pass(label, draw.size, storage, pixels, references, |context| {
                context.draw_filtered(draw, filter)
            });
        }
        self.native.draw_filtered(draw, filter)
    }

    #[cfg(feature = "profiling")]
    fn attachment_size(&self, target: native::Target<'_>) -> [u32; 2] {
        match target {
            native::Target::Screen => self.native.output_size(),
            native::Target::Framebuffer(framebuffer) => framebuffer.size(),
        }
    }

    #[cfg(feature = "profiling")]
    fn serial_pass(
        &self,
        label: &'static str,
        viewport: [u32; 2],
        storage: [u32; 2],
        scissor_pixels: u64,
        geometry_references: u64,
        operation: impl FnOnce(&native::Context) -> Result<(), native::Error>,
    ) -> Result<(), native::Error> {
        use std::time::Instant;
        let prior = Instant::now();
        self.native.finish()?;
        let prior_drain_us = prior.elapsed().as_micros() as u64;
        let submit = Instant::now();
        operation(&self.native)?;
        let submit_wall_us = submit.elapsed().as_micros() as u64;
        let completion = Instant::now();
        self.native.finish()?;
        let completion_drain_us = completion.elapsed().as_micros() as u64;
        crate::profiling::record_serial_pass(crate::profiling::SerialPassTiming {
            label,
            calls: 1,
            viewport_pixels: u64::from(viewport[0]) * u64::from(viewport[1]),
            storage_pixels: u64::from(storage[0]) * u64::from(storage[1]),
            scissor_pixels,
            geometry_references,
            prior_drain_us,
            submit_wall_us,
            completion_drain_us,
            max_completion_drain_us: completion_drain_us,
        });
        Ok(())
    }

    pub fn new(native: native::Context, pool: BudgetPool) -> Self {
        Self {
            native,
            pool,
            fault: Default::default(),
        }
    }
    pub fn check(&self) -> Result<(), GpuError> {
        self.fault.borrow().as_ref().map_or(Ok(()), |fault| {
            Err(native_error(native::Error::Terminal(fault.clone())))
        })
    }
    pub fn refresh(&self) -> bool {
        if self.fault.borrow().is_none() {
            *self.fault.borrow_mut() = self.native.terminal_fault();
        }
        self.fault.borrow().is_some()
    }
    pub fn reserve(&self, domain: Domain, bytes: u64, label: &'static str) -> Result<(), GpuError> {
        self.pool
            .try_reserve(domain, bytes)
            .map_err(|_| GpuError::Pressure {
                domain: label,
                category: Some(domain),
                requested: bytes,
                available: self.pool.available(domain),
            })
    }
    /// A terminal driver failure leaves the backing allocation unavailable until teardown.
    pub fn release(&self, domain: Domain, bytes: u64) {
        if bytes != 0 && !self.refresh() {
            self.pool.release(domain, bytes)
        }
    }
    pub fn close(self) -> Result<(), (native::Context, native::Error)> {
        self.native.close()
    }
}
impl Deref for Device {
    type Target = native::Context;
    fn deref(&self) -> &Self::Target {
        &self.native
    }
}
