//! Lazy comparison of the coordinates submitted by ordinary image batches.
use crate::common::mesh;
use reel_core::texture::ImageLayout;
use reel_ui::{
    frame::{FrameDraw, FrameDrawing},
    imaging::{Composite, record::Geometry},
    kurbo::{Affine, Rect},
    peniko::{Brush, Extend, ImageQuality},
    resources::ResourceHandle,
};

/// Paint colors, appearance uniforms, sampler state and recording identity stay
/// in the surrounding image key. Only their already-equal coordinate payload is
/// compared here. The caller establishes that no mesh clip changes this batch.
#[derive(Clone)]
pub(crate) struct Key {
    bounds: Rect,
    physical: Affine,
    brush: Affine,
    size: [u32; 2],
    layout: ImageLayout,
    source_rect: Option<Rect>,
    extend: [Extend; 2],
    handle: ResourceHandle,
}

/// Describe the Rect/default-blend image path shared by both renderers.
///
/// The WGPU path omits an entirely invisible rectangle before generating its
/// mesh; those invocations and unsupported image paths keep the affine key.
/// Per-backend color multiplication remains in the surrounding paint key.
pub(crate) fn image(
    drawing: &FrameDrawing,
    draw: &FrameDraw,
    outer: Affine,
    source_size: [u32; 2],
) -> Option<Key> {
    let FrameDraw::Fill {
        transform,
        shape: Geometry::Rect(bounds),
        brush: Brush::Image(brush),
        brush_transform,
        composite,
        ..
    } = draw
    else {
        return None;
    };
    if composite.blend != Composite::default().blend
        || brush.sampler.quality == ImageQuality::High
        || brush.sampler.x_extend == Extend::Reflect
        || brush.sampler.y_extend == Extend::Reflect
    {
        return None;
    }
    let physical = outer * *transform;
    let visible = physical
        .transform_rect_bbox(*bounds)
        .inflate(1., 1.)
        .intersect(Rect::new(
            0.,
            0.,
            f64::from(source_size[0]),
            f64::from(source_size[1]),
        ));
    if !(visible.width() > 0. && visible.height() > 0.) {
        return None;
    }
    let source = drawing.resources().lease(brush.image.resource)?;
    let layout = source.image_descriptor()?.layout;
    Some(Key {
        bounds: *bounds,
        physical,
        brush: brush_transform.unwrap_or(Affine::IDENTITY),
        size: source_size,
        layout,
        source_rect: brush.image.source_rect,
        extend: [brush.sampler.x_extend, brush.sampler.y_extend],
        handle: source.handle(),
    })
}

impl Key {
    fn uv(&self) -> Affine {
        let [x, y] = self.layout.uv_scale();
        let [ox,oy]=self.layout.uv_origin();
        Affine::translate((ox, oy)) * Affine::scale_non_uniform(x, y) * self.brush
    }
    fn repeat(&self) -> [bool; 2] {
        self.extend.map(|extend| extend == Extend::Repeat)
    }
    fn window(&self) -> [u32; 4] {
        mesh::ImageSampling::for_image(
            self.source_rect,
            self.layout,
            self.repeat(),
        )
        .window()
        .map(f32::to_bits)
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Self) -> bool {
        if self.handle != other.handle
            || self.size != other.size
            || self.layout != other.layout
            || self.extend != other.extend
        {
            return false;
        }
        if super::rect(self.bounds) == super::rect(other.bounds)
            && super::affine(self.physical) == super::affine(other.physical)
            && super::affine(self.brush) == super::affine(other.brush)
            && self.source_rect.map(super::rect) == other.source_rect.map(super::rect)
        {
            return true;
        }
        if self.window() != other.window() {
            return false;
        }
        let left_uv = self.uv();
        let right_uv = other.uv();
        for (a,b) in mesh::quad_local(self.bounds).into_iter().zip(mesh::quad_local(other.bounds)) {
                if mesh::project_position(a, self.physical, self.size).map(f32::to_bits)
                    != mesh::project_position(b, other.physical, other.size).map(f32::to_bits)
                    || mesh::project_uv(a, left_uv).map(f32::to_bits)
                        != mesh::project_uv(b, right_uv).map(f32::to_bits)
                {
                    return false;
                }
            }
        true
    }
}
impl Eq for Key {}
