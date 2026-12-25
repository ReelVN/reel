//! Both backends expand the same ordered sprite stream into common image quads.
use super::{
    GpuError,
    mesh::{ImagePaint, ImageSampling, Mesh},
};
use reel_core::texture::ImageLayout;
use reel_ui::{
    frame::{FrameSprites, RecordLocation},
    kurbo::{Affine, Rect},
    peniko::{Extend, ImageQuality},
};
impl Mesh {
    pub(crate) fn sprites(
        &mut self,
        batch: &FrameSprites,
        outer: Affine,
        layout: ImageLayout,
        uv: Affine,
        size: [u32; 2],
        at: RecordLocation,
    ) -> Result<(), GpuError> {
        if batch.brush.sampler.quality == ImageQuality::High
            || batch.brush.sampler.x_extend == Extend::Reflect
            || batch.brush.sampler.y_extend == Extend::Reflect
        {
            return Err(GpuError::Unsupported {
                at,
                record: "sprite image sampling",
            });
        }
        let repeat = [
            batch.brush.sampler.x_extend == Extend::Repeat,
            batch.brush.sampler.y_extend == Extend::Repeat,
        ];
        let sampling=ImageSampling::for_image(batch.brush.image.source_rect,layout,repeat);
        let outer = outer * batch.transform;
        let viewport = Rect::new(0., 0., f64::from(size[0]), f64::from(size[1]));
        for instance in &batch.instances {
            if instance.alpha <= 0. || !instance.has_area() {
                continue;
            }
            let transform = outer * instance.transform(batch.bounds);
            let visible = transform
                .transform_rect_bbox(batch.bounds)
                .inflate(1., 1.)
                .intersect(viewport);
            if visible.width() <= 0. || visible.height() <= 0. {
                continue;
            }
            let alpha = instance.alpha * batch.composite.alpha * batch.brush.sampler.alpha;
            let color = batch.brush.image.color.map(|c| c * alpha);
            self.image_quad(
                batch.bounds,
                    transform,
                    uv,
                    size,
                    ImagePaint { color, sampling },
                    at,
                )?;
        }
        Ok(())
    }
}
