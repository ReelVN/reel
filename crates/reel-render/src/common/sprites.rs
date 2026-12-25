//! Both backends expand the same ordered sprite stream into common image quads.
use super::{
    GpuError,
    mesh::{ImagePaint, ImageSampling, Mesh},
};
use reel_core::{image_coverage::ImageCoverage, texture::TextureLayout};
use reel_ui::{
    frame::{FrameSprites, RecordLocation},
    kurbo::{Affine, Rect},
    peniko::{Extend, ImageQuality},
};
impl Mesh {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn sprites(
        &mut self,
        batch: &FrameSprites,
        outer: Affine,
        layout: TextureLayout,
        uv: Affine,
        coverage: Option<&ImageCoverage>,
        size: [u32; 2],
        atlas: bool,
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
        let [_, _, _, _, x, y] = uv.as_coeffs();
        let sampling =
            ImageSampling::for_image(batch.brush.image.source_rect, layout, [x, y], repeat, atlas);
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
            for bounds in super::image_coverage::quads(
                batch.bounds,
                &batch.brush,
                Affine::IDENTITY,
                transform,
                layout,
                coverage,
            )
            .iter()
            {
                self.image_quad(
                    bounds,
                    transform,
                    uv,
                    size,
                    ImagePaint { color, sampling },
                    at,
                )?;
            }
        }
        Ok(())
    }
}
