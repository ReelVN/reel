#[path = "draw_instances.rs"]
mod instances;
use super::{GpuError, mesh, pipeline::Pipelines, replay::Context, resources, targets::Target};
use reel_ui::frame::{FrameDraw, FrameDrawing, ImageAppearance, RecordLocation};
use reel_ui::{
    imaging::record::Clip,
    kurbo::Affine,
    peniko::{Extend, ImageQuality},
};
use std::sync::Arc;

pub(super) struct PaintBatch {
    target: Target,
    geometry: crate::common::draw_batch::Batch<PaintState>,
}
#[derive(PartialEq)]
struct VideoState {
    chroma: [wgpu::TextureView; 2],
    color: reel_core::image::YuvColor,
    layout: reel_core::image::Yuv420Layout,
}
#[derive(PartialEq)]
struct PaintState {
    image: wgpu::TextureView,
    coverage: bool,
    yuv: Option<VideoState>,
    repeat: [bool; 2],
    quality: ImageQuality,
    appearance: Option<super::gradient::Uniform>,
    scissor: super::targets::Scissor,
}
impl PaintState {
    fn same_material(&self, other: &Self) -> bool {
        self.image == other.image
            && self.yuv == other.yuv
            && self.repeat == other.repeat
            && self.quality == other.quality
            && self.appearance == other.appearance
    }
}

struct SampledImage<'a> {
    view: &'a wgpu::TextureView,
    coverage: bool,
    yuv: Option<&'a super::video::Planes>,
    quality: ImageQuality,
}
impl<'a> SampledImage<'a> {
    fn coverage(page: &'a super::glyph_cache::Page) -> Self {
        Self {
            coverage: true,
            ..Self::plain(&page.view)
        }
    }
    fn plain(view: &'a wgpu::TextureView) -> Self {
        Self {
            view,
            coverage: false,
            yuv: None,
            quality: ImageQuality::Medium,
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
        let mut mesh = mesh::Mesh::new();
        crate::common::effect_plan::projected_source(
            &mut mesh,
            source.size,
            source.storage_size(),
        )?;
        mesh::transform_glyphs(
            &mut mesh,
            parent_to_source.inverse(),
            self.state.size,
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

    pub(super) fn clip(
        &mut self,
        target: &Target,
        clip: &Clip,
        outer: Affine,
        at: RecordLocation,
    ) -> Result<(), GpuError> {
        let mesh = self
            .geometry_cache
            .shapes
            .lock()
            .unwrap()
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
        let white = self.white()?;
        self.paint_mesh(
            target,
            mesh,
            SampledImage::plain(&white.view),
            [false; 2],
            paint,
        )
    }
    fn white(&mut self) -> Result<Arc<resources::WhiteTexture>, GpuError> {
        if let Some(image) = &self.white {
            return Ok(image.clone());
        }
        let bytes = resources::WhiteTexture::BYTES;
        let mut shared = self.white_cache.lock().unwrap();
        let image = if let Some(image) = shared.as_ref() {
            image.clone()
        } else {
            let pool = self.budgets;
            self.image_cache.make_room(pool, bytes);
            self.glyph_cache.make_room(pool, bytes);
            let image = resources::WhiteTexture::new(self.gpu, pool)?;
            *shared = Some(image.clone());
            image
        };
        self.white = Some(image.clone());
        Ok(image)
    }
    fn draw_sprites(
        &mut self,
        target: &Target,
        batch: &reel_ui::frame::FrameSprites,
        outer: Affine,
        at: RecordLocation,
        image: &resources::Image,
    ) -> Result<(), GpuError> {
        if self.sprite_instances(target, batch, outer, at, image)? {
            return Ok(());
        }
        let mut mesh = mesh::Mesh::new();
        mesh.sprites(
            batch,
            outer,
            image.layout,
            crate::common::replay::schedule::uv(image.layout),
            self.state.size,
            at,
        )?;
        self.paint_resource(
            target,
            mesh,
            image,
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
            &mut self.geometry_cache.shapes.lock().unwrap(),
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
                self.draw_sprites(target, batch, outer, origin.at, &image)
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
        run: &reel_ui::frame::FrameGlyphRun,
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
        let key = super::glyph_cache::RunKey::new(
            run,
            crate::common::glyph::raster_density(dependency.transform),
        );
        let residents = self.glyphs.entries.get(&key).map(|run| &run.glyphs);
        let segments = self.geometry_cache.glyphs.lock().unwrap().project(
            (frame, origin),
            run,
            dependency,
            residents,
            |glyph| {
                let super::glyph_cache::Glyph::Image {
                    page,
                    origin,
                    size,
                    offset,
                    ..
                } = glyph.as_ref()
                else {
                    return None;
                };
                Some(Tile {
                    page,
                    extent: page.size,
                    origin: *origin,
                    size: *size,
                    offset: *offset,
                })
            },
            self.capture,
        )?;
        for (mesh, page) in segments {
            self.paint_mesh(
                target,
                mesh,
                SampledImage::coverage(&page),
                [false; 2],
                paint,
            )?;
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
                coverage: false,
                yuv: image.yuv.as_ref(),
                quality,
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
            coverage,
            yuv,
            quality,
        } = image;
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
        let state = PaintState {
            image: image.clone(),
            coverage,
            yuv: yuv.map(|planes| VideoState {
                chroma: planes.chroma.clone(),
                color: planes.color,
                layout: planes.layout,
            }),
            repeat,
            quality,
            appearance,
            scissor: self
                .state
                .scissor
                .for_vertices(&mesh.vertices, self.state.size),
        };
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
}
impl PaintState {
    fn brush(
        &self,
        uniforms: &mut super::uniform::Batch<'_>,
        pipelines: &Pipelines,
    ) -> Result<(wgpu::BindGroup, super::uniform::Uniform), GpuError> {
        let video_bytes = if self.yuv.is_some() { 64 } else { 0 };
        let (uniform, [appearance, conversion, _]) =
            uniforms.allocate([size_of::<super::gradient::Uniform>(), video_bytes, 0])?;
        if let Some(values) = &self.appearance {
            appearance.copy_from_slice(bytemuck::cast_slice(values));
        }
        let PaintState {
            image,
            repeat,
            quality,
            ..
        } = self;
        let samplers = if *quality == ImageQuality::Low {
            &pipelines.nearest_samplers
        } else {
            &pipelines.samplers
        };
        let index = if self.appearance.is_some_and(|a| a[9] != [0.; 4]) {
            0
        } else {
            usize::from(repeat[0]) + 2 * usize::from(repeat[1])
        };
        let layout = if self.yuv.is_some() {
            &pipelines.yuv_layout
        } else {
            &pipelines.paint_layout
        };
        let mut textures = super::bindings::Textures::new(layout);
        textures.texture(0, image).sampler(1, &samplers[index]);
        if let Some(yuv) = &self.yuv {
            use reel_core::image::{Yuv420Layout, YuvTransfer};
            let mut words = [[0f32; 4]; 4];
            words[..3].copy_from_slice(&yuv.color.rgb_rows());
            words[3][0] = f32::from(yuv.color.transfer == YuvTransfer::Srgb);
            words[3][1] = f32::from(yuv.layout == Yuv420Layout::Nv12);
            conversion.copy_from_slice(bytemuck::cast_slice(&words));
            textures
                .texture(3, &yuv.chroma[0])
                .texture(4, &yuv.chroma[1]);
        }
        Ok((textures.bind(uniforms.gpu), uniform))
    }

    fn pipeline<'a>(
        &self,
        pipelines: &'a Pipelines,
        coverage_target: Option<&'a wgpu::RenderPipeline>,
    ) -> &'a wgpu::RenderPipeline {
        if let Some(pipeline) = coverage_target {
            pipeline
        } else if self.coverage {
            &pipelines.coverage
        } else if self.yuv.is_some() {
            &pipelines.yuv
        } else {
            &pipelines.paint
        }
    }
}

impl Context<'_> {
    /// Consume an ordered segment in one pass; uploads remain immutable in flight.
    pub(super) fn flush_draws(&mut self) -> Result<(), GpuError> {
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
                .chunk_by(|a, b| a.state.same_material(&b.state))
        };
        let storage = self.uniforms.mesh(&batch.geometry)?;
        let coverage_target = matches!(
            batch.target.texture.format(),
            wgpu::TextureFormat::R8Unorm | wgpu::TextureFormat::R16Float
        )
        .then(|| {
            self.coverage_pipeline
                .as_deref()
                .expect("admitted coverage pipeline")
        });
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
        storage.bind(&mut pass);
        let mut previous_pipeline = None;
        let mut previous_scissor = None;
        for run in materials() {
            let (brush, block) = run[0].state.brush(&mut self.uniforms, &self.pipelines)?;
            block.bind(&mut pass, &brush);
            for entry in run {
                let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::Draw);
                let pipeline = entry.state.pipeline(&self.pipelines, coverage_target);
                if previous_pipeline != Some(pipeline) {
                    pass.set_pipeline(pipeline);
                    previous_pipeline = Some(pipeline);
                }
                if previous_scissor != Some(entry.state.scissor) {
                    entry.state.scissor.apply(&mut pass);
                    previous_scissor = Some(entry.state.scissor);
                }
                pass.draw_indexed(entry.range.clone(), 0, 0..1);
            }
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
    let bounds = crate::common::appearance::view_bounds(image.layout, repeat);
    if appearance.is_none() && bounds == [0.; 4] {
        return None;
    }
    Some({
        let mut uniform = appearance.map(appearance_uniform).unwrap_or([[0.; 4]; 10]);
        uniform[9] = bounds;
        uniform[8] = [
            image.layout.scaled_size[0] as f32 / image.size[0] as f32,
            image.layout.scaled_size[1] as f32 / image.size[1] as f32,
            0.,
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
