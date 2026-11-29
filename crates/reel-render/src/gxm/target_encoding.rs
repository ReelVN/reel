//! Reuse one pixel allocation with explicit linear and encoded output views.
use super::{GpuError, native, ownership};
use std::cell::OnceCell;

pub(super) struct Views {
    pub(super) linear: (native::Texture, native::Framebuffer),
    encoded: OnceCell<(native::Texture, native::Framebuffer)>,
}

impl Views {
    pub(super) fn new(texture: native::Texture, framebuffer: native::Framebuffer) -> Self {
        Self {
            linear: (texture, framebuffer),
            encoded: OnceCell::new(),
        }
    }

    pub(super) fn select(
        &self,
        gpu: &ownership::Device,
        encoding: native::SurfaceEncoding,
    ) -> Result<(native::Texture, native::Framebuffer), GpuError> {
        if encoding == native::SurfaceEncoding::Linear {
            return Ok(self.linear.clone());
        }
        if self.encoded.get().is_none() {
            let texture = gpu.srgb_texture_view(&self.linear.0)?;
            let framebuffer =
                gpu.framebuffer_encoded(&self.linear.0, native::SurfaceEncoding::Srgb)?;
            assert!(
                self.encoded.set((texture, framebuffer)).is_ok(),
                "single-threaded target views"
            );
        }
        Ok(self.encoded.get().unwrap().clone())
    }
}
