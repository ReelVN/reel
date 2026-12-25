//! Exact-position sprite runs retain the ordinary pass and consumer boundaries.
use super::*;
use crate::common::quad_instances::{self, Batch, Input};

impl Context<'_> {
    pub(super) fn sprite_instances(
        &mut self,
        target: &Target,
        batch: &reel_ui::frame::FrameSprites,
        outer: Affine,
        at: RecordLocation,
        image: &resources::Image,
    ) -> Result<bool, GpuError> {
        if self.state.mesh_clip.is_some()
            || image.yuv.is_some()
            || matches!(
                target.texture.format(),
                wgpu::TextureFormat::R8Unorm | wgpu::TextureFormat::R16Float
            )
            || batch.instances.len() < quad_instances::MIN_INSTANCES
        {
            return Ok(false);
        }
        let Some(input) = Input::sprites(
            batch,
            outer,
            image.layout,
            crate::common::replay::schedule::uv(image.layout),
            self.state.size,
            at,
        )?
        else {
            return Ok(false);
        };
        let geometry = Batch::new(&input)?;
        if geometry.instances.is_empty() {
            return Ok(true);
        }
        let appearance = batch.brush.image.appearance.map(|a| a.transformed(outer));
        if appearance
            .and_then(|a| a.gradient)
            .is_some_and(|g| g.transform.determinant() == 0.)
        {
            return Ok(true);
        }
        let repeat = [
            batch.brush.sampler.x_extend == Extend::Repeat,
            batch.brush.sampler.y_extend == Extend::Repeat,
        ];
        let appearance = image_appearance(image, appearance, batch.brush.sampler.quality, repeat);
        let state = PaintState {
            image: image.view.clone(),
            yuv: None,
            coverage: false,
            repeat,
            quality: batch.brush.sampler.quality,
            appearance,
            scissor: geometry.scissor(self.state.scissor, self.state.size),
        };
        if state.scissor.empty() {
            return Ok(true);
        }
        self.flush_draws()?;
        let (group, block) = state.brush(&mut self.uniforms, &self.pipelines)?;
        let storage = self.uniforms.instances(&geometry)?;
        let mut pass = self.encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("reel ordered sprite instances"),
            color_attachments: &[Some(
                target.attachment(self.target_writes.take(target.slot)),
            )],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            multiview_mask: None,
            occlusion_query_set: None,
        });
        pass.set_viewport(0., 0., target.size[0] as f32, target.size[1] as f32, 0., 1.);
        pass.set_pipeline(&self.pipelines.instances);
        state.scissor.apply(&mut pass);
        block.bind(&mut pass, &group);
        storage.bind(&mut pass);
        for start in (0..geometry.instances.len()).step_by(quad_instances::MAX_INSTANCES) {
            let end = (start + quad_instances::MAX_INSTANCES).min(geometry.instances.len());
            let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::Draw);
            pass.draw_indexed(0..6, 0, start as u32..end as u32);
        }
        Ok(true)
    }
}
