//! Decode upload-only YCoCg BC3 once; ordinary paint sees an sRGB RGBA8 image.
use super::{Budgets, GpuError, native, ownership, programs};
use reel_core::texture::{TextureDescriptor, TextureStorageLayout};

/// The upload flight owns these native readers and their budget until its fence.
pub(super) struct Input {
    texture: native::Texture,
    framebuffer: native::Framebuffer,
    pub(super) storage: ownership::NativeTicket,
}

pub(super) fn input_bytes(descriptor: TextureDescriptor) -> Result<u64, GpuError> {
    Ok(native::mip_texture_layout(
        descriptor.layout.storage_size,
        native::TextureFormat::Bc3Rgba,
        1,
    )?
    .bytes as u64)
}

impl Input {
    pub(super) fn new(
        gpu: &ownership::Device,
        budgets: &Budgets,
        limit: u64,
        descriptor: TextureDescriptor,
        bytes: &[u8],
        target: &native::Texture,
    ) -> Result<Self, GpuError> {
        let size = input_bytes(descriptor)?;
        let ticket =
            super::resources::reserve(&budgets.resources, size, limit, "YCoCg decode input")?;
        let storage = gpu.ticket(ticket);
        let texture = gpu.create_mip_texture(
            descriptor.layout.storage_size,
            native::TextureFormat::Bc3Rgba,
            1,
            native::TextureMemory::Main,
        )?;
        let framebuffer = gpu.framebuffer(target)?;
        match descriptor.storage_layout {
            TextureStorageLayout::Linear => gpu.upload_bc_texture(&texture, bytes)?,
            TextureStorageLayout::GxmBcMorton => gpu.upload_bc_morton_texture(&texture, bytes)?,
        }
        Ok(Self {
            texture,
            framebuffer,
            storage,
        })
    }

    pub(super) fn submit(
        &self,
        gpu: &ownership::Device,
        programs: &programs::Programs,
    ) -> Result<(), GpuError> {
        programs.decode_ycocg(gpu, &self.texture, &self.framebuffer)
    }
}
