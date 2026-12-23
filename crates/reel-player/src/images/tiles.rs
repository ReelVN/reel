use super::*;
use reel_ui::{app::PresentedGeometryView, core::WidgetId, properties::ObjectFit};

pub(crate) struct ImageGeometry<'w> {
    pub source: &'w str,
    pub widget: WidgetId,
    pub fit: ObjectFit,
    pub source_rect: Option<Rect>,
    /// Nearest effect source boundary and its complete logical window-space box.
    pub effect_domain: Option<(WidgetId, Rect)>,
}
#[derive(Clone, Default)]
pub(crate) struct ImageRegion {
    pub tiles: Vec<String>,
}
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct TileDemand {
    pub owner: String,
    pub required: bool,
    pub dimensions: [u32; 2],
    pub plan: crate::assets::TilePlan,
    pub transform: Affine,
    pub clip: Rect,
}

/// Conservative window-space clipping shared by raster and tiled image demand.
/// Rotated clips use their enclosing rectangle; uncertainty keeps the resource.
pub(crate) fn clipped_viewport(viewport: Rect, transform: Affine, clip: Option<Rect>) -> Rect {
    if let Some(clip) = clip {
        let bounds = transform.transform_rect_bbox(clip);
        if bounds.is_finite() {
            return viewport.intersect(bounds);
        }
    }
    viewport
}

/// Map the same clip and transform used by paint into the source image.
fn source_window(
    manifest: PreparedImage,
    image: &ImageGeometry<'_>,
    geometry: &PresentedGeometryView,
) -> Option<(Rect, u32)> {
    let record = geometry.get(image.widget)?;
    let root = geometry.get(geometry.root_id()).unwrap();
    let mut visible = image.effect_domain.map_or_else(
        || {
            root.window_transform
                .transform_rect_bbox(root.size.to_rect())
        },
        |(_, bounds)| bounds,
    );
    let mut ancestor = Some(record);
    while let Some(node) = ancestor {
        if node.is_stashed {
            return None;
        }
        // The effect samples its complete logical source. Its own group clip
        // and all outer clips are applied after the fragment has run.
        if image
            .effect_domain
            .is_some_and(|(boundary, _)| boundary == node.id)
        {
            break;
        }
        visible = clipped_viewport(visible, node.window_transform, node.clip_path);
        ancestor = node.parent.map(|index| &geometry.records()[index]);
    }
    let image_size = Size::new(f64::from(manifest.width), f64::from(manifest.height));
    let source_rect = image.source_rect.unwrap_or(image_size.to_rect());
    let fit = image
        .fit
        .affine(record.size.to_rect(), source_rect.size().to_rect());
    let transform =
        record.window_transform * fit * Affine::translate(-source_rect.origin().to_vec2());
    let coefficients = transform.as_coeffs();
    let scale = coefficients[0]
        .hypot(coefficients[1])
        .max(coefficients[2].hypot(coefficients[3]))
        * geometry.scale_factor();
    if !scale.is_finite() || scale <= 0. || transform.determinant() == 0. {
        return None;
    }
    visible = visible.intersect(
        record
            .window_transform
            .transform_rect_bbox(record.size.to_rect()),
    );
    let source_visible = transform
        .inverse()
        .transform_rect_bbox(visible)
        .intersect(source_rect);
    if source_visible.width() <= 0. || source_visible.height() <= 0. {
        return None;
    }
    // Source windows outside the image pad its nearest edge, just like an
    // ordinary whole-image source_rect. Demand those edge texels as well.
    let sample_axis = |start: f64, end: f64, size: f64| {
        if end <= 0. {
            (0., 1.)
        } else if start >= size {
            (size - 1., size)
        } else {
            (start.max(0.), end.min(size))
        }
    };
    let (x0, x1) = sample_axis(source_visible.x0, source_visible.x1, image_size.width);
    let (y0, y1) = sample_axis(source_visible.y0, source_visible.y1, image_size.height);
    let source_visible = Rect::new(x0, y0, x1, y1);
    let level = ((1. / scale).log2().floor().max(0.) as u32)
        .clamp(manifest.first_level, manifest.levels() - 1);

    Some((source_visible, level))
}

impl Images {
    /// Combine viewport demand across widgets. Reuse index metadata for a
    /// retained tile and plan each new key just once for the whole projection.
    pub(crate) fn visible_tiles(
        &self,
        manifest: PreparedImage,
        image: &ImageGeometry<'_>,
        geometry: &PresentedGeometryView,
        tiles: &mut BTreeMap<String, TileDemand>,
    ) -> ImageRegion {
        use std::collections::btree_map::Entry;
        let mut region = ImageRegion::default();
        let Some((source_visible, level)) = source_window(manifest, image, geometry) else {
            return region;
        };
        let [width, height] = manifest.dimensions(level);
        // Each level resizes the full image. Odd dimensions therefore have their own
        // exact x/y scale, rather than accumulating rounded power-of-two edge drift.
        let sx = f64::from(manifest.width) / f64::from(width);
        let sy = f64::from(manifest.height) / f64::from(height);
        let edge = f64::from(manifest.tile_edge);
        let nx = width.div_ceil(manifest.tile_edge);
        let ny = height.div_ceil(manifest.tile_edge);
        let x0 = (source_visible.x0 / sx / edge).floor().max(0.) as u32;
        let y0 = (source_visible.y0 / sy / edge).floor().max(0.) as u32;
        let x1 = ((source_visible.x1 / sx / edge).ceil() as u32).min(nx);
        let y1 = ((source_visible.y1 / sy / edge).ceil() as u32).min(ny);
        for y in y0.saturating_sub(1)..y1.saturating_add(1).min(ny) {
            for x in x0.saturating_sub(1)..x1.saturating_add(1).min(nx) {
                let required = x >= x0 && x < x1 && y >= y0 && y < y1;
                let dimensions = manifest.tile_dimensions(level, x, y).unwrap();
                let key = manifest.tile_source(image.source, level, x, y);
                if required {
                    region.tiles.push(key.clone());
                }
                let slot = match tiles.entry(key) {
                    Entry::Occupied(mut slot) => {
                        slot.get_mut().required |= required;
                        continue;
                    }
                    Entry::Vacant(slot) => slot,
                };
                let plan = match self.tiles.get(slot.key()) {
                    Some(tile) if tile.dimensions == dimensions => tile.plan.clone(),
                    _ => self
                        .assets
                        .plan_tile(slot.key(), manifest.tile_encoding, dimensions),
                };
                let left = f64::from(x) * edge;
                let top = f64::from(y) * edge;
                slot.insert(TileDemand {
                    plan,
                    owner: image.source.to_owned(),
                    required,
                    dimensions,
                    transform: Affine::scale_non_uniform(sx, sy)
                        * Affine::translate((left - 1., top - 1.)),
                    clip: Rect::new(
                        left * sx,
                        top * sy,
                        (left + f64::from(dimensions[0] - 2)) * sx,
                        (top + f64::from(dimensions[1] - 2)) * sy,
                    ),
                });
            }
        }
        region
    }
}
