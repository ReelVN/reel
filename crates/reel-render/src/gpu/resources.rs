use super::{Gpu, GpuError};
use crate::common::mesh::ImageSampling;
use crate::common::resources::rgba8;
use reel_core::budget::{BudgetPool, Domain};
use reel_core::profile::{Phase, Scope};
use reel_core::texture::ImageLayout;
use reel_ui::frame::RecordLocation;
use reel_ui::resources::{ColorEncoding, ResourceLease, ResourceWeak};

use std::sync::{
    Arc,
    atomic::{AtomicU8, Ordering},
};

pub struct Image {
    pub view: wgpu::TextureView,
    pub(super) brush: super::draw::BrushCache,
    pub(super) texture: wgpu::Texture,
    pub size: [u32; 2],
    pub(super) layout: ImageLayout,
    pub(super) encoding: ColorEncoding,
    pub(super) yuv: Option<super::video::Planes>,
    pub(super) pool: Option<BudgetPool>,
    pub(super) bytes: u64,
    pub(super) source: Option<ResourceWeak>,
    pub(super) reuse_count: u8,
    pub(super) discard_pending: std::sync::atomic::AtomicBool,
}
pub(super) fn reserve_texture(pool: &BudgetPool, bytes: u64) -> Result<(), GpuError> {
    pool.try_reserve(Domain::Texture, bytes)
        .map_err(|_| GpuError::Pressure {
            domain: "textures",
            category: Some(Domain::Texture),
            requested: bytes,
            available: pool.available(Domain::Texture),
        })
}
impl Drop for Image {
    fn drop(&mut self) {
        if let Some(pool) = &self.pool {
            pool.release(Domain::Texture, self.bytes)
        }
    }
}
impl Image {
    pub(super) fn allocate(
        pool: &BudgetPool,
        bytes: u64,
        create: impl FnOnce() -> Result<Self, GpuError>,
    ) -> Result<Self, GpuError> {
        if bytes == 0 {
            return create();
        }
        reserve_texture(pool, bytes)?;
        match create() {
            Ok(mut image) => {
                image.pool = Some(pool.clone());
                image.bytes = bytes;
                Ok(image)
            }
            Err(e) => {
                pool.release(Domain::Texture, bytes);
                Err(e)
            }
        }
    }
    pub(super) fn brush_cache(&self) -> &super::draw::BrushCache {
        &self.brush
    }

    pub(super) fn uv_transform(&self) -> reel_ui::kurbo::Affine {
        let [x, y] = self.layout.uv_scale();
        let [ox, oy] = self.layout.uv_origin();
        reel_ui::kurbo::Affine::translate((ox, oy))
            * reel_ui::kurbo::Affine::scale_non_uniform(x, y)
    }
    pub(super) fn sampling(
        &self,
        source: Option<reel_ui::kurbo::Rect>,
        repeat: [bool; 2],
    ) -> ImageSampling {
        ImageSampling::for_image(source, self.layout, repeat)
    }
}

pub(super) fn image_rows(
    gpu: &Gpu,
    encoder: &mut wgpu::CommandEncoder,
    source: (&ResourceLease, &reel_ui::resources::ResourcePixels),
    at: RecordLocation,
    target: &Image,
    rows: std::ops::Range<u32>,
    staging: super::upload::Span<'_>,
) -> Result<(), GpuError> {
    let (lease, pixels) = source;
    let Some(image) = lease.image_descriptor() else {
        return Err(GpuError::Unsupported {
            at,
            record: "non-image resource",
        });
    };
    gpu.check()?;
    let size = target.size;
    let row = row_bytes(size[0]) as u32;
    let height = rows.end - rows.start;
    let srgb = image.encoding == ColorEncoding::Srgb;
    let _transfer = Scope::new(Phase::ImageTransfer);
    {
        let _timing = Scope::new(Phase::ImageConvert);
        let packed = size[0] as usize * 4;
        let first = rows.start as usize * packed;
        let mut mapped = staging
            .buffer
            .slice(staging.offset..staging.offset + u64::from(row) * u64::from(height))
            .get_mapped_range_mut()
            .map_err(|e| GpuError::Device(e.to_string()))?;
        let mut output = mapped.slice(..);
        let mut scratch = [[0u8; 4]; 128];
        for (y, src) in pixels.bytes()[first..first + height as usize * packed]
            .chunks_exact(packed)
            .enumerate()
        {
            let mut start = y * row as usize;
            for chunk in src.as_chunks::<4>().0.chunks(scratch.len()) {
                let block = &mut scratch[..chunk.len()];
                for (pixel, rgba) in block.iter_mut().zip(chunk) {
                    *pixel = rgba8(rgba, image.encoding, image.alpha_type, srgb);
                }
                let data = bytemuck::cast_slice(block);
                output
                    .slice(start..start + data.len())
                    .copy_from_slice(data);
                start += data.len();
            }
        }
    }
    encoder.copy_buffer_to_texture(
        wgpu::TexelCopyBufferInfo {
            buffer: staging.buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: staging.offset,
                bytes_per_row: Some(row),
                rows_per_image: None,
            },
        },
        wgpu::TexelCopyTextureInfo {
            texture: &target.texture,
            mip_level: 0,
            origin: wgpu::Origin3d {
                x: 0,
                y: rows.start,
                z: 0,
            },
            aspect: wgpu::TextureAspect::All,
        },
        wgpu::Extent3d {
            width: size[0],
            height,
            depth_or_array_layers: 1,
        },
    );
    Ok(())
}

pub(super) fn row_bytes(width: u32) -> u64 {
    (u64::from(width) * 4).next_multiple_of(256)
}

/// Choose whole source rows without allocating a full-image staging buffer.
pub(super) fn rows_per_upload(height: u32, first: u32, available: u64, row_bytes: u64) -> u32 {
    (available / row_bytes).min(u64::from(height - first)) as u32
}
pub(super) struct WhiteTexture {
    pub(super) view: wgpu::TextureView,
    pub(super) brush: super::draw::BrushCache,
    initialization: Arc<WhiteInitialization>,
}
// The callback owns the physical allocation until initialization completes.
struct WhiteInitialization {
    pool: BudgetPool,
    state: AtomicU8,
}
impl Drop for WhiteInitialization {
    fn drop(&mut self) {
        self.pool.release(Domain::Texture, WhiteTexture::BYTES)
    }
}
impl WhiteTexture {
    pub(super) const BYTES: u64 = 4;
    const INITIALIZING: u8 = 0;
    const COMPLETE: u8 = 1;
    const OBSERVED: u8 = 2;

    pub(super) fn new(gpu: &Gpu, pool: &BudgetPool) -> Result<Arc<Self>, GpuError> {
        gpu.check()?;
        reserve_texture(pool, Self::BYTES)?;
        let initialization = Arc::new(WhiteInitialization {
            pool: pool.clone(),
            state: AtomicU8::new(Self::INITIALIZING),
        });
        let (_, view) = create_sampled_storage(
            gpu,
            &wgpu::TextureDescriptor {
                label: Some("solid brush texture"),
                size: wgpu::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                texture_binding_view_dimension: None,
                view_formats: &[],
            },
        )?;
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("initialize solid brush texture"),
            });
        drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("initialize solid brush texture"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::WHITE),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        }));
        // Every render submission uses the same queue. Initialization stays
        // ordered even if the first frame using this view is abandoned.
        let texture = Arc::new(Self {
            view,
            brush: Default::default(),
            initialization,
        });
        gpu.submit(encoder);
        let pending = texture.initialization.clone();
        gpu.queue.on_submitted_work_done(move || {
            pending.state.store(Self::COMPLETE, Ordering::Release);
        });
        gpu.check()?;
        Ok(texture)
    }

    pub(super) fn initialization_pending(&self) -> bool {
        self.initialization.state.load(Ordering::Acquire) != Self::OBSERVED
    }

    pub(super) fn poll_initialization(&self) -> bool {
        self.initialization
            .state
            .compare_exchange(
                Self::COMPLETE,
                Self::OBSERVED,
                Ordering::AcqRel,
                Ordering::Relaxed,
            )
            .is_ok()
    }
}

pub(super) fn create_image(
    gpu: &Gpu,
    size: [u32; 2],
    format: wgpu::TextureFormat,
) -> Result<Image, GpuError> {
    let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::ImageTextureCreate);
    gpu.check()?;
    let (texture, view) = create_sampled_storage(
        gpu,
        &wgpu::TextureDescriptor {
            label: Some("image"),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            texture_binding_view_dimension: None,
            view_formats: &[],
        },
    )?;
    Ok(Image {
        view,
        brush: Default::default(),
        texture,
        size,
        layout: ImageLayout::identity(size),
        encoding: ColorEncoding::Linear,
        yuv: None,
        pool: None,
        bytes: 0,
        source: None,
        reuse_count: 0,
        discard_pending: std::sync::atomic::AtomicBool::new(false),
    })
}

pub(super) fn create_sampled_storage(
    gpu: &Gpu,
    descriptor: &wgpu::TextureDescriptor<'_>,
) -> Result<(wgpu::Texture, wgpu::TextureView), GpuError> {
    let texture = {
        let _timing = Scope::new(Phase::ImageNativeAllocate);
        gpu.device.create_texture(descriptor)
    };
    gpu.check()?;
    let view = {
        let _timing = Scope::new(Phase::ImageNativeView);
        texture.create_view(&Default::default())
    };
    Ok((texture, view))
}
