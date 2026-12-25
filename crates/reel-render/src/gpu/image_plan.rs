//! WGPU storage costs for the shared CPU-only image demand.
use super::{GpuError, resources};
use crate::common::image_plan;
use reel_ui::{
    frame::{RecordLocation, RenderFrame},
    resources::{ColorEncoding, ResourceLease, ResourceView},
};

pub(super) struct Required<'a> {
    pub(super) source: &'a ResourceLease,
    pub(super) at: RecordLocation,
    pub(super) resident: u64,
    pub(super) staging: u64,
    pub(super) minimum_staging: u64,
    pub(super) format: Option<wgpu::TextureFormat>,
}
pub(super) struct Plan<'a> {
    pub(super) images: Vec<Required<'a>>,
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
            let mut format = None;
            let (resident, staging, minimum_staging) =
                if let Some(image) = item.source.image_descriptor() {
                    format = Some(match image.encoding {
                        ColorEncoding::Srgb => wgpu::TextureFormat::Rgba8UnormSrgb,
                        ColorEncoding::Linear => wgpu::TextureFormat::Rgba8Unorm,
                    });
                    let [w, h] = image.layout.storage_size;
                    let row = resources::row_bytes(w);
                    (u64::from(w) * u64::from(h) * 4, row * u64::from(h), row)
                } else if let ResourceView::Yuv420(image) = item.source.view() {
                    let (resident, staging) = super::video::costs(image);
                    (resident, staging, staging)
                } else {
                    unreachable!("common image demand validates resource kinds")
                };
            Required {
                source: item.source,
                at: item.at,
                resident,
                staging,
                minimum_staging,
                format,
            }
        })
        .collect();
    Ok(Plan {
        images,
        masks: plan.masks,
    })
}
