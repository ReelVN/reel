//! Ordered instance runs retain material state and completion-owned storage.
use super::*;
use crate::common::quad_instances::{self, Batch};
impl<'a> Paint<'a> {
    pub(super) fn image(
        image: &'a Image,
        repeat: [bool; 2],
        appearance: Option<ImageAppearance>,
        quality: ImageQuality,
    ) -> Option<Self> {
        if appearance
            .and_then(|a| a.gradient)
            .is_some_and(|g| g.transform.determinant() == 0.)
        {
            return None;
        }
        let mut values = appearance.map(appearance_uniform).unwrap_or([[0.; 4]; 10]);
        values[9] = crate::common::appearance::view_bounds(image.layout, repeat);
        // Strided imports clamp in hardware. Reuse the trimmed-image shader's
        // signed view for repeated axes, including bilinear edge blending.
        if image.kind == 0.
            && image.storage.planes[0].is_read_only()
            && repeat.contains(&true)
            && values[9] == [0.; 4]
        {
            values[9] = [
                0.,
                0.,
                if repeat[0] { -1. } else { 1. },
                if repeat[1] { -1. } else { 1. },
            ];
        }
        values[8] = [
            image.layout.scaled_size[0] as f32 / image.layout.storage_size[0] as f32,
            image.layout.scaled_size[1] as f32 / image.layout.storage_size[1] as f32,
            image.padding_u(),
            f32::from(quality == ImageQuality::Low),
        ];
        if values[4][3] == 3. && image.kind == 0. && image.encoding == ColorEncoding::Linear {
            values[4][3] = 4.;
        }
        Some(Self {
            texture: &image.storage.planes[0],
            planes: &image.storage.planes[1..],
            kind: image.kind,
            video: &image.video,
            dimensions: image.layout.storage_size,
            appearance: values,
            repeat,
            coverage: image.coverage,
            quality,
        })
    }
    pub(super) fn state(self, scissor: crate::common::scissor::Scissor) -> PaintState {
        PaintState {
            texture: self.texture.clone(),
            planes: self.planes.iter().cloned().collect(),
            kind: self.kind,
            video: *self.video,
            dimensions: self.dimensions,
            appearance: self.appearance,
            repeat: self.repeat,
            quality: self.quality,
            coverage: self.coverage,
            scissor,
        }
    }
}
impl PaintState {
    pub(super) fn shader_kind(&self) -> super::super::programs::PaintKind {
        use super::super::programs::PaintKind;
        let styled = self.appearance[5][3] != 0. || self.appearance[7][3] != 0.;
        if self.kind > 0. {
            if styled {
                PaintKind::VideoAppearance
            } else {
                PaintKind::Video
            }
        } else if self.coverage {
            if self.appearance[4][3] == 2. {
                PaintKind::GlyphGradient
            } else {
                PaintKind::Coverage
            }
        } else if self.appearance[4][3] >= 3. {
            PaintKind::Packed
        } else if self.appearance[4][3] == 2. {
            PaintKind::Gradient
        } else if styled {
            PaintKind::Appearance
        } else {
            PaintKind::Rgba
        }
    }
}
impl Context<'_> {
    pub(super) fn draw_sprites(
        &mut self,
        target: &Target,
        batch: &reel_ui::frame::FrameSprites,
        outer: Affine,
        at: RecordLocation,
        image: &Image,
        geometry: &mut Batch,
    ) -> Result<(), GpuError> {
        geometry.project(batch, outer, image.layout, self.state.size, at)?;
        if geometry.instances.is_empty() || self.state.scissor.empty() {
            return Ok(());
        }
        let Some(paint) = Paint::image(
            image,
            geometry.repeat,
            batch.brush.image.appearance.map(|a| a.transformed(outer)),
            batch.brush.sampler.quality,
        ) else {
            return Ok(());
        };
        if self.state.mesh_clip.is_some()
            || image.kind != 0.
            || target.view.format() == native::TextureFormat::Coverage8
            || geometry.instances.len() < quad_instances::MIN_INSTANCES
        {
            return self.paint_mesh(target, geometry.mesh()?, paint);
        }
        let state = paint.state(self.state.scissor);
        self.flush_draws()?;
        self.ensure_target(target)?;
        let storage =
            super::super::geometry::upload_instances(self.geometry_cache, self.gpu, geometry)?;
        self.buffers.push(storage);
        let storage = &self.buffers.last().unwrap().storage;
        let shader = self.programs.paint.get(
            self.gpu,
            state.shader_kind(),
            !state.scissor.tile_exact(32, target.view.size()),
            true,
        )?;
        let mut values = Values::new();
        let textures = state.bind(self.gpu, shader, self.state.size, &mut values)?;
        for start in (0..geometry.instances.len()).step_by(quad_instances::MAX_INSTANCES) {
            let end = (start + quad_instances::MAX_INSTANCES).min(geometry.instances.len());
            let _draw = reel_core::profile::Scope::new(reel_core::profile::Phase::Draw);
            self.gpu.draw_filtered(
                native::Draw {
                    target: native::Target::Framebuffer(&target.framebuffer),
                    size: self.state.size,
                    program: &shader.program,
                    vertices: &storage.vertices,
                    instances: Some(native::DrawInstances {
                        vertices: storage.instances.as_deref().unwrap(),
                        range: start as u32..end as u32,
                    }),
                    indices: Some(&storage.indices),
                    range: 0..6,
                    textures: &textures,
                    uniforms: &values,
                    blend: native::Blend::Premultiplied,
                    scissor: Some([
                        state.scissor.x,
                        state.scissor.y,
                        state.scissor.width,
                        state.scissor.height,
                    ]),
                },
                state.filter(),
                #[cfg(feature = "profiling")]
                state.shader_kind().diagnostic_label(),
            )?;
        }
        Ok(())
    }
}
