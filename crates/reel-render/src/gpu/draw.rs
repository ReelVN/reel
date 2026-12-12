use super::{GpuError, mesh, replay::Context, resources, targets::Target};
use reel_ui::frame::{FrameDraw, FrameDrawing, ImageAppearance, RecordLocation};
use reel_ui::{
    imaging::record::Clip,
    kurbo::{Affine, Rect},
    peniko::{Brush, Extend, Fill, ImageQuality, color::LinearSrgb},
};
use std::sync::{Arc, Mutex};
use wgpu::util::DeviceExt;

#[derive(Default)]
pub(super) struct BrushCache(Mutex<Option<Box<CachedBrush>>>);

struct CachedBrush {
    layout: wgpu::BindGroupLayout,
    group: wgpu::BindGroup,
    _storage: reel_core::budget::BudgetTicket,
}

#[cfg(all(test, feature = "gpu-tests"))]
impl BrushCache {
    pub(super) fn bytes(&self) -> u64 {
        self.0
            .lock()
            .unwrap()
            .as_ref()
            .map_or(0, |brush| brush._storage.bytes())
    }
}

pub(super) struct PaintBatch {
    target: Target,
    geometry: crate::common::draw_batch::Batch<PaintState>,
}
#[derive(PartialEq)]
struct VideoState {
    chroma: [wgpu::TextureView; 2],
    color: wgpu::Buffer,
}
#[derive(PartialEq)]
struct PaintState {
    image: wgpu::TextureView,
    brush: Option<wgpu::BindGroup>,
    texture_format: Option<reel_core::texture::TextureFormat>,
    coverage: bool,
    yuv: Option<VideoState>,
    repeat: [bool; 2],
    quality: ImageQuality,
    appearance: Option<super::gradient::Uniform>,
    direct: Option<mesh::DirectPaint>,
    bounded: bool,
    opaque: Option<mesh::OpaquePaint>,
    scissor: super::targets::Scissor,
}
impl PaintState {
    fn same_material(&self, other: &Self) -> bool {
        self.image == other.image
            && self.texture_format == other.texture_format
            && self.yuv == other.yuv
            && self.repeat == other.repeat
            && self.quality == other.quality
            && self.appearance == other.appearance
    }
}

struct SampledImage<'a> {
    view: &'a wgpu::TextureView,
    brush_cache: Option<&'a BrushCache>,
    coverage: bool,
    format: Option<reel_core::texture::TextureFormat>,
    yuv: Option<&'a super::video::Planes>,
    quality: ImageQuality,
    source: mesh::PaintSource,
}
impl<'a> SampledImage<'a> {
    fn coverage(page: &'a super::glyph_cache::Page) -> Self {
        Self {
            coverage: true,
            brush_cache: Some(&page.brush),
            ..Self::plain(&page.view)
        }
    }
    fn plain(view: &'a wgpu::TextureView) -> Self {
        Self {
            view,
            brush_cache: None,
            coverage: false,
            format: None,
            yuv: None,
            quality: ImageQuality::Medium,
            source: mesh::PaintSource::Texture,
        }
    }
}
impl Context<'_> {
    /// Sample a complete linear source through its actual local-to-parent map.
    /// Submission of the sampling draw precedes retirement of its scratch target.
    pub(super) fn project_source(
        &mut self,
        target: &Target,
        source: &Target,
        parent_to_source: Affine,
        opacity: f32,
        at: RecordLocation,
    ) -> Result<(), GpuError> {
        if parent_to_source.determinant() == 0. {
            return Ok(());
        }
        self.flush_draws()?;
        self.ensure_sampled(&source.view);
        let mut mesh = mesh::Mesh::new(self.mesh_allocation());
        crate::common::effect_plan::projected_source(
            &mut mesh,
            source.size,
            source.storage_size(),
        )?;
        mesh::transform_glyphs(
            &mut mesh,
            parent_to_source.inverse(),
            self.size,
            [opacity; 4],
            at,
        )?;
        self.paint_mesh(
            target,
            mesh,
            SampledImage::plain(&source.view),
            [false; 2],
            None,
        )?;
        self.flush_draws()
    }

    pub(super) fn mesh_allocation(&self) -> mesh::Allocation {
        mesh::Allocation::new(
            self.budgets,
            &self.budget_scope,
            self.gpu.limits.transient_bytes,
            self.gpu.device.limits().max_buffer_size,
        )
    }
    pub(super) fn clip(
        &mut self,
        target: &Target,
        clip: &Clip,
        outer: Affine,
        at: RecordLocation,
    ) -> Result<(), GpuError> {
        let (transform, shape, fill, stroke) = match clip {
            Clip::Fill {
                transform,
                shape,
                fill_rule,
            } => (*transform, shape, *fill_rule, None),
            Clip::Stroke {
                transform,
                shape,
                stroke,
            } => (*transform, shape, Fill::NonZero, Some(stroke)),
        };
        let mut mesh = mesh::tessellate(shape, fill, stroke, at, self.mesh_allocation())?;
        mesh::transform(
            &mut mesh,
            outer * transform,
            self.size,
            Affine::IDENTITY,
            [1.; 4],
            at,
        )?;
        self.paint_solid(target, mesh)
    }
    fn paint_solid(
        &mut self,
        target: &Target,
        mesh: impl Into<crate::common::recording_cache::Reference>,
    ) -> Result<(), GpuError> {
        let white = self.white()?;
        self.paint_mesh(
            target,
            mesh,
            SampledImage {
                source: mesh::PaintSource::Solid,
                brush_cache: Some(&white.brush),
                ..SampledImage::plain(&white.view)
            },
            [false; 2],
            None,
        )
    }
    fn white(&mut self) -> Result<Arc<resources::WhiteTexture>, GpuError> {
        if let Some(image) = &self.white {
            return Ok(image.clone());
        }
        let bytes = resources::WhiteTexture::BYTES;
        let limit = self.gpu.limits.resource_bytes;
        let local = self
            .budget_scope
            .resources
            .reserve(bytes)
            .map_err(|_| GpuError::Budget {
                domain: "resources",
                category: Some(self.budget_scope.resources.category()),
                requested: bytes,
                available: limit.saturating_sub(self.budget_scope.resources.usage().bytes),
            })?;
        let mut shared = self.white_cache.lock().unwrap();
        let image = if let Some(image) = shared.as_ref() {
            image.clone()
        } else {
            let pool = &self.budgets.resources;
            self.image_cache.make_room(pool, bytes, limit);
            self.glyph_cache.make_room(pool, bytes, limit);
            let residency = pool.reserve(bytes).map_err(|_| GpuError::Pressure {
                domain: "resources",
                category: Some(pool.category()),
                requested: bytes,
                available: limit.saturating_sub(pool.usage().bytes),
            })?;
            let image = resources::WhiteTexture::new(self.gpu, residency)?;
            *shared = Some(image.clone());
            image
        };
        self.tickets.push(crate::common::renderer::Reservation {
            _shared: None,
            _local: local,
        });
        self.white = Some(image.clone());
        Ok(image)
    }
    fn draw_sprites(
        &mut self,
        target: &Target,
        batch: &reel_ui::frame::FrameSprites,
        outer: Affine,
        at: RecordLocation,
    ) -> Result<(), GpuError> {
        self.composite_supported(batch.composite, at)?;
        let image = self.image_resource(batch.brush.image.resource, at)?;
        let source = image.source.as_ref().and_then(|s| s.lease.upgrade());
        let coverage = source.as_ref().and_then(|s| s.image_coverage());
        if self.sprite_instances(target, batch, outer, at, &image, coverage)? {
            return Ok(());
        }
        self.expand_instances()?;
        let mut mesh = mesh::Mesh::new(self.mesh_allocation());
        mesh.sprites(
            batch,
            outer,
            image.layout,
            image.uv_transform(),
            coverage,
            self.size,
            image.backing.is_some(),
            at,
        )?;
        self.paint_resource(
            target,
            mesh,
            &image,
            [
                batch.brush.sampler.x_extend == Extend::Repeat,
                batch.brush.sampler.y_extend == Extend::Repeat,
            ],
            batch.brush.image.appearance.map(|a| a.transformed(outer)),
            batch.brush.sampler.quality,
        )
    }
    pub(super) fn draw(
        &mut self,
        frame: &FrameDrawing,
        target: &Target,
        draw: &FrameDraw,
        outer: Affine,
        origin: reel_ui::frame::CommandOrigin,
    ) -> Result<(), GpuError> {
        let at = origin.at;
        if !matches!(draw, FrameDraw::Sprites(_)) {
            self.expand_instances()?;
        }
        if !self.capture && self.geometry_policy.reuse && frame.recording(origin).is_some() {
            self.geometry_policy.optional.set(true);
        }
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
            FrameDraw::GlyphRun(run) => return self.glyphs(frame, target, run, outer, origin),
            FrameDraw::Sprites(batch) => return self.draw_sprites(target, batch, outer, at),
            FrameDraw::Mesh(draw) => {
                self.composite_supported(draw.composite, at)?;
                let brush = &draw.brush;
                let image = self.image_resource(brush.image.resource, at)?;
                let sampling = image.sampling(brush.image.source_rect, [false; 2]);
                let mesh = mesh::Mesh::warped_image(
                    self.mesh_allocation(),
                    draw,
                    outer,
                    self.size,
                    image.uv_transform(),
                    sampling,
                    at,
                )?;
                return self.paint_resource(
                    target,
                    mesh,
                    &image,
                    [false; 2],
                    brush.image.appearance.map(|a| a.transformed(outer)),
                    brush.sampler.quality,
                );
            }
            FrameDraw::BlurredRoundedRect(_) => {
                return Err(GpuError::Unsupported {
                    at,
                    record: "blurred rounded rect",
                });
            }
        };
        self.composite_supported(composite, at)?;
        let (image, uv, color, repeat, appearance, quality) = match brush {
            Brush::Solid(c) => {
                let color = c
                    .convert::<LinearSrgb>()
                    .premultiply()
                    .components
                    .map(|v| v * composite.alpha);
                let allocation = self.mesh_allocation();
                let mesh = self.geometry_cache.shapes.lock().unwrap().shape(
                    frame,
                    origin,
                    (shape, fill, stroke),
                    crate::common::recording_cache::ShapeDependency {
                        transform: outer * transform,
                        size: self.size,
                        uv: Affine::IDENTITY,
                        color,
                        sampling: Default::default(),
                    },
                    allocation,
                    crate::common::recording_cache::Scope {
                        budgets: self.budgets,
                        limit: self.gpu.limits.transient_bytes,
                        enabled: !self.capture && self.geometry_policy.reuse,
                    },
                )?;
                return self.paint_solid(target, mesh);
            }
            Brush::Image(brush) => {
                if brush.sampler.quality == ImageQuality::High {
                    return Err(GpuError::Unsupported {
                        at,
                        record: "high-quality image sampling",
                    });
                }
                if brush.sampler.x_extend == Extend::Reflect
                    || brush.sampler.y_extend == Extend::Reflect
                {
                    return Err(GpuError::Unsupported {
                        at,
                        record: "image reflect",
                    });
                }
                let image = self.image_resource(brush.image.resource, at)?;
                let bt = brush_transform.unwrap_or(Affine::IDENTITY);
                let uv = image.uv_transform() * bt;
                let alpha = composite.alpha * brush.sampler.alpha;
                (
                    image,
                    uv,
                    brush.image.color.map(|channel| channel * alpha),
                    [
                        brush.sampler.x_extend == Extend::Repeat,
                        brush.sampler.y_extend == Extend::Repeat,
                    ],
                    brush
                        .image
                        .appearance
                        .map(|appearance| appearance.transformed(outer)),
                    brush.sampler.quality,
                )
            }
            Brush::Gradient(gradient) => {
                let Some(paint) = super::gradient::uniform(
                    gradient,
                    outer * transform * brush_transform.unwrap_or(Affine::IDENTITY),
                    at,
                )?
                else {
                    return Ok(());
                };
                let allocation = self.mesh_allocation();
                let mesh = self.geometry_cache.shapes.lock().unwrap().shape(
                    frame,
                    origin,
                    (shape, fill, stroke),
                    crate::common::recording_cache::ShapeDependency {
                        transform: outer * transform,
                        size: self.size,
                        uv: Affine::IDENTITY,
                        color: [composite.alpha; 4],
                        sampling: Default::default(),
                    },
                    allocation,
                    crate::common::recording_cache::Scope {
                        budgets: self.budgets,
                        limit: self.gpu.limits.transient_bytes,
                        enabled: !self.capture && self.geometry_policy.reuse,
                    },
                )?;
                let white = self.white()?;
                return self.paint_mesh(
                    target,
                    mesh,
                    SampledImage::plain(&white.view),
                    [false; 2],
                    Some(paint),
                );
            }
        };
        let sampling = if let Brush::Image(brush) = brush {
            image.sampling(brush.image.source_rect, repeat)
        } else {
            Default::default()
        };
        let allocation = self.mesh_allocation();
        let mesh = self.geometry_cache.shapes.lock().unwrap().shape(
            frame,
            origin,
            (shape, fill, stroke),
            crate::common::recording_cache::ShapeDependency {
                transform: outer * transform,
                size: self.size,
                uv,
                color,
                sampling,
            },
            allocation,
            crate::common::recording_cache::Scope {
                budgets: self.budgets,
                limit: self.gpu.limits.transient_bytes,
                enabled: !self.capture && self.geometry_policy.reuse,
            },
        )?;
        self.paint_resource(target, mesh, &image, repeat, appearance, quality)
    }
    pub(super) fn image_resource(
        &self,
        handle: reel_ui::resources::ResourceHandle,
        at: RecordLocation,
    ) -> Result<Arc<resources::Image>, GpuError> {
        self.images
            .get(&handle)
            .cloned()
            .ok_or(GpuError::Unsupported {
                at,
                record: "image missing from upload plan",
            })
    }
    fn glyphs(
        &mut self,
        frame: &FrameDrawing,
        target: &Target,
        run: &reel_ui::frame::FrameGlyphRun,
        outer: Affine,
        origin: reel_ui::frame::CommandOrigin,
    ) -> Result<(), GpuError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::GeometryPrepare);
        let at = origin.at;
        if !self.capture && self.geometry_policy.reuse && frame.recording(origin).is_some() {
            self.geometry_policy.optional.set(true);
        }
        self.composite_supported(run.composite, at)?;
        let (color, paint) = match &run.brush {
            Brush::Solid(color) => (
                color
                    .convert::<LinearSrgb>()
                    .premultiply()
                    .components
                    .map(|x| x * run.composite.alpha),
                None,
            ),
            Brush::Gradient(gradient) => {
                let Some(paint) = super::gradient::uniform(
                    gradient,
                    outer * run.transform * run.brush_transform.unwrap_or(Affine::IDENTITY),
                    at,
                )?
                else {
                    return Ok(());
                };
                ([run.composite.alpha; 4], Some(paint))
            }
            Brush::Image(_) => {
                return Err(GpuError::Unsupported {
                    at,
                    record: "image glyph brush",
                });
            }
        };
        let mut page: Option<Arc<super::glyph_cache::Page>> = None;
        let mut batch = mesh::Mesh::new(self.mesh_allocation());
        let density = super::glyph::raster_density(outer * run.transform);
        let mut key = super::glyph_cache::Key::for_run(run, density);
        let dependency = crate::common::recording_cache::GlyphDependency {
            transform: outer * run.transform,
            size: self.size,
            color,
            font: run.font,
        };
        let cached = self
            .geometry_cache
            .glyphs
            .lock()
            .unwrap()
            .get(frame, origin, &dependency);
        if let Some(cached) = cached
            && cached.value().leases.iter().all(|(id, lease)| {
                self.glyphs
                    .entries
                    .get(key.lookup(*id))
                    .is_some_and(|current| Arc::ptr_eq(current, lease))
            })
        {
            for (mesh, page) in &cached.value().segments {
                let mesh = mesh.borrow(self.mesh_allocation())?;
                self.paint_mesh(
                    target,
                    mesh,
                    SampledImage::coverage(page),
                    [false; 2],
                    paint,
                )?;
            }
            return Ok(());
        }
        let mut captured = if !self.capture
            && self.geometry_policy.reuse
            && self.geometry_cache.glyphs.lock().unwrap().observe(
                frame,
                origin,
                &dependency,
                self.budgets,
                self.gpu.limits.transient_bytes,
            ) {
            crate::common::recording_cache::Glyphs::new(
                self.budgets,
                self.gpu.limits.transient_bytes,
            )
        } else {
            None
        };

        for position in &run.glyphs {
            let glyph =
                self.glyphs
                    .entries
                    .get(key.lookup(position.id))
                    .ok_or(GpuError::Unsupported {
                        at,
                        record: "glyph missing from preparation",
                    })?;
            crate::common::recording_cache::Glyphs::lease(
                &mut captured,
                position.id,
                glyph,
                self.budgets,
                self.gpu.limits.transient_bytes,
            );
            let super::glyph_cache::Glyph::Image {
                page: glyph_page,
                origin,
                size,
                offset,
                ..
            } = glyph.as_ref()
            else {
                continue;
            };
            let (origin, size, offset, page_size) = (*origin, *size, *offset, glyph_page.size);
            let next_page = (!page
                .as_ref()
                .is_some_and(|current| Arc::ptr_eq(current, glyph_page)))
            .then(|| glyph_page.clone());
            if let Some(next_page) = next_page
                && let Some(previous) = page.replace(next_page)
            {
                mesh::transform_glyphs(&mut batch, outer * run.transform, self.size, color, at)?;
                crate::common::recording_cache::Glyphs::capture(
                    &mut captured,
                    &mut batch,
                    &previous,
                    self.budgets,
                    self.gpu.limits.transient_bytes,
                );
                self.paint_mesh(
                    target,
                    batch,
                    SampledImage::coverage(&previous),
                    [false; 2],
                    paint,
                )?;
                batch = mesh::Mesh::new(self.mesh_allocation());
            }
            let bounds = crate::common::glyph_plan::bitmap_bounds(
                [position.x, position.y],
                offset,
                size,
                density,
            );
            let visible = (outer * run.transform)
                .transform_rect_bbox(bounds)
                .inflate(1., 1.)
                .intersect(Rect::new(
                    0.,
                    0.,
                    f64::from(self.size[0]),
                    f64::from(self.size[1]),
                ));
            if visible.width() <= 0. || visible.height() <= 0. {
                continue;
            }
            let uv = Rect::new(
                f64::from(origin[0]) / f64::from(page_size[0]),
                f64::from(origin[1]) / f64::from(page_size[1]),
                f64::from(origin[0] + size[0]) / f64::from(page_size[0]),
                f64::from(origin[1] + size[1]) / f64::from(page_size[1]),
            );
            batch.quad(bounds, uv)?;
        }
        if let Some(page) = page {
            mesh::transform_glyphs(&mut batch, outer * run.transform, self.size, color, at)?;
            crate::common::recording_cache::Glyphs::capture(
                &mut captured,
                &mut batch,
                &page,
                self.budgets,
                self.gpu.limits.transient_bytes,
            );
            self.paint_mesh(
                target,
                batch,
                SampledImage::coverage(&page),
                [false; 2],
                paint,
            )?;
        }
        if let Some(captured) = captured {
            self.geometry_cache.glyphs.lock().unwrap().insert(
                frame,
                origin,
                dependency,
                captured,
                self.budgets,
                self.gpu.limits.transient_bytes,
            );
        }
        Ok(())
    }
    pub(super) fn paint_resource(
        &mut self,
        target: &Target,
        mesh: impl Into<crate::common::recording_cache::Reference>,
        image: &super::resources::Image,
        repeat: [bool; 2],
        appearance: Option<ImageAppearance>,
        quality: ImageQuality,
    ) -> Result<(), GpuError> {
        if appearance
            .and_then(|appearance| appearance.gradient)
            .is_some_and(|gradient| gradient.transform.determinant() == 0.)
        {
            return Ok(());
        }
        self.paint_mesh(
            target,
            mesh,
            SampledImage {
                view: &image.view,
                brush_cache: Some(image.brush_cache()),
                coverage: false,
                format: image.texture_format,
                yuv: image.yuv.as_ref(),
                quality,
                source: mesh::PaintSource::Texture,
            },
            repeat,
            image_appearance(image, appearance, quality, repeat),
        )
    }

    fn paint_mesh(
        &mut self,
        target: &Target,
        mesh: impl Into<crate::common::recording_cache::Reference>,
        image: SampledImage<'_>,
        repeat: [bool; 2],
        appearance: Option<super::gradient::Uniform>,
    ) -> Result<(), GpuError> {
        let mesh = mesh.into();
        let SampledImage {
            view: image,
            brush_cache,
            coverage,
            format: texture_format,
            yuv,
            quality,
            source,
        } = image;
        if mesh.indices.is_empty() || self.scissor.empty() {
            return Ok(());
        }
        let clipped = self
            .mesh_clip
            .map(|clip| mesh.clipped(clip, self.mesh_allocation()))
            .transpose()?
            .flatten();
        let mesh = clipped
            .map(crate::common::recording_cache::Reference::from)
            .unwrap_or(mesh);
        if mesh.indices.is_empty() {
            return Ok(());
        }
        let direct = if coverage {
            mesh.direct_coverage(appearance.as_ref())
        } else {
            yuv.is_none()
                .then(|| mesh.direct_paint(source, repeat, appearance.as_ref(), texture_format))
                .flatten()
        };
        let dimensions = image.texture().size();
        let direct = crate::common::sampling_domain::direct_paint(
            &mesh,
            direct,
            [dimensions.width, dimensions.height],
            self.size,
            self.scissor,
            image.texture().mip_level_count(),
        );
        #[cfg(feature = "profiling")]
        if crate::profiling::paint_domain_enabled()
            && !coverage
            && yuv.is_none()
            && source == mesh::PaintSource::Texture
        {
            let mut plain = appearance.unwrap_or_default();
            plain[5][3] = 0.;
            plain[7][3] = 0.;
            let sampling =
                direct.or_else(|| mesh.direct_paint(source, repeat, Some(&plain), texture_format));
            if matches!(
                sampling,
                Some(
                    mesh::DirectPaint::RegionalRgba
                        | mesh::DirectPaint::RegionalBc1
                        | mesh::DirectPaint::RegionalBc3
                )
            ) {
                let scissor = self.scissor.for_vertices(&mesh.vertices, self.size);
                let pixels = u64::from(scissor.width) * u64::from(scissor.height);
                let inner = crate::common::sampling_domain::regional_interior(
                    &mesh,
                    [dimensions.width, dimensions.height],
                    self.size,
                    scissor,
                    image.texture().mip_level_count(),
                );
                crate::profiling::record_paint_domain(crate::profiling::PaintDomain {
                    candidates: 1,
                    single_quads: u64::from(mesh.vertices.len() == 4 && mesh.indices.len() == 6),
                    mipmapped: u64::from(image.texture().mip_level_count() > 1),
                    small_scissors: u64::from(pixels < 65_536),
                    vertices: mesh.vertices.len() as u64,
                    original_pixels: pixels,
                    admitted: u64::from(inner.is_some()),
                    direct_pixels: inner.map_or(0, |s| u64::from(s.width) * u64::from(s.height)),
                    dropped: 0,
                    ..Default::default()
                });
            }
        }
        let mut state = PaintState {
            bounded: mesh.bounded_color.paint(direct, texture_format),
            direct,
            opaque: mesh.opaque_paint(direct),
            image: image.clone(),
            brush: None,
            coverage: coverage && direct.is_none(),
            texture_format,
            yuv: yuv.map(|planes| VideoState {
                chroma: planes.chroma.clone(),
                color: planes.color.clone(),
            }),
            repeat,
            quality,
            appearance: if direct.is_some() { None } else { appearance },
            scissor: self.scissor.for_vertices(&mesh.vertices, self.size),
        };
        if let Some(cache) = brush_cache {
            self.reuse_brush(&mut state, cache);
        }
        self.expand_instances()?;
        self.queue_mesh(target, mesh, state)
    }
    fn queue_mesh(
        &mut self,
        target: &Target,
        mesh: crate::common::recording_cache::Reference,
        state: PaintState,
    ) -> Result<(), GpuError> {
        if self
            .paint_batch
            .as_ref()
            .is_some_and(|batch| batch.geometry.full(&mesh))
        {
            self.flush_draws()?;
        }
        #[cfg(feature = "profiling")]
        if crate::profiling::paint_domain_enabled()
            && self.paint_batch.is_none()
            && self.target_writes.pending(target.slot)
            && state.opaque.is_none()
            && crate::common::target_writes::single_quad(&mesh, self.size)
        {
            crate::profiling::record_paint_domain(crate::profiling::PaintDomain {
                transparent_quads: 1,
                transparent_pixels: u64::from(state.scissor.width)
                    * u64::from(state.scissor.height),
                ..Default::default()
            });
        }
        if let Some(mut batch) = self.paint_batch.take() {
            let result = batch.geometry.push(mesh, state);
            self.paint_batch = Some(batch);
            result
        } else {
            self.paint_batch = Some(PaintBatch {
                target: target.clone(),
                geometry: crate::common::draw_batch::Batch::new(mesh, state)?,
            });
            Ok(())
        }
    }
    fn reuse_brush(&self, state: &mut PaintState, cache: &BrushCache) {
        if state.appearance.is_some()
            || state.yuv.is_some()
            || state.repeat != [false; 2]
            || state.quality == ImageQuality::Low
        {
            return;
        }
        let layout = &self.pipelines.paint_layout;
        let mut cached = cache.0.lock().unwrap();
        if let Some(binding) = cached.as_mut() {
            if binding.layout != *layout {
                // Replace the single slot when the renderer changes quality.
                binding.layout = layout.clone();
                binding.group = self.paint_group(state);
            }
        } else if let Ok(storage) = self
            .budgets
            .transient
            .reserve(size_of::<CachedBrush>() as u64)
        {
            *cached = Some(Box::new(CachedBrush {
                layout: layout.clone(),
                group: self.paint_group(state),
                _storage: storage,
            }));
        }
        state.brush = cached.as_ref().map(|binding| binding.group.clone());
    }

    fn paint_group(&self, state: &PaintState) -> wgpu::BindGroup {
        if let Some(group) = &state.brush {
            return group.clone();
        }
        let device = &self.gpu.device;
        let PaintState {
            image,
            texture_format,
            yuv,
            repeat,
            quality,
            appearance,
            ..
        } = state;
        #[cfg(test)]
        {
            self.gpu
                .upload_creations
                .brush_groups
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        let appearance_buffer = appearance.as_ref().map(|values| {
            #[cfg(test)]
            self.gpu
                .upload_creations
                .appearance_buffers
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("brush appearance"),
                contents: bytemuck::cast_slice(values),
                usage: wgpu::BufferUsages::UNIFORM,
            })
        });
        let samplers = if *quality == ImageQuality::Low {
            &self.pipelines.nearest_samplers
        } else {
            &self.pipelines.samplers
        };
        let sampler = &samplers[usize::from(repeat[0]) + 2 * usize::from(repeat[1])];
        let appearance = appearance_buffer
            .as_ref()
            .unwrap_or_else(|| match texture_format {
                Some(
                    reel_core::texture::TextureFormat::Bc1Rgb
                    | reel_core::texture::TextureFormat::SrgbBc1Rgb,
                ) => &self.pipelines.block_appearance[0],
                Some(
                    reel_core::texture::TextureFormat::Bc3Rgba
                    | reel_core::texture::TextureFormat::SrgbBc3Rgba,
                ) => &self.pipelines.block_appearance[1],
                _ => &self.pipelines.plain_appearance,
            });
        let base = [
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(image),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: appearance.as_entire_binding(),
            },
        ];
        if let Some(yuv) = yuv {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("video brush"),
                layout: &self.pipelines.yuv_layout,
                entries: &[
                    base[0].clone(),
                    base[1].clone(),
                    base[2].clone(),
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&yuv.chroma[0]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(&yuv.chroma[1]),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: yuv.color.as_entire_binding(),
                    },
                ],
            })
        } else {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("reel brush"),
                layout: &self.pipelines.paint_layout,
                entries: &base,
            })
        }
    }
    /// Consume an ordered segment in one pass; uploads remain immutable in flight.
    pub(super) fn flush_draws(&mut self) -> Result<(), GpuError> {
        self.finish_instances()?;
        let Some(batch) = self.paint_batch.take() else {
            return Ok(());
        };
        if batch.geometry.capacity().indices == 0 {
            return Ok(());
        }
        let materials = || {
            batch
                .geometry
                .entries
                .iter()
                .enumerate()
                .filter(|(i, entry)| {
                    *i == 0
                        || !entry
                            .state
                            .same_material(&batch.geometry.entries[*i - 1].state)
                })
        };
        let group_count = materials().count();
        self.transient(
            (group_count * size_of::<(usize, wgpu::BindGroup)>()
                + materials()
                    .filter(|(_, entry)| entry.state.appearance.is_some())
                    .count()
                    * size_of::<crate::common::gradient::Uniform>()) as u64,
        )?;
        let index_format = match batch.geometry.capacity().index_format {
            crate::common::indices::Format::U16 => wgpu::IndexFormat::Uint16,
            crate::common::indices::Format::U32 => wgpu::IndexFormat::Uint32,
        };
        let (storage, local, metadata) = self.geometry_cache.upload_batch(
            self.gpu,
            self.budgets,
            &self.budget_scope,
            &batch.geometry,
            self.geometry_policy,
            &mut self.encoder,
        )?;
        self.tickets.push(super::renderer::Reservation {
            _shared: None,
            _local: local,
        });
        if let Some(local) = metadata {
            self.tickets.push(super::renderer::Reservation {
                _shared: None,
                _local: local,
            });
        }
        if storage.storage.has_staging() {
            self.geometry_policy.optional.set(true);
        }
        self.geometry.push(storage);
        let storage = &self.geometry.last().expect("retained geometry").storage;
        let vertices = &storage.vertices;
        let indices = &storage.indices;
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::DrawPrepare);
        let mut groups = Vec::with_capacity(group_count);
        for (index, entry) in materials() {
            groups.push((index, self.paint_group(&entry.state)));
        }
        let mut pass = self.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("reel ordered draw segment"),
            color_attachments: &[Some(
                batch
                    .target
                    .attachment(self.target_writes.take(batch.target.slot)),
            )],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            multiview_mask: None,
            occlusion_query_set: None,
        });
        pass.set_viewport(
            0.,
            0.,
            batch.target.size[0] as f32,
            batch.target.size[1] as f32,
            0.,
            1.,
        );
        pass.set_vertex_buffer(0, vertices.slice(..));
        pass.set_index_buffer(indices.slice(..), index_format);
        let mut groups = groups.iter().peekable();
        let mut previous_pipeline = None;
        let mut previous_scissor = None;
        for (index, entry) in batch.geometry.entries.iter().enumerate() {
            let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::Draw);
            #[cfg(test)]
            self.gpu
                .upload_creations
                .draws
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let pipeline = if matches!(
                batch.target.texture.format(),
                wgpu::TextureFormat::R8Unorm | wgpu::TextureFormat::R16Float
            ) {
                self.coverage_pipeline
                    .as_ref()
                    .expect("admitted coverage pipeline")
            } else if entry.state.coverage {
                #[cfg(test)]
                self.pipelines
                    .coverage_draws
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                &self.pipelines.coverage
            } else if entry.state.yuv.is_some() {
                &self.pipelines.yuv
            } else if let Some(direct) = entry.state.direct {
                let index = direct as usize;
                #[cfg(test)]
                self.pipelines.direct_draws[index]
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                #[cfg(test)]
                if let Some(opaque) = entry.state.opaque {
                    self.pipelines.opaque_draws[opaque as usize]
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                if let Some(bounded) = self
                    .pipelines
                    .bounded
                    .as_ref()
                    .filter(|_| entry.state.bounded)
                {
                    let index = crate::common::precision::paint_index(direct);
                    if let Some(opaque) = entry.state.opaque {
                        let index = match opaque {
                            mesh::OpaquePaint::Bc1 => 0,
                            mesh::OpaquePaint::Solid => 1,
                            mesh::OpaquePaint::RegionalBc1 => 2,
                        };
                        &self.pipelines.bounded_opaque.as_ref().unwrap()[index]
                    } else {
                        &bounded[index]
                    }
                } else if let Some(opaque) = entry.state.opaque {
                    &self.pipelines.opaque[opaque as usize]
                } else {
                    &self.pipelines.direct[index]
                }
            } else {
                &self.pipelines.paint
            };
            if previous_pipeline != Some(pipeline) {
                pass.set_pipeline(pipeline);
                previous_pipeline = Some(pipeline);
            }
            if previous_scissor != Some(entry.state.scissor) {
                entry.state.scissor.apply(&mut pass);
                previous_scissor = Some(entry.state.scissor);
            }
            if groups.peek().is_some_and(|(start, _)| *start == index) {
                let (_, group) = groups.next().expect("material starts at this draw");
                pass.set_bind_group(0, group, &[]);
            }
            pass.draw_indexed(entry.range.clone(), 0, 0..1);
        }

        Ok(())
    }
}

fn image_appearance(
    image: &resources::Image,
    appearance: Option<ImageAppearance>,
    quality: ImageQuality,
    repeat: [bool; 2],
) -> Option<super::gradient::Uniform> {
    let bounds = if image.backing.is_some() {
        crate::common::appearance::view_bounds(image.layout, image.origin, repeat)
    } else {
        [0.; 4]
    };
    if appearance.is_none() && bounds == [0.; 4] {
        return None;
    }
    Some({
        let mut uniform = appearance.map(appearance_uniform).unwrap_or([[0.; 4]; 10]);
        uniform[9] = bounds;
        uniform[8] = [
            image.layout.content_size[0] as f32 / image.layout.storage_size[0] as f32,
            image.layout.content_size[1] as f32 / image.layout.storage_size[1] as f32,
            match image.texture_format {
                Some(
                    reel_core::texture::TextureFormat::Bc1Rgb
                    | reel_core::texture::TextureFormat::SrgbBc1Rgb,
                ) => 1.,
                Some(
                    reel_core::texture::TextureFormat::Bc3Rgba
                    | reel_core::texture::TextureFormat::SrgbBc3Rgba,
                ) => 2.,
                _ => 0.,
            },
            f32::from(quality == ImageQuality::Low),
        ];
        if uniform[4][3] == 3.
            && image.yuv.is_none()
            && image.encoding == reel_ui::resources::ColorEncoding::Linear
        {
            uniform[4][3] = 4.;
        }
        uniform
    })
}

use crate::common::appearance::appearance_uniform;

#[cfg(test)]
mod tests {
    use super::*;
    use reel_ui::{
        frame::{FrameImage, ImageColorAdjustment, ImageColorGradient},
        resources::ResourceHandle,
    };

    #[test]
    fn image_appearance_uniform_and_frame_wire_preserve_one_value() {
        let adjustment = ImageColorAdjustment {
            saturation: 0.4,
            gain: [1.2, 0.8, 0.5],
            offset: [0.1, -0.2, 0.],
        };
        let gradient = ImageColorGradient {
            colors: [[0.5; 4]; 4],
            transform: Affine::translate((10., 20.)) * Affine::scale_non_uniform(20., 40.),
        };
        for corners in [None, Some(gradient)] {
            let appearance = ImageAppearance::new(corners, adjustment, Default::default()).unwrap();
            let uniform = appearance_uniform(appearance);
            assert_eq!(
                size_of_val(&uniform),
                size_of::<crate::common::gradient::Uniform>()
            );
            assert_eq!(uniform[4][3], 1.);
            assert_eq!(uniform[5][3], f32::from(corners.is_some()));
            assert_eq!(uniform[6], [1.2, 0.8, 0.5, 0.4]);
            assert_eq!(uniform[7], [0.1, -0.2, 0., 1.]);
            if corners.is_some() {
                assert_eq!(uniform[4], [0.05, 0., -0.5, 1.]);
                assert_eq!(uniform[5], [0., 0.025, -0.5, 1.]);
            }
            let image = FrameImage {
                resource: ResourceHandle {
                    registry: 1,
                    slot: 2,
                    generation: 3,
                },
                color: [1.; 4],
                appearance: Some(appearance),
                source_rect: None,
            };
            let encoded = postcard::to_allocvec(&image).unwrap();
            let decoded = postcard::from_bytes::<FrameImage>(&encoded).unwrap();
            assert_eq!(decoded, image);
        }
    }
}

#[path = "draw_instances.rs"]
mod instances;
pub(super) use instances::InstanceBatch;
