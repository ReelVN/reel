use super::*;
use super::{
    programs::{Shader, Target, Values},
    replay::Context,
};
use crate::common::{
    appearance::appearance_uniform,
    glyph,
    glyph_key::{CachedRun, RunKey},
};
use guillotiere::{AllocId, AtlasAllocator, size2};
use reel_ui::{
    frame::{FrameDraw, FrameDrawing, FrameGlyphRun, ImageAppearance, InkBounds, RecordLocation},
    imaging::record::Clip,
    kurbo::Affine,
    peniko::ImageQuality,
};
use std::{cell::RefCell, rc::Weak};
#[path = "draw_instances.rs"]
mod instances;

struct Paint<'a> {
    texture: Option<&'a native::Texture>,
    planes: &'a [native::Texture],
    kind: f32,
    video: &'a [[f32; 4]; 4],
    dimensions: [u32; 2],
    appearance: [[f32; 4]; 10],
    repeat: [bool; 2],
    coverage: bool,
    opaque: bool,
    quality: ImageQuality,
}

pub(super) struct PaintBatch {
    target: Target,
    geometry: crate::common::draw_batch::Batch<PaintState>,
}
#[derive(PartialEq)]
struct PaintState {
    texture: Option<native::Texture>,
    planes: smallvec::SmallVec<[native::Texture; 2]>,
    kind: f32,
    video: [[f32; 4]; 4],
    dimensions: [u32; 2],
    appearance: [[f32; 4]; 10],
    repeat: [bool; 2],
    quality: ImageQuality,
    shader: programs::PaintKind,
    blend: native::Blend,
    scissor: crate::common::scissor::Scissor,
}

impl PaintState {
    // Only video shaders read chroma. NV12 shares its interleaved plane
    // between the two declared chroma slots. RGBA and glyphs use slot 0.
    fn bind<'a>(
        &'a self,
        gpu: &super::ownership::Device,
        shader: &'a Shader,
        size: [u32; 2],
        values: &mut Values<'a>,
    ) -> Result<smallvec::SmallVec<[&'a native::Texture; 3]>, GpuError> {
        let repeat = if self.appearance[9] != [0.; 4] {
            [false; 2]
        } else {
            self.repeat
        };
        let mut textures = smallvec::SmallVec::new();
        if let Some(texture) = &self.texture {
            gpu.set_repeat(texture, repeat)?;
            textures.push(texture);
            values.extend(shader.int("u_image", 0));
        }
        if let Some(u) = self.planes.first() {
            for plane in &self.planes {
                gpu.set_repeat(plane, self.repeat)?;
            }
            textures.push(u);
            textures.push(self.planes.get(1).unwrap_or(u));
            values.extend(shader.int("u_chroma_u", 1));
            values.extend(shader.int("u_chroma_v", 2));
            values.extend(shader.array("u_video[0]", &self.video));
            values.extend(shader.float("u_video_kind", self.kind));
        }
        values.extend(shader.vec2("u_dimensions", self.dimensions.map(|n| n as f32)));
        values.extend(shader.vec2("u_output_size", size.map(|n| n as f32)));
        values.extend(shader.vec2("u_repeat", self.repeat.map(f32::from)));
        values.extend(shader.array("u_appearance[0]", &self.appearance));
        Ok(textures)
    }

    fn filter(&self) -> native::TextureFilter {
        if self.quality == ImageQuality::Low {
            native::TextureFilter::Nearest
        } else {
            native::TextureFilter::Linear
        }
    }
}

pub(super) struct Page {
    storage: resources::Textures,
    allocator: RefCell<AtlasAllocator>,
    size: [u32; 2],
}
struct GlyphImage {
    page: Rc<Page>,
    allocation: AllocId,
    origin: [u32; 2],
    size: [u32; 2],
    offset: [f64; 2],
}
pub(super) struct Glyph {
    image: Option<GlyphImage>,
    ready: std::cell::Cell<bool>,
}
impl Drop for Glyph {
    fn drop(&mut self) {
        if let Some(image) = &self.image {
            image
                .page
                .allocator
                .borrow_mut()
                .deallocate(image.allocation);
        }
    }
}
#[derive(Default)]
pub(super) struct GlyphCache {
    entries: hashbrown::HashMap<RunKey, CachedRun<Rc<Glyph>>>,
    pages: Vec<Weak<Page>>,
    staging: Vec<u8>,
    pending_glyphs: Vec<Rc<Glyph>>,
}
impl GlyphCache {
    pub fn discard_unready(&mut self) {
        self.entries
            .retain(|_, run| run.retain(|glyph| glyph.ready.get()));
    }
    pub fn flush_uploads(
        &mut self,
        gpu: &super::ownership::Device,
        uploads: &mut crate::common::glyph_upload::Batch<Rc<Glyph>>,
    ) -> Result<(), GpuError> {
        uploads.flush(
            |a, b| {
                Rc::ptr_eq(
                    &a.image.as_ref().unwrap().page,
                    &b.image.as_ref().unwrap().page,
                )
            },
            |upload| {
                let stride = upload.size[0] as usize;
                let bytes = stride * upload.size[1] as usize;
                // Coalesced uploads include gaps and glyph borders. Clear all
                // active rows, including bytes left by a larger previous patch.
                self.staging.resize(bytes, 0);
                let data = self.staging.as_mut_slice();
                data.fill(0);
                upload.write_rows(stride, |start, source| {
                    data[start..start + source.len()].copy_from_slice(source)
                });
                gpu.upload(
                    &upload.owner.image.as_ref().unwrap().page.storage.planes[0],
                    upload.origin,
                    upload.size,
                    data,
                    stride,
                )?;
                Ok(())
            },
            |glyph| glyph.ready.set(true),
        )
    }
    pub fn prune_idle(&mut self) {
        self.staging = Vec::new();
        self.entries
            .retain(|_, run| run.retain(|glyph| Rc::strong_count(glyph) > 1));
        self.pages.retain(|page| page.strong_count() != 0);
    }
    pub fn prune(&mut self) {
        self.entries.retain(|_, run| !run.source.is_released());
        self.pages.retain(|page| page.strong_count() != 0);
    }
    pub fn take_uploads(&mut self) -> Vec<Rc<Glyph>> {
        std::mem::take(&mut self.pending_glyphs)
    }
    pub fn after_drain(&mut self) {
        self.pending_glyphs.clear();
    }
    fn upload(
        &mut self,
        gpu: &super::ownership::Device,
        bitmap: Option<glyph::GlyphBitmap>,
        uploads: &mut crate::common::glyph_upload::Batch<Rc<Glyph>>,
    ) -> Result<Rc<Glyph>, GpuError> {
        let max = gpu.capabilities().max_texture_size;
        let Some(bitmap) = bitmap else {
            return Ok(Rc::new(Glyph {
                image: None,
                ready: std::cell::Cell::new(true),
            }));
        };
        let requested = size2(bitmap.size[0] as i32 + 2, bitmap.size[1] as i32 + 2);
        self.pages.retain(|page| page.strong_count() != 0);
        let found = self
            .pages
            .iter()
            .filter_map(Weak::upgrade)
            .find_map(|page| {
                let allocation = page.allocator.borrow_mut().allocate(requested)?;
                Some((page, allocation))
            });
        let (page, allocation) = if let Some(found) = found {
            found
        } else {
            let size = [
                512.min(max).max(requested.width as u32),
                512.min(max).max(requested.height as u32),
            ];
            let bytes = super::super::texture_bytes(size, native::TextureFormat::Luma8)?;
            if bytes > gpu.pool.available(Domain::Texture) {
                self.prune_idle();
            }
            let mut storage = resources::Textures::allocate(gpu, bytes)?;
            storage.planes.push(gpu.create_texture(
                size,
                native::TextureFormat::Luma8,
                native::TextureMemory::Cdram,
            )?);
            let mut allocator = AtlasAllocator::new(size2(size[0] as i32, size[1] as i32));
            let allocation = allocator.allocate(requested).ok_or(GpuError::InvalidSize)?;
            let page = Rc::new(Page {
                storage,
                allocator: RefCell::new(allocator),
                size,
            });
            self.pages.push(Rc::downgrade(&page));
            (page, allocation)
        };
        let origin = [
            allocation.rectangle.min.x as u32 + 1,
            allocation.rectangle.min.y as u32 + 1,
        ];
        let glyph = Rc::new(Glyph {
            ready: std::cell::Cell::new(false),
            image: Some(GlyphImage {
                page: page.clone(),
                allocation: allocation.id,
                origin,
                size: bitmap.size,
                offset: [bitmap.x, bitmap.y],
            }),
        });
        self.pending_glyphs.push(glyph.clone());
        if uploads.full(&bitmap) {
            self.flush_uploads(gpu, uploads)?;
        }
        uploads.push(glyph.clone(), [origin[0] - 1, origin[1] - 1], bitmap);
        Ok(glyph)
    }
}

impl crate::common::glyph_plan::Prepare for Context<'_> {
    fn finish(&mut self) -> Result<(), GpuError> {
        self.glyph_cache
            .flush_uploads(self.gpu, &mut self.glyph_uploads)
    }

    fn run(
        &mut self,
        frame: &FrameDrawing,
        run: &FrameGlyphRun,
        density: f64,
        origin: reel_ui::frame::CommandOrigin,
        measure_ink: bool,
    ) -> Result<InkBounds, GpuError> {
        let at = origin.at;
        let key = RunKey::new(run, density);
        let mut raster = None;
        let mut ink = InkBounds::Empty;
        for (chunk, positions) in run.glyphs.chunks(32).enumerate() {
            let cached = self.glyph_cache.entries.get(&key);
            let mut missing = smallvec::SmallVec::<[usize; 32]>::new();
            // Pin hits before atlas allocation can evict idle entries.
            for (offset, position) in positions.iter().enumerate() {
                if let Some(glyph) = cached.and_then(|c| c.glyphs.get(&position.id)) {
                    self.glyphs.push(glyph.clone());
                } else if !missing.iter().any(|&i| run.glyphs[i].id == position.id) {
                    missing.push(chunk * 32 + offset);
                }
            }
            if !missing.is_empty() {
                let raster = match &mut raster {
                    Some(raster) => raster,
                    None => raster.insert(glyph::RasterRun::new(frame, run, density, at)?),
                };
                let limit = self.gpu.capabilities().max_texture_size.saturating_sub(2);
                let contexts = &self.workers.raster;
                let prepare = || raster.batch(contexts, &missing, limit);
                let bitmaps = if missing.len() >= 2 {
                    self.workers.pool.install(prepare)
                } else {
                    prepare()
                };

                for (&i, bitmap) in missing.iter().zip(bitmaps) {
                    let glyph =
                        self.glyph_cache
                            .upload(self.gpu, bitmap?, &mut self.glyph_uploads)?;
                    self.glyphs.push(glyph.clone());
                    self.glyph_cache
                        .entries
                        .entry_ref(&key)
                        .or_insert_with(|| CachedRun::new(raster.source.downgrade()))
                        .glyphs
                        .insert(run.glyphs[i].id, glyph);
                }
            }
            if measure_ink {
                let ready = &self.glyph_cache.entries[&key];
                for position in positions {
                    if let Some(image) = &ready.glyphs[&position.id].image {
                        ink = crate::common::glyph_plan::union(
                            ink,
                            InkBounds::Rect(crate::common::glyph_plan::bitmap_bounds(
                                [position.x, position.y],
                                image.offset,
                                image.size,
                                density,
                            )),
                        );
                    }
                }
            }
        }
        Ok(ink)
    }
}

impl Context<'_> {
    /// Project a complete linear offscreen source back into its parent pixels.
    /// Flush both sides of the dependency before its scratch storage is reused.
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
        self.ensure_sampled(&source.view)?;
        let mesh = crate::common::effect_plan::projected_source(
            source.size,
            parent_to_source,
            self.state.size,
            opacity,
            at,
        )?;
        self.paint_mesh(
            target,
            mesh,
            Paint {
                texture: Some(&source.view),
                planes: &[],
                kind: 0.,
                video: &[[0.; 4]; 4],
                dimensions: source.view.size(),
                appearance: [[0.; 4]; 10],
                repeat: [false; 2],
                opaque: false,
                coverage: false,
                quality: ImageQuality::Medium,
            },
        )?;
        self.flush_draws()
    }

    pub fn white(&mut self) -> Result<Rc<Image>, GpuError> {
        self.image_cache.white(self.gpu)
    }
    pub fn clip(
        &mut self,
        target: &Target,
        clip: &Clip,
        outer: Affine,
        at: RecordLocation,
    ) -> Result<(), GpuError> {
        let mesh =
            self.geometry_cache
                .shapes
                .tessellators
                .clip(clip, outer, self.state.size, at)?;
        self.paint_solid(target, mesh, None)
    }
    fn paint_solid(
        &mut self,
        target: &Target,
        mesh: impl Into<crate::common::recording_cache::Reference>,
        paint: Option<crate::common::gradient::Uniform>,
    ) -> Result<(), GpuError> {
        self.paint_mesh(
            target,
            mesh,
            Paint {
                texture: None,
                planes: &[],
                kind: 0.,
                video: &[[0.; 4]; 4],
                dimensions: [1, 1],
                appearance: paint.unwrap_or_default(),
                repeat: [false; 2],
                opaque: true,
                coverage: false,
                quality: ImageQuality::Medium,
            },
        )
    }
    pub(super) fn draw(
        &mut self,
        current: &crate::common::replay::Stream<'_, Target>,
        draw: &FrameDraw,
        origin: reel_ui::frame::CommandOrigin,
    ) -> Result<(), GpuError> {
        use crate::common::replay::schedule::Primitive;
        let target = current.scopes.last().target();
        let outer = current.transform;
        let primitive = current.primitive(
            draw,
            origin,
            &mut self.geometry_cache.shapes,
            self.capture,
            |handle| {
                self.images
                    .get(&handle)
                    .map(|image| (image.clone(), image.layout))
            },
        )?;
        match primitive {
            None => Ok(()),
            Some(Primitive::Color(mesh, paint)) => self.paint_solid(target, mesh, paint),
            Some(Primitive::Image(mesh, image, repeat, appearance, quality)) => {
                self.paint_resource(target, mesh, &image, repeat, appearance, quality)
            }
            Some(Primitive::Sprites(batch, image)) => {
                let mut geometry = std::mem::take(&mut self.geometry_cache.sprites);
                let result =
                    self.draw_sprites(target, batch, outer, origin.at, &image, &mut geometry);
                self.geometry_cache.sprites = geometry;
                result
            }
            Some(Primitive::Glyphs(run, paint)) => {
                self.glyphs(current.cursor.drawing, target, run, outer, origin, paint)
            }
        }
    }
    fn glyphs(
        &mut self,
        frame: &FrameDrawing,
        target: &Target,
        run: &FrameGlyphRun,
        outer: Affine,
        origin: reel_ui::frame::CommandOrigin,
        (color, paint): crate::common::replay::schedule::GlyphPaint,
    ) -> Result<(), GpuError> {
        use crate::common::recording_cache::{GlyphDependency, Tile};
        let dependency = GlyphDependency {
            transform: outer * run.transform,
            size: self.state.size,
            color,
            font: run.font,
        };
        let key = RunKey::new(
            run,
            crate::common::glyph::raster_density(dependency.transform),
        );
        let residents = self.glyph_cache.entries.get(&key).map(|run| &run.glyphs);
        let segments = self.geometry_cache.glyphs.project(
            (frame, origin),
            run,
            dependency,
            residents,
            |glyph| {
                let image = glyph.image.as_ref()?;
                Some(Tile {
                    page: &image.page,
                    extent: image.page.size,
                    origin: image.origin,
                    size: image.size,
                    offset: image.offset,
                })
            },
            self.capture,
        )?;
        for (mesh, page) in segments {
            self.paint_glyph_mesh(target, mesh, &page, paint)?;
        }
        Ok(())
    }
    fn paint_glyph_mesh(
        &mut self,
        target: &Target,
        mesh: impl Into<crate::common::recording_cache::Reference>,
        page: &Page,
        paint: Option<crate::common::gradient::Uniform>,
    ) -> Result<(), GpuError> {
        self.paint_mesh(
            target,
            mesh,
            Paint {
                texture: Some(&page.storage.planes[0]),
                planes: &[],
                kind: 0.,
                video: &[[0.; 4]; 4],
                dimensions: page.size,
                appearance: paint.unwrap_or([[0.; 4]; 10]),
                repeat: [false; 2],
                opaque: false,
                coverage: true,
                quality: ImageQuality::Medium,
            },
        )
    }
    fn paint_resource(
        &mut self,
        target: &Target,
        mesh: impl Into<crate::common::recording_cache::Reference>,
        image: &Image,
        repeat: [bool; 2],
        appearance: Option<ImageAppearance>,
        quality: ImageQuality,
    ) -> Result<(), GpuError> {
        let Some(paint) = Paint::image(image, repeat, appearance, quality) else {
            return Ok(());
        };
        self.paint_mesh(target, mesh, paint)
    }
    fn paint_mesh(
        &mut self,
        target: &Target,
        mesh: impl Into<crate::common::recording_cache::Reference>,
        paint: Paint<'_>,
    ) -> Result<(), GpuError> {
        let mesh = mesh.into();
        if mesh.indices.is_empty() || self.state.scissor.empty() {
            return Ok(());
        }
        let clipped = self
            .state
            .mesh_clip
            .map(|clip| mesh.clipped(clip))
            .transpose()?
            .flatten();
        let mesh = clipped
            .map(crate::common::recording_cache::Reference::from)
            .unwrap_or(mesh);
        if mesh.indices.is_empty() {
            return Ok(());
        }
        // A batched draw can mix atlas rectangles, but its sampling program
        // must agree for the whole range. Each mesh has one source window.
        let windowed = mesh.vertices[0].source_window != [0.; 4];
        let mut scissor = self.state.scissor;
        let size = target.view.size();
        if self.state.size == size
            && !scissor.tile_exact(32, size)
            && scissor.covers(size, mesh.vertices.iter().map(|v| v.position))
        {
            scissor = crate::common::scissor::Scissor::full(size);
        }
        let state = paint.state(scissor, windowed, || {
            mesh.vertices.iter().all(|v| v.color[3] == 1.)
        });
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
        if let Some(batch) = &mut self.paint_batch {
            batch.geometry.push(mesh, state)
        } else {
            self.paint_batch = Some(PaintBatch {
                target: target.clone(),
                geometry: crate::common::draw_batch::Batch::new(mesh, state)?,
            });
            Ok(())
        }
    }
    /// Flush before target clearing, composition, or leaving the replay stream.
    pub(super) fn flush_draws(&mut self) -> Result<(), GpuError> {
        let Some(batch) = self.paint_batch.take() else {
            return Ok(());
        };
        if batch.geometry.capacity().indices == 0 {
            return Ok(());
        }
        self.ensure_target(&batch.target)?;
        let storage =
            super::geometry::upload_batch(self.geometry_cache, self.gpu, &batch.geometry)?;
        self.buffers.push(storage);
        let storage = &self.buffers.last().expect("retained draw buffers").storage;
        let vertices = &storage.vertices;
        let indices = &storage.indices;
        for entry in batch.geometry.entries {
            let state = entry.state;
            let scissor = state.scissor;
            if scissor.empty() {
                continue;
            }
            let program = state.shader;
            let shader = self.programs.paint.get(
                self.gpu,
                program,
                !scissor.tile_exact(32, batch.target.view.size()),
                false,
            )?;
            let mut values = Values::new();
            let textures = state.bind(self.gpu, shader, self.state.size, &mut values)?;
            let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::Draw);
            self.gpu.draw_filtered(
                native::Draw {
                    target: native::Target::Framebuffer(&batch.target.framebuffer),
                    size: self.state.size,
                    program: &shader.program,
                    vertices,
                    instances: None,
                    indices: Some(indices),
                    range: entry.range.clone(),
                    textures: &textures,
                    uniforms: &values,
                    blend: state.blend,
                    scissor: Some([scissor.x, scissor.y, scissor.width, scissor.height]),
                },
                state.filter(),
                #[cfg(feature = "profiling")]
                program.diagnostic_label(),
            )?;
        }
        Ok(())
    }
}
