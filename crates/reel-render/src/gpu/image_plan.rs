//! WGPU storage costs for the shared CPU-only image demand.
use super::{GpuError, resources};
use crate::common::image_plan;
use reel_ui::{
    frame::{RecordLocation, RenderFrame},
    peniko::ImageFormat,
    resources::{ColorEncoding, ResourceLease, ResourceView},
};

pub(super) struct Required<'a> {
    pub(super) source: &'a ResourceLease,
    pub(super) at: RecordLocation,
    pub(super) resident: u64,
    pub(super) staging: u64,
    pub(super) minimum_staging: u64,
    pub(super) raster_format: Option<wgpu::TextureFormat>,
    pub(super) texture: Option<crate::common::resources::TextureUploadLayout>,
}
pub(super) struct Plan<'a> {
    pub(super) images: Vec<Required<'a>>,
    pub(super) aliases: Vec<image_plan::Alias<'a>>,
    pub(super) masks: Vec<image_plan::Mask<'a>>,
}
pub(super) fn collect<'a>(
    frames: impl Iterator<Item = &'a RenderFrame>,
    max_dimension: u32,
    capture: bool,
    selection: &crate::common::retained::Plan,
) -> Result<Plan<'a>, GpuError> {
    let plan = image_plan::collect(frames, max_dimension, capture, selection)?;
    let images = plan
        .images
        .into_iter()
        .map(|item| {
            let texture = item
                .texture
                .map(|upload| {
                    resources::texture_upload_layout(
                        item.source.texture_descriptor().expect("planned texture"),
                        upload,
                    )
                })
                .transpose()?;
            let mut raster_format = None;
            let (resident, staging, minimum_staging) = if let Some(upload) = texture {
                let (resident, staging) = resources::texture_costs(upload);
                (resident, staging, resources::texture_row_bytes(upload))
            } else if let Some(image) = item.source.image_descriptor() {
                let format = if image.format == ImageFormat::Rgba8
                    && image.encoding == ColorEncoding::Srgb
                    && item
                        .source
                        .image_coverage()
                        .is_some_and(|coverage| coverage.is_opaque())
                {
                    wgpu::TextureFormat::Rgba8UnormSrgb
                } else {
                    wgpu::TextureFormat::Rgba16Float
                };
                raster_format = Some(format);
                let resident = u64::from(image.width)
                    * u64::from(image.height)
                    * u64::from(format.block_copy_size(None).unwrap());
                let row = resources::raster_row_bytes(image.width, format);
                (resident, row * u64::from(image.height), row)
            } else if let ResourceView::Yuv420(image) = item.source.view() {
                let (resident, staging) = super::video::costs(image);
                (resident, staging, staging)
            } else {
                unreachable!("common image demand validates resource kinds")
            };
            Ok(Required {
                source: item.source,
                at: item.at,
                resident,
                staging,
                minimum_staging,
                raster_format,
                texture,
            })
        })
        .collect::<Result<_, GpuError>>()?;
    Ok(Plan {
        images,
        aliases: plan.aliases,
        masks: plan.masks,
    })
}
