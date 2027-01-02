//! Project ordinary draws once. Backends only supply resident images and encode the result.
use super::{GpuError, Stream};
use crate::common::{
    blurred_rect, gradient,
    mesh::{ImageSampling, Mesh},
    retained,
    recording_cache::{Reference, ShapeDependency, Shapes},
};
use reel_core::texture::ImageLayout;
use reel_ui::{
    frame::{CommandOrigin, FrameDraw, FrameGlyphRun, FrameSprites, ImageAppearance},
    imaging::Composite,
    kurbo::{Affine, Rect},
    peniko::{Brush, Extend, Fill, ImageQuality, color::LinearSrgb},
    resources::ResourceHandle,
};

pub(crate) trait ParentReplay {
    type Target;
    fn scratch(&mut self) -> &mut crate::common::target_cache::Scratch<Self::Target>;

    fn selection(&self) -> &retained::Plan;
    fn recycle_source(&mut self, source: Self::Target) -> Result<(), GpuError>;
}

pub(crate) fn uv(layout: ImageLayout) -> Affine {
    let [x, y] = layout.uv_scale();
    let [ox, oy] = layout.uv_origin();
    Affine::translate((ox, oy)) * Affine::scale_non_uniform(x, y)
}

pub(crate) type GlyphPaint = ([f32; 4], Option<gradient::Uniform>);
pub(crate) enum Primitive<'a, I> {
    Color(Reference, Option<gradient::Uniform>),
    Image(
        Reference,
        I,
        [bool; 2],
        Option<ImageAppearance>,
        ImageQuality,
    ),
    Sprites(&'a FrameSprites, I),
    Glyphs(&'a FrameGlyphRun, GlyphPaint),
}

impl<T> Stream<'_, T> {
    pub(crate) fn primitive<'a, I>(
        &self,
        draw: &'a FrameDraw,
        origin: CommandOrigin,
        shapes: &mut Shapes,
        capture: bool,
        resolve: impl Fn(ResourceHandle) -> Option<(I, ImageLayout)>,
    ) -> Result<Option<Primitive<'a, I>>, GpuError> {
        let at = origin.at;
        let outer = self.transform;
        let unsupported = |record| GpuError::Unsupported { at, record };
        let alpha = |composite: Composite| {
            if composite.blend == Composite::default().blend {
                Ok(composite.alpha)
            } else {
                Err(unsupported("blend mode"))
            }
        };
        let image =
            |handle| resolve(handle).ok_or_else(|| unsupported("image missing from upload plan"));
        let (transform, shape, fill, stroke, brush, brush_transform, composite) = match draw {
            FrameDraw::Fill {
                transform,
                shape,
                fill_rule,
                brush,
                brush_transform,
                composite,
            } => (
                *transform,
                shape,
                *fill_rule,
                None,
                brush,
                *brush_transform,
                *composite,
            ),
            FrameDraw::Stroke {
                transform,
                shape,
                stroke,
                brush,
                brush_transform,
                composite,
            } => (
                *transform,
                shape,
                Fill::NonZero,
                Some(stroke),
                brush,
                *brush_transform,
                *composite,
            ),
            FrameDraw::GlyphRun(run) => {
                let opacity = alpha(run.composite)?;
                let paint = match &run.brush {
                    Brush::Solid(c) => (
                        c.convert::<LinearSrgb>()
                            .premultiply()
                            .components
                            .map(|v| v * opacity),
                        None,
                    ),
                    Brush::Gradient(g) => {
                        let transform =
                            outer * run.transform * run.brush_transform.unwrap_or_default();
                        let Some(uniform) = gradient::uniform(g, transform, at)? else {
                            return Ok(None);
                        };
                        ([opacity; 4], Some(uniform))
                    }
                    Brush::Image(_) => return Err(unsupported("image glyph brush")),
                };
                return Ok(Some(Primitive::Glyphs(run, paint)));
            }
            FrameDraw::Sprites(batch) => {
                alpha(batch.composite)?;
                return Ok(Some(Primitive::Sprites(
                    batch,
                    image(batch.brush.image.resource)?.0,
                )));
            }
            FrameDraw::Mesh(warp) => {
                alpha(warp.composite)?;
                let brush = &warp.brush;
                let (image, layout) = image(brush.image.resource)?;
                let sampling =
                    ImageSampling::for_image(brush.image.source_rect, layout, [false; 2]);
                let mesh = Mesh::warped_image(warp, outer, self.size, uv(layout), sampling, at)?;
                return Ok(Some(Primitive::Image(
                    mesh.into(),
                    image,
                    [false; 2],
                    brush.image.appearance.map(|a| a.transformed(outer)),
                    brush.sampler.quality,
                )));
            }
            FrameDraw::External(_) => return Err(unsupported("external producer")),
            FrameDraw::BlurredRoundedRect(draw) => {
                let opacity = alpha(draw.composite)?;
                let transform = outer * draw.transform;
                if draw.std_dev <= 0. {
                    let shape = if draw.radius > 0. {
                        reel_ui::imaging::record::Geometry::RoundedRect(
                            draw.rect.to_rounded_rect(draw.radius),
                        )
                    } else {
                        reel_ui::imaging::record::Geometry::Rect(draw.rect)
                    };
                    let dependency = ShapeDependency {
                        transform,
                        size: self.size,
                        uv: Affine::IDENTITY,
                        color: draw
                            .color
                            .convert::<LinearSrgb>()
                            .premultiply()
                            .components
                            .map(|v| v * opacity),
                        sampling: ImageSampling::default(),
                    };
                    let mesh = shapes.shape(
                        self.cursor.drawing,
                        origin,
                        (&shape, Fill::NonZero, None),
                        dependency,
                        !capture,
                    )?;
                    return Ok(Some(Primitive::Color(mesh, None)));
                }
                let Some(paint) = blurred_rect::uniform(draw, transform, opacity, at)? else {
                    return Ok(None);
                };
                let pad = draw.std_dev * 3.;
                let quad = reel_ui::imaging::record::Geometry::Rect(draw.rect.inflate(pad, pad));
                let dependency = ShapeDependency {
                    transform,
                    size: self.size,
                    uv: Affine::IDENTITY,
                    color: [1.; 4],
                    sampling: ImageSampling::default(),
                };
                let mesh = shapes.shape(
                    self.cursor.drawing,
                    origin,
                    (&quad, Fill::NonZero, None),
                    dependency,
                    !capture,
                )?;
                return Ok(Some(Primitive::Color(mesh, Some(paint))));
            }
        };

        let opacity = alpha(composite)?;
        let transform = outer * transform;
        let brush_transform = brush_transform.unwrap_or_default();
        let mut dependency = ShapeDependency {
            transform,
            size: self.size,
            uv: Affine::IDENTITY,
            color: [opacity; 4],
            sampling: ImageSampling::default(),
        };
        let mut texture = None;
        let mut paint = None;
        match brush {
            Brush::Solid(c) => {
                dependency.color = c
                    .convert::<LinearSrgb>()
                    .premultiply()
                    .components
                    .map(|v| v * opacity);
            }
            Brush::Gradient(g) => {
                paint = gradient::uniform(g, transform * brush_transform, at)?;
                if paint.is_none() {
                    return Ok(None);
                }
            }
            Brush::Image(brush) => {
                let sampler = brush.sampler;
                if sampler.quality == ImageQuality::High {
                    return Err(unsupported("high-quality image sampling"));
                }
                let extend = [sampler.x_extend, sampler.y_extend];
                if extend.contains(&Extend::Reflect) {
                    return Err(unsupported("image reflect"));
                }
                if let (reel_ui::imaging::record::Geometry::Rect(rect), None) = (shape, stroke) {
                    let viewport =
                        Rect::new(0., 0., f64::from(self.size[0]), f64::from(self.size[1]));
                    let visible = transform
                        .transform_rect_bbox(*rect)
                        .inflate(1., 1.)
                        .intersect(viewport);
                    if visible.width() <= 0. || visible.height() <= 0. {
                        return Ok(None);
                    }
                }
                let repeat = extend.map(|e| e == Extend::Repeat);
                let (image, layout) = image(brush.image.resource)?;
                let opacity = opacity * sampler.alpha;
                dependency.uv = uv(layout) * brush_transform;
                dependency.color = brush.image.color.map(|c| c * opacity);
                dependency.sampling =
                    ImageSampling::for_image(brush.image.source_rect, layout, repeat);
                texture = Some((
                    image,
                    repeat,
                    brush.image.appearance.map(|a| a.transformed(outer)),
                    sampler.quality,
                ));
            }
        }
        let mesh = shapes.shape(
            self.cursor.drawing,
            origin,
            (shape, fill, stroke),
            dependency,
            !capture,
        )?;
        Ok(Some(match texture {
            Some((image, repeat, appearance, quality)) => {
                Primitive::Image(mesh, image, repeat, appearance, quality)
            }
            None => Primitive::Color(mesh, paint),
        }))
    }
}
