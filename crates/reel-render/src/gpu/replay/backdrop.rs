//! Finite source blends copy only the parent pixels their output can consume.
use super::*;
use crate::common::source_view::SourceView;

impl Context<'_> {
    pub(in crate::gpu) fn composite_supported(
        &self,
        c: Composite,
        at: RecordLocation,
    ) -> Result<(), GpuError> {
        if c.blend != Composite::default().blend {
            Err(GpuError::Unsupported {
                at,
                record: "blend mode",
            })
        } else {
            Ok(())
        }
    }
    /// Copy an initialized parent grid into an untouched, fully covered target.
    pub(super) fn copy_backdrop(
        &mut self,
        source: &Target,
        destination: &Target,
        source_rect: Scissor,
        destination_rect: Scissor,
    ) -> bool {
        if source.texture == destination.texture
            || source.texture.format() != destination.texture.format()
            || source.multisample.is_some()
            || destination.multisample.is_some()
            || !source
                .texture
                .usage()
                .contains(wgpu::TextureUsages::COPY_SRC)
            || !destination
                .texture
                .usage()
                .contains(wgpu::TextureUsages::COPY_DST)
        {
            return false;
        }
        let destination_storage = destination.storage_size();
        let Some(region) = crate::common::backdrop_copy::Region::new(
            source.storage_size(),
            destination_storage,
            source_rect,
            destination_rect,
            self.quality.samples,
        ) else {
            return false;
        };
        // An untouched target can be replaced only when every physical pixel
        // is covered. Partial initialization keeps clear and draw in one pass;
        // an already-written destination may contribute to source-over blending.
        if !region.overwrites_destination(destination_storage)
            || !self.target_writes.pending(destination.slot)
        {
            return false;
        }
        self.ensure_sampled(&source.view);
        self.target_writes.take(destination.slot);
        let origin = |p: [u32; 2]| wgpu::Origin3d {
            x: p[0],
            y: p[1],
            z: 0,
        };
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::TextureCopy);
        self.encoder.copy_texture_to_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &source.texture,
                mip_level: 0,
                origin: origin(region.source_origin),
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyTextureInfo {
                texture: &destination.texture,
                mip_level: 0,
                origin: origin(region.destination_origin),
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::Extent3d {
                width: region.extent[0],
                height: region.extent[1],
                depth_or_array_layers: 1,
            },
        );
        true
    }
    pub(super) fn combine_cropped(
        &mut self,
        target: &Target,
        source: &Target,
        view: SourceView,
        composite: reel_ui::frame::GroupComposite,
        invert: f32,
    ) -> Result<(), GpuError> {
        self.flush_draws()?;
        if self.scissor.empty() {
            return Ok(());
        }
        // Allocation capacity follows the common plan; the copy keeps the source
        // grid, preserving parent texels and MSAA sample positions.
        let size = self.size;
        self.size = self.offscreen.backdrop_size(view.storage_size, size);
        let mut backdrop = self.target()?;
        backdrop.size = view.storage_size;
        self.size = size;
        self.transient(super::super::pipeline::COMPOSITE_BYTES)?;
        if !self.copy_backdrop(target, &backdrop, view.parent_rect, view.source_rect) {
            self.transient(super::super::pipeline::COMPOSITE_BYTES)?;
            self.ensure_sampled(&target.view);
            self.pipelines.composite(
                self.gpu,
                &mut self.encoder,
                &backdrop,
                super::super::pipeline::CompositeInputs {
                    source: &target.view,
                    mask: &target.view,
                    backdrop: &target.view,
                },
                super::super::pipeline::CompositeParams {
                    clear: self.target_writes.take(backdrop.slot),
                    scissor: view.source_rect,
                    opacity: 1.,
                    invert: 0.,
                    operation: CompositeOperation::SourceOver,
                    blend: 0,
                    source_origin: view.origin().map(|coordinate| -coordinate),
                    backdrop_origin: [0; 2],
                },
            );
        }
        self.ensure_sampled(&source.view);
        self.pipelines.composite(
            self.gpu,
            &mut self.encoder,
            target,
            super::super::pipeline::CompositeInputs {
                source: &source.view,
                mask: &source.view,
                backdrop: &backdrop.view,
            },
            super::super::pipeline::CompositeParams {
                clear: self.target_writes.take(target.slot),
                scissor: self.scissor,
                opacity: composite.alpha,
                invert,
                operation: CompositeOperation::SourceOver,
                blend: blend_code(composite.blend).expect("validated group blend"),
                source_origin: view.origin(),
                backdrop_origin: view.origin(),
            },
        );
        self.recycle_target(backdrop)
    }
}
