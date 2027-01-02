//! Pure-Rust CPU software rasterizer fallback for headless `RenderFrame` capture.
//!
//! Renders semantic [`RenderFrame`] commands into an sRGB RGBA8 pixel buffer
//! without requiring a GPU adapter or display server.
use reel_ui::{
    frame::{FrameBrush, FrameDraw, FrameGlyphRun, FrameOp, RenderFrame},
    imaging::record::{Clip, Geometry},
    kurbo::{Affine, BezPath, PathEl, Point, Rect, RoundedRect, Shape, Stroke, Vec2},
    peniko::{Brush, Color, Fill, Gradient, GradientKind, ImageBrush, color::DynamicColor},
    resources::{ResourceHandle, ResourcePixels, ResourceSnapshot},
};

/// Maximum clip/group nesting depth honored during software rasterization.
const MAX_STACK_DEPTH: usize = 64;

/// Rasterize a compiled [`RenderFrame`] into a tightly packed sRGB RGBA8 buffer.
pub(super) fn rasterize_frame(frame: &RenderFrame, size: [u32; 2]) -> Vec<u8> {
    let width = size[0] as usize;
    let height = size[1] as usize;
    let pixel_count = width.saturating_mul(height);
    let mut canvas = Canvas::new(width, height, pixel_count);
    let info = frame.info();
    let sx = if info.logical_size[0] > 0.0 {
        f64::from(size[0]) / info.logical_size[0]
    } else {
        1.0
    };
    let sy = if info.logical_size[1] > 0.0 {
        f64::from(size[1]) / info.logical_size[1]
    } else {
        1.0
    };
    let scale = Affine::scale_non_uniform(sx, sy);

    let full_clip = Rect::new(0.0, 0.0, f64::from(size[0]), f64::from(size[1]));
    let mut clip_stack = vec![full_clip];
    let mut group_stack: Vec<(f32, Option<Rect>)> = Vec::new();
    let mut current_alpha: f32 = 1.0;

    let drawing = frame.drawing();
    let resources = frame.resources();
    let commands = drawing.commands();
    let mut index = 0usize;
    while index < commands.len() {
        if let Some(skip_end) = drawing.capture_exclusion_end(index) {
            index = skip_end;
            continue;
        }
        let Some(command) = commands.get(index) else {
            break;
        };
        index += 1;
        match command.op {
            FrameOp::PushClip(clip) => {
                if clip_stack.len() < MAX_STACK_DEPTH {
                    let parent = *clip_stack.last().unwrap_or(&full_clip);
                    let next = clip_bounds(clip, scale).intersect(parent);
                    clip_stack.push(next);
                }
            }
            FrameOp::PopClip => {
                if clip_stack.len() > 1 {
                    clip_stack.pop();
                }
            }
            FrameOp::PushGroup(group) => {
                if group_stack.len() < MAX_STACK_DEPTH {
                    let prev_alpha = current_alpha;
                    let group_alpha = group.composite.alpha.clamp(0.0, 1.0);
                    current_alpha *= group_alpha;
                    let pushed_clip = group.clip.as_ref().map(|clip| {
                        let parent = *clip_stack.last().unwrap_or(&full_clip);
                        let next = clip_bounds(clip, scale).intersect(parent);
                        clip_stack.push(next);
                        next
                    });
                    group_stack.push((prev_alpha, pushed_clip));
                }
            }
            FrameOp::PopGroup => {
                if let Some((prev_alpha, pushed_clip)) = group_stack.pop() {
                    current_alpha = prev_alpha;
                    if pushed_clip.is_some() && clip_stack.len() > 1 {
                        clip_stack.pop();
                    }
                }
            }
            FrameOp::PushContext(_) | FrameOp::PopContext => {}
            FrameOp::Draw(draw) => {
                let clip = *clip_stack.last().unwrap_or(&full_clip);
                if clip.width() <= 0.0 || clip.height() <= 0.0 || current_alpha <= 0.0 {
                    continue;
                }
                match draw {
                    FrameDraw::Fill {
                        transform,
                        fill_rule,
                        brush,
                        brush_transform,
                        shape,
                        composite,
                    } => {
                        let alpha = current_alpha * composite.alpha.clamp(0.0, 1.0);
                        if alpha <= 0.0 {
                            continue;
                        }
                        let xform = scale * *transform;
                        let brush_xform = brush_transform.map(|bt| xform * bt).unwrap_or(xform);
                        canvas.fill_geometry(
                            shape,
                            xform,
                            *fill_rule,
                            brush,
                            brush_xform,
                            resources,
                            clip,
                            alpha,
                        );
                    }
                    FrameDraw::Stroke {
                        transform,
                        stroke,
                        brush,
                        brush_transform,
                        shape,
                        composite,
                    } => {
                        let alpha = current_alpha * composite.alpha.clamp(0.0, 1.0);
                        if alpha <= 0.0 {
                            continue;
                        }
                        let xform = scale * *transform;
                        let brush_xform = brush_transform.map(|bt| xform * bt).unwrap_or(xform);
                        canvas.stroke_geometry(
                            shape,
                            stroke,
                            xform,
                            brush,
                            brush_xform,
                            resources,
                            clip,
                            alpha,
                        );
                    }
                    FrameDraw::GlyphRun(run) => {
                        canvas.draw_glyph_run(run, scale, resources, clip, current_alpha);
                    }
                    FrameDraw::Sprites(sprites) => {
                        let alpha = current_alpha * sprites.composite.alpha.clamp(0.0, 1.0);
                        if alpha <= 0.0 {
                            continue;
                        }
                        let xform = scale * sprites.transform;
                        let bounds = sprites
                            .brush
                            .image
                            .source_rect
                            .unwrap_or_else(|| Rect::new(0.0, 0.0, 1.0, 1.0));
                        let [r, g, b, a] = sprites.brush.image.color;
                        for instance in sprites.instances.iter() {
                            if !instance.has_area() {
                                continue;
                            }
                            let sprite_xform = xform * instance.transform(bounds);
                            let rgba = [
                                srgb_u8(r),
                                srgb_u8(g),
                                srgb_u8(b),
                                ((a.clamp(0.0, 1.0) * instance.alpha.clamp(0.0, 1.0) * alpha)
                                    * 255.0)
                                    .round() as u8,
                            ];
                            let rect = sprite_xform.transform_rect_bbox(bounds).intersect(clip);
                            canvas.fill_aabb(rect, rgba);
                        }
                    }
                    FrameDraw::BlurredRoundedRect(blurred) => {
                        let color = color_to_rgba8(blurred.color);
                        let alpha = current_alpha * (f32::from(color[3]) / 255.0);
                        if alpha <= 0.0 {
                            continue;
                        }
                        let xform = scale * blurred.transform;
                        let rr = RoundedRect::from_rect(blurred.rect, blurred.radius);
                        let solid = Brush::Solid(blurred.color);
                        canvas.fill_geometry(
                            &Geometry::RoundedRect(rr),
                            xform,
                            Fill::NonZero,
                            &solid,
                            xform,
                            resources,
                            clip,
                            current_alpha,
                        );
                    }
                    FrameDraw::Mesh(_) | FrameDraw::External(_) => {}
                }
            }
        }
    }

    canvas.pixels
}

fn clip_bounds(clip: &Clip, scale: Affine) -> Rect {
    match clip {
        Clip::Fill {
            transform, shape, ..
        } => {
            let xform = scale * *transform;
            geometry_bbox(shape, xform)
        }
        Clip::Stroke {
            transform, shape, ..
        } => {
            let xform = scale * *transform;
            geometry_bbox(shape, xform)
        }
    }
}

fn geometry_bbox(shape: &Geometry, transform: Affine) -> Rect {
    let local = match shape {
        Geometry::Rect(r) => *r,
        Geometry::RoundedRect(rr) => rr.rect(),
        Geometry::Path(p) => p.bounding_box(),
    };
    transform.transform_rect_bbox(local)
}

struct Canvas {
    width: usize,
    height: usize,
    pixels: Vec<u8>,
}

impl Canvas {
    fn new(width: usize, height: usize, pixel_count: usize) -> Self {
        let mut pixels = vec![0u8; pixel_count.saturating_mul(4)];
        // Opaque black background matching SurfaceInfo::AlphaMode::Opaque.
        for px in pixels.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
        Self {
            width,
            height,
            pixels,
        }
    }

    #[inline]
    fn blend_pixel(&mut self, x: usize, y: usize, src: [u8; 4]) {
        if x >= self.width || y >= self.height || src[3] == 0 {
            return;
        }
        let idx = (y * self.width + x) * 4;
        if src[3] == 255 {
            self.pixels[idx] = src[0];
            self.pixels[idx + 1] = src[1];
            self.pixels[idx + 2] = src[2];
            self.pixels[idx + 3] = 255;
            return;
        }
        let sa = u32::from(src[3]);
        let inv = 255 - sa;
        self.pixels[idx] = ((u32::from(src[0]) * sa + u32::from(self.pixels[idx]) * inv + 127) / 255) as u8;
        self.pixels[idx + 1] =
            ((u32::from(src[1]) * sa + u32::from(self.pixels[idx + 1]) * inv + 127) / 255) as u8;
        self.pixels[idx + 2] =
            ((u32::from(src[2]) * sa + u32::from(self.pixels[idx + 2]) * inv + 127) / 255) as u8;
        self.pixels[idx + 3] = 255;
    }

    fn fill_aabb(&mut self, rect: Rect, color: [u8; 4]) {
        if color[3] == 0 || rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }
        let x0 = (rect.x0.floor().max(0.0) as usize).min(self.width);
        let y0 = (rect.y0.floor().max(0.0) as usize).min(self.height);
        let x1 = (rect.x1.ceil().max(0.0) as usize).min(self.width);
        let y1 = (rect.y1.ceil().max(0.0) as usize).min(self.height);
        for y in y0..y1 {
            for x in x0..x1 {
                self.blend_pixel(x, y, color);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_geometry(
        &mut self,
        shape: &Geometry,
        transform: Affine,
        fill_rule: Fill,
        brush: &FrameBrush,
        brush_transform: Affine,
        resources: &ResourceSnapshot,
        clip: Rect,
        alpha: f32,
    ) {
        // Fast path for axis-aligned solid rectangles.
        if let Geometry::Rect(rect) = shape
            && is_axis_aligned(transform)
        {
            let mapped = transform.transform_rect_bbox(*rect).intersect(clip);
            if mapped.width() <= 0.0 || mapped.height() <= 0.0 {
                return;
            }
            if let Brush::Solid(color) = brush {
                let rgba = apply_alpha(color_to_rgba8(*color), alpha);
                self.fill_aabb(mapped, rgba);
                return;
            }
            let inv_brush = brush_transform.inverse();
            let sampler = BrushSampler::new(brush, inv_brush, resources, alpha);
            let x0 = (mapped.x0.floor().max(0.0) as usize).min(self.width);
            let y0 = (mapped.y0.floor().max(0.0) as usize).min(self.height);
            let x1 = (mapped.x1.ceil().max(0.0) as usize).min(self.width);
            let y1 = (mapped.y1.ceil().max(0.0) as usize).min(self.height);
            for y in y0..y1 {
                let py = y as f64 + 0.5;
                for x in x0..x1 {
                    let px = x as f64 + 0.5;
                    let src = sampler.sample(Point::new(px, py));
                    self.blend_pixel(x, y, src);
                }
            }
            return;
        }

        // General path scanline rasterization (handles RoundedRect, rotated Rect, BezPath).
        let mut path = match shape {
            Geometry::Rect(r) => r.to_path(0.25),
            Geometry::RoundedRect(rr) => rr.to_path(0.25),
            Geometry::Path(p) => p.clone(),
        };
        path.apply_affine(transform);
        self.fill_path(&path, fill_rule, brush, brush_transform, resources, clip, alpha);
    }

    #[allow(clippy::too_many_arguments)]
    fn stroke_geometry(
        &mut self,
        shape: &Geometry,
        stroke: &Stroke,
        transform: Affine,
        brush: &FrameBrush,
        brush_transform: Affine,
        resources: &ResourceSnapshot,
        clip: Rect,
        alpha: f32,
    ) {
        let half = (stroke.width * 0.5).max(0.5);
        match shape {
            Geometry::Rect(rect) if is_axis_aligned(transform) => {
                let r = transform.transform_rect_bbox(*rect);
                let top = Rect::new(r.x0 - half, r.y0 - half, r.x1 + half, r.y0 + half).intersect(clip);
                let bottom = Rect::new(r.x0 - half, r.y1 - half, r.x1 + half, r.y1 + half).intersect(clip);
                let left = Rect::new(r.x0 - half, r.y0 + half, r.x0 + half, r.y1 - half).intersect(clip);
                let right = Rect::new(r.x1 - half, r.y0 + half, r.x1 + half, r.y1 - half).intersect(clip);
                let inv_brush = brush_transform.inverse();
                let sampler = BrushSampler::new(brush, inv_brush, resources, alpha);
                for edge in [top, bottom, left, right] {
                    if edge.width() <= 0.0 || edge.height() <= 0.0 {
                        continue;
                    }
                    let x0 = (edge.x0.floor().max(0.0) as usize).min(self.width);
                    let y0 = (edge.y0.floor().max(0.0) as usize).min(self.height);
                    let x1 = (edge.x1.ceil().max(0.0) as usize).min(self.width);
                    let y1 = (edge.y1.ceil().max(0.0) as usize).min(self.height);
                    for y in y0..y1 {
                        for x in x0..x1 {
                            let src = sampler.sample(Point::new(x as f64 + 0.5, y as f64 + 0.5));
                            self.blend_pixel(x, y, src);
                        }
                    }
                }
            }
            _ => {
                let mut path = match shape {
                    Geometry::Rect(r) => r.to_path(0.5),
                    Geometry::RoundedRect(rr) => rr.to_path(0.5),
                    Geometry::Path(p) => p.clone(),
                };
                path.apply_affine(transform);
                let edges = flatten_edges(&path);
                let inv_brush = brush_transform.inverse();
                let sampler = BrushSampler::new(brush, inv_brush, resources, alpha);
                for (p0, p1) in edges {
                    self.draw_thick_segment(p0, p1, half, &sampler, clip);
                }
            }
        }
    }

    fn draw_thick_segment(
        &mut self,
        p0: Point,
        p1: Point,
        half_width: f64,
        sampler: &BrushSampler<'_>,
        clip: Rect,
    ) {
        let min_x = p0.x.min(p1.x) - half_width;
        let max_x = p0.x.max(p1.x) + half_width;
        let min_y = p0.y.min(p1.y) - half_width;
        let max_y = p0.y.max(p1.y) + half_width;
        let bounds = Rect::new(min_x, min_y, max_x, max_y).intersect(clip);
        if bounds.width() <= 0.0 || bounds.height() <= 0.0 {
            return;
        }
        let dx = p1.x - p0.x;
        let dy = p1.y - p0.y;
        let len_sq = dx * dx + dy * dy;
        let r_sq = half_width * half_width;
        let x0 = (bounds.x0.floor().max(0.0) as usize).min(self.width);
        let y0 = (bounds.y0.floor().max(0.0) as usize).min(self.height);
        let x1 = (bounds.x1.ceil().max(0.0) as usize).min(self.width);
        let y1 = (bounds.y1.ceil().max(0.0) as usize).min(self.height);
        for y in y0..y1 {
            let py = y as f64 + 0.5;
            for x in x0..x1 {
                let px = x as f64 + 0.5;
                let t = if len_sq > 1e-9 {
                    (((px - p0.x) * dx + (py - p0.y) * dy) / len_sq).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let cx = p0.x + t * dx;
                let cy = p0.y + t * dy;
                let dist_sq = (px - cx) * (px - cx) + (py - cy) * (py - cy);
                if dist_sq <= r_sq {
                    let src = sampler.sample(Point::new(px, py));
                    self.blend_pixel(x, y, src);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_path(
        &mut self,
        path: &BezPath,
        fill_rule: Fill,
        brush: &FrameBrush,
        brush_transform: Affine,
        resources: &ResourceSnapshot,
        clip: Rect,
        alpha: f32,
    ) {
        let bbox = path.bounding_box().intersect(clip);
        if bbox.width() <= 0.0 || bbox.height() <= 0.0 {
            return;
        }
        let edges = flatten_edges(path);
        if edges.is_empty() {
            return;
        }
        let inv_brush = brush_transform.inverse();
        let sampler = BrushSampler::new(brush, inv_brush, resources, alpha);
        let y0 = (bbox.y0.floor().max(0.0) as usize).min(self.height);
        let y1 = (bbox.y1.ceil().max(0.0) as usize).min(self.height);
        let min_x = (bbox.x0.floor().max(0.0) as usize).min(self.width);
        let max_x = (bbox.x1.ceil().max(0.0) as usize).min(self.width);
        let mut crossings: Vec<(f64, i32)> = Vec::new();
        for y in y0..y1 {
            let py = y as f64 + 0.5;
            crossings.clear();
            for &(p0, p1) in &edges {
                if (p0.y <= py && p1.y > py) || (p1.y <= py && p0.y > py) {
                    let t = (py - p0.y) / (p1.y - p0.y);
                    let x = p0.x + t * (p1.x - p0.x);
                    let dir = if p1.y > p0.y { 1 } else { -1 };
                    crossings.push((x, dir));
                }
            }
            if crossings.is_empty() {
                continue;
            }
            crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut winding = 0i32;
            let mut i = 0;
            while i < crossings.len() {
                let x_start = crossings[i].0;
                winding += crossings[i].1;
                i += 1;
                let inside = match fill_rule {
                    Fill::NonZero => winding != 0,
                    Fill::EvenOdd => (winding & 1) != 0,
                };
                if inside && i < crossings.len() {
                    let x_end = crossings[i].0;
                    let sx = (x_start.floor().max(min_x as f64) as usize).min(max_x);
                    let ex = (x_end.ceil().max(min_x as f64) as usize).min(max_x);
                    for x in sx..ex {
                        let src = sampler.sample(Point::new(x as f64 + 0.5, py));
                        self.blend_pixel(x, y, src);
                    }
                }
            }
        }
    }

    fn draw_glyph_run(
        &mut self,
        run: &FrameGlyphRun,
        scale: Affine,
        resources: &ResourceSnapshot,
        clip: Rect,
        current_alpha: f32,
    ) {
        let alpha = current_alpha * run.composite.alpha.clamp(0.0, 1.0);
        if alpha <= 0.0 || run.glyphs.is_empty() {
            return;
        }
        let xform = scale * run.transform;
        let brush_xform = run.brush_transform.map(|bt| xform * bt).unwrap_or(xform);
        for glyph in &run.glyphs {
            if glyph.id == 0 {
                continue;
            }
            if let Some(mut path) = run.glyph_outline(resources, glyph.id) {
                let mut glyph_xform =
                    xform * Affine::translate((f64::from(glyph.x), f64::from(glyph.y)));
                if let Some(gt) = run.glyph_transform {
                    glyph_xform *= gt;
                }
                path.apply_affine(glyph_xform);
                self.fill_path(
                    &path,
                    Fill::NonZero,
                    &run.brush,
                    brush_xform,
                    resources,
                    clip,
                    alpha,
                );
            }
        }
    }
}

fn flatten_edges(path: &BezPath) -> Vec<(Point, Point)> {
    let mut edges = Vec::new();
    let mut start = Point::ZERO;
    let mut current = Point::ZERO;
    kurbo_flatten(path, 0.5, |el| match el {
        PathEl::MoveTo(p) => {
            start = p;
            current = p;
        }
        PathEl::LineTo(p) => {
            if current != p {
                edges.push((current, p));
            }
            current = p;
        }
        PathEl::ClosePath => {
            if current != start {
                edges.push((current, start));
            }
            current = start;
        }
        PathEl::QuadTo(..) | PathEl::CurveTo(..) => {}
    });
    edges
}

fn kurbo_flatten(path: &BezPath, tolerance: f64, mut callback: impl FnMut(PathEl)) {
    reel_ui::kurbo::flatten(path.iter(), tolerance, &mut callback);
}

fn is_axis_aligned(transform: Affine) -> bool {
    let [a, b, c, d, _, _] = transform.as_coeffs();
    b.abs() < 1e-6 && c.abs() < 1e-6 && a >= 0.0 && d >= 0.0
}

enum BrushKind<'a> {
    Solid([u8; 4]),
    Gradient(&'a Gradient),
    Image {
        width: u32,
        height: u32,
        pixels: ResourcePixels,
        tint: [f32; 4],
    },
}

struct BrushSampler<'a> {
    kind: BrushKind<'a>,
    inv_transform: Affine,
    alpha: f32,
}

impl<'a> BrushSampler<'a> {
    fn new(
        brush: &'a FrameBrush,
        inv_transform: Affine,
        resources: &ResourceSnapshot,
        alpha: f32,
    ) -> Self {
        let kind = match brush {
            Brush::Solid(color) => BrushKind::Solid(apply_alpha(color_to_rgba8(*color), alpha)),
            Brush::Gradient(grad) => BrushKind::Gradient(grad),
            Brush::Image(ImageBrush { image, .. }) => {
                if let Some((width, height, pixels)) = read_image_pixels(resources, image.resource) {
                    BrushKind::Image {
                        width,
                        height,
                        pixels,
                        tint: image.color,
                    }
                } else {
                    BrushKind::Solid([0, 0, 0, 0])
                }
            }
        };
        Self {
            kind,
            inv_transform,
            alpha,
        }
    }

    fn sample(&self, point: Point) -> [u8; 4] {
        match &self.kind {
            BrushKind::Solid(rgba) => *rgba,
            BrushKind::Gradient(grad) => {
                let local = self.inv_transform * point;
                let t = match grad.kind {
                    GradientKind::Linear(line) => {
                        let v = Vec2::new(line.end.x - line.start.x, line.end.y - line.start.y);
                        let len_sq = v.hypot2();
                        if len_sq > 1e-9 {
                            let d = Vec2::new(local.x - line.start.x, local.y - line.start.y);
                            (d.dot(v) / len_sq).clamp(0.0, 1.0) as f32
                        } else {
                            0.0
                        }
                    }
                    GradientKind::Radial(radial) => {
                        let dist = local.distance(radial.end_center);
                        let radius = f64::from(radial.end_radius).max(1e-6);
                        (dist / radius).clamp(0.0, 1.0) as f32
                    }
                    GradientKind::Sweep(_) => 0.0,
                };
                sample_gradient_stops(&grad.stops, t, self.alpha)
            }
            BrushKind::Image {
                width,
                height,
                pixels,
                tint,
            } => {
                if *width == 0 || *height == 0 {
                    return [0, 0, 0, 0];
                }
                let local = self.inv_transform * point;
                let x = local.x.floor() as i64;
                let y = local.y.floor() as i64;
                if x < 0 || y < 0 || x >= i64::from(*width) || y >= i64::from(*height) {
                    return [0, 0, 0, 0];
                }
                let idx = (y as usize * *width as usize + x as usize) * 4;
                let pixels = pixels.bytes();
                if idx + 4 > pixels.len() {
                    return [0, 0, 0, 0];
                }
                let r = (f32::from(pixels[idx]) * tint[0].clamp(0.0, 1.0)).round() as u8;
                let g = (f32::from(pixels[idx + 1]) * tint[1].clamp(0.0, 1.0)).round() as u8;
                let b = (f32::from(pixels[idx + 2]) * tint[2].clamp(0.0, 1.0)).round() as u8;
                let a = (f32::from(pixels[idx + 3]) * tint[3].clamp(0.0, 1.0) * self.alpha).round() as u8;
                [r, g, b, a]
            }
        }
    }
}

fn read_image_pixels(
    resources: &ResourceSnapshot,
    handle: ResourceHandle,
) -> Option<(u32, u32, ResourcePixels)> {
    let lease = resources.lease(handle)?;
    let desc = lease.image_descriptor()?;
    let pixels = lease.read_pixels()?;
    Some((
        desc.layout.storage_size[0],
        desc.layout.storage_size[1],
        pixels,
    ))
}

fn sample_gradient_stops(stops: &[reel_ui::peniko::ColorStop], t: f32, alpha: f32) -> [u8; 4] {
    if stops.is_empty() {
        return [0, 0, 0, 0];
    }
    if t <= stops[0].offset || stops.len() == 1 {
        return apply_alpha(dynamic_color_to_rgba8(stops[0].color), alpha);
    }
    for pair in stops.windows(2) {
        let a = &pair[0];
        let b = &pair[1];
        if t <= b.offset {
            let span = (b.offset - a.offset).max(1e-6);
            let f = ((t - a.offset) / span).clamp(0.0, 1.0);
            let ca = dynamic_color_to_rgba8(a.color);
            let cb = dynamic_color_to_rgba8(b.color);
            let lerp = |u: u8, v: u8| -> u8 {
                (f32::from(u) * (1.0 - f) + f32::from(v) * f).round() as u8
            };
            return apply_alpha(
                [
                    lerp(ca[0], cb[0]),
                    lerp(ca[1], cb[1]),
                    lerp(ca[2], cb[2]),
                    lerp(ca[3], cb[3]),
                ],
                alpha,
            );
        }
    }
    apply_alpha(
        dynamic_color_to_rgba8(stops[stops.len() - 1].color),
        alpha,
    )
}

fn color_to_rgba8(color: Color) -> [u8; 4] {
    let rgba8 = color.to_rgba8();
    [rgba8.r, rgba8.g, rgba8.b, rgba8.a]
}

fn dynamic_color_to_rgba8(color: DynamicColor) -> [u8; 4] {
    color_to_rgba8(color.to_alpha_color())
}

fn apply_alpha(mut rgba: [u8; 4], alpha: f32) -> [u8; 4] {
    rgba[3] = (f32::from(rgba[3]) * alpha.clamp(0.0, 1.0)).round() as u8;
    rgba
}

fn srgb_u8(linear: f32) -> u8 {
    let x = linear.clamp(0.0, 1.0);
    let s = if x <= 0.003_130_8 {
        12.92 * x
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    };
    (s.clamp(0.0, 1.0) * 255.0).round() as u8
}
