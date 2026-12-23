//! Composite sampled groups and transition targets on WGPU.
use super::*;

impl ChildOutput for Context<'_> {
    fn transition_target<'a>(
        &mut self,
        source: replay::StreamSource<'a>,
        feedback_live: bool,
        base: &Target,
    ) -> Result<Stream<'a>, GpuError> {
        self.scissor = source.scissor;
        let child = self.start_stream(source, feedback_live)?;
        self.combine(
            child.scopes.last().target(),
            &base.view,
            &base.view,
            1.,
            0.,
            CompositeOperation::Transition(0.),
        )?;
        Ok(child)
    }

    fn combine_view(
        &mut self,
        target: &Target,
        source: &Target,
        view: crate::common::source_view::SourceView,
        composite: reel_ui::frame::GroupComposite,
        invert: f32,
    ) -> Result<(), GpuError> {
        if composite.blend != Default::default() {
            return self.combine_cropped(target, source, view, composite, invert);
        }
        self.flush_draws()?;
        if self.scissor.empty() {
            return Ok(());
        }
        self.transient(super::super::pipeline::COMPOSITE_BYTES)?;
        self.ensure_sampled(&source.view);
        self.pipelines.composite(
            self.gpu,
            &mut self.encoder,
            target,
            super::super::pipeline::CompositeInputs {
                source: &source.view,
                mask: &source.view,
                backdrop: &source.view,
            },
            super::super::pipeline::CompositeParams {
                clear: self.target_writes.take(target.slot),
                scissor: self.scissor,
                opacity: composite.alpha,
                invert,
                operation: CompositeOperation::SourceOver,
                blend: 0,
                source_origin: view.origin(),
                backdrop_origin: [0; 2],
            },
        );
        Ok(())
    }

    fn clip_source(&mut self, source: &Target, coverage: &Target) -> Result<Target, GpuError> {
        let clipped = self.target()?;
        self.combine(
            &clipped,
            &source.view,
            &coverage.view,
            1.,
            0.,
            CompositeOperation::AlphaMask,
        )?;
        Ok(clipped)
    }

    fn combine_group(
        &mut self,
        target: &Target,
        source: &Target,
        coverage: Option<(&Target, &MaskMode)>,
        paint: GroupPaint<'_>,
    ) -> Result<(), GpuError> {
        self.flush_draws()?;
        if self.scissor.empty() {
            return Ok(());
        }
        let GroupPaint {
            composite,
            invert,
            image_mask,
        } = paint;
        let (mask, operation) = match coverage {
            Some((mask, MaskMode::Alpha)) => (mask, CompositeOperation::AlphaMask),
            Some((mask, MaskMode::Luminance)) => (mask, CompositeOperation::LuminanceMask),
            None => (source, CompositeOperation::SourceOver),
        };
        let (source, mask) = (&source.view, &mask.view);
        let blend = blend_code(composite.blend).expect("validated group blend");
        if blend == 0 && image_mask.is_none() {
            return self.combine(target, source, mask, composite.alpha, invert, operation);
        }
        let image_mask = if let Some((definition, transform)) = image_mask {
            if definition.bounds.width() <= 0.
                || definition.bounds.height() <= 0.
                || transform.determinant() == 0.
            {
                return Ok(());
            }
            let uv = Affine::scale_non_uniform(
                1. / definition.bounds.width(),
                1. / definition.bounds.height(),
            ) * Affine::translate((-definition.bounds.x0, -definition.bounds.y0))
                * transform.inverse();
            Some((definition, uv))
        } else {
            None
        };
        // The attached backdrop is copied only for a blend which reads it.
        let backdrop = if blend != 0 {
            let backdrop = self.target()?;
            if !self.copy_backdrop(target, &backdrop, self.scissor, self.scissor) {
                self.combine(
                    &backdrop,
                    &target.view,
                    &target.view,
                    1.,
                    0.,
                    CompositeOperation::SourceOver,
                )?;
            }
            Some(backdrop)
        } else {
            None
        };
        self.ensure_sampled(source);
        self.ensure_sampled(mask);
        let params = super::super::pipeline::CompositeParams {
            clear: self.target_writes.take(target.slot),
            scissor: self.scissor,
            opacity: composite.alpha,
            invert,
            operation,
            blend,
            source_origin: [0; 2],
            backdrop_origin: [0; 2],
        };
        if let Some((definition, uv)) = image_mask {
            let pipeline = self.pipelines.masks.get(
                self.gpu,
                self.quality,
                &definition.program,
                definition.parameters,
                super::super::mask::Pass::group(blend),
                &self.budgets.resources,
            )?;
            self.transient(
                pipeline.parameter_cost(definition.images.len())
                    + ((8 + definition.images.len()) * size_of::<wgpu::BindGroupEntry>()
                        + definition.images.len() * size_of::<&wgpu::TextureView>())
                        as u64,
            )?;
            let images = definition
                .images
                .iter()
                .map(|handle| self.images[handle].as_ref())
                .collect();
            pipeline.draw(
                &self.gpu.device,
                &mut self.encoder,
                target,
                super::super::mask::Inputs {
                    source,
                    mask,
                    backdrop: backdrop.as_ref().map_or(source, |b| &b.view),
                    images,
                },
                params,
                definition,
                uv,
                &self.pipelines.samplers,
            );
        } else {
            self.transient(super::super::pipeline::COMPOSITE_BYTES)?;
            self.pipelines.composite(
                self.gpu,
                &mut self.encoder,
                target,
                super::super::pipeline::CompositeInputs {
                    source,
                    mask,
                    backdrop: backdrop.as_ref().map_or(source, |b| &b.view),
                },
                params,
            );
        }
        if let Some(backdrop) = backdrop {
            self.recycle_target(backdrop)?;
        }
        Ok(())
    }

    fn combine_transition(
        &mut self,
        target: &Target,
        old: &Target,
        new: &Target,
        transition: &SceneTransition,
        outer: Affine,
    ) -> Result<(), GpuError> {
        self.flush_draws()?;
        if self.scissor.empty() {
            return Ok(());
        }
        let (old, new) = (&old.view, &new.view);
        let Some(definition) = transition
            .mask
            .as_ref()
            .filter(|_| transition.progress > 0. && transition.progress < 1.)
        else {
            return self.combine(
                target,
                old,
                new,
                1.,
                0.,
                CompositeOperation::Transition(transition.progress),
            );
        };
        let transform = outer * transition.mask_to_window;
        if definition.bounds.width() <= 0.
            || definition.bounds.height() <= 0.
            || transform.determinant() == 0.
        {
            return self.combine(target, old, new, 1., 0., CompositeOperation::Transition(0.));
        }
        let uv = Affine::scale_non_uniform(
            1. / definition.bounds.width(),
            1. / definition.bounds.height(),
        ) * Affine::translate((-definition.bounds.x0, -definition.bounds.y0))
            * transform.inverse();
        let pipeline = self.pipelines.masks.get(
            self.gpu,
            self.quality,
            &definition.program,
            definition.parameters,
            super::super::mask::Pass::Transition,
            &self.budgets.resources,
        )?;
        self.transient(
            pipeline.parameter_cost(definition.images.len())
                + ((8 + definition.images.len()) * size_of::<wgpu::BindGroupEntry>()
                    + definition.images.len() * size_of::<&wgpu::TextureView>())
                    as u64,
        )?;
        self.ensure_sampled(old);
        self.ensure_sampled(new);
        let images = definition
            .images
            .iter()
            .map(|handle| self.images[handle].as_ref())
            .collect();
        pipeline.draw(
            &self.gpu.device,
            &mut self.encoder,
            target,
            super::super::mask::Inputs {
                source: old,
                mask: new,
                backdrop: old,
                images,
            },
            super::super::pipeline::CompositeParams {
                clear: self.target_writes.take(target.slot),
                scissor: self.scissor,
                opacity: 1.,
                invert: 0.,
                operation: CompositeOperation::MaskedTransition(transition.progress),
                blend: 0,
                source_origin: [0; 2],
                backdrop_origin: [0; 2],
            },
            definition,
            uv,
            &self.pipelines.samplers,
        );
        Ok(())
    }
}
