//! One load-time YCoCg pass. The cached image uses ordinary sRGB sampling.
use super::{Gpu, GpuError, Quality, pipeline, resources};
use reel_core::texture::{TextureDescriptor, TextureFormat};

pub(super) struct Decoder {
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
}

impl Decoder {
    fn new(gpu: &Gpu) -> Self {
        let layout = gpu
            .device
            .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("YCoCg input"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                }],
            });
        let pipeline = pipeline::pipeline_entry(
            &gpu.device,
            Quality {
                format: wgpu::TextureFormat::Rgba8Unorm,
                samples: 1,
                degraded: false,
            },
            &layout,
            include_str!("shaders/image_decode.wgsl"),
            false,
            pipeline::FragmentOutput {
                entry: "fragment",
                blend: None,
            },
            #[cfg(test)]
            None,
        );
        Self { pipeline, layout }
    }
}

pub(super) fn decode(
    gpu: &Gpu,
    encoder: &mut wgpu::CommandEncoder,
    source: &resources::Image,
    descriptor: TextureDescriptor,
) -> Result<resources::Image, GpuError> {
    let sampled = descriptor
        .sampled_descriptor()
        .map_err(|_| GpuError::InvalidSize)?;
    let size = sampled.layout.storage_size;
    #[cfg(test)]
    gpu.upload_creations
        .textures
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let (texture, target) = resources::create_sampled_storage(
        gpu,
        &wgpu::TextureDescriptor {
            label: Some("decoded YCoCg sRGB cache"),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[wgpu::TextureFormat::Rgba8UnormSrgb],
        },
    )?;
    let view = texture.create_view(&wgpu::TextureViewDescriptor {
        format: Some(wgpu::TextureFormat::Rgba8UnormSrgb),
        ..Default::default()
    });
    let decoder = gpu.image_decoder.get_or_init(|| Decoder::new(gpu));
    let group = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("YCoCg source"),
        layout: &decoder.layout,
        entries: &[wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&source.view),
        }],
    });
    {
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("decode YCoCg once"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &target,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&decoder.pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.draw(0..3, 0..1);
        #[cfg(test)]
        gpu.upload_creations
            .image_decodes
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    gpu.check()?;
    Ok(resources::Image {
        view,
        texture,
        size,
        layout: sampled.layout,
        origin: [0; 2],
        texture_format: Some(TextureFormat::SrgbRgba8),
        encoding: sampled.source_encoding,
        brush: Default::default(),
        yuv: None,
        residency: None,
        source: None,
        reuse_count: 0,
        discard_pending: Default::default(),
        backing: None,
        _view_storage: None,
    })
}
