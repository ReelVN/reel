//! Reuse complete effect content before encoding its source passes.
use super::*;
use crate::common::{effect_result::Probe, replay::effect_source};
use reel_core::budget::BudgetCategory;

impl Context<'_> {
    pub(in crate::gpu) fn cached_effect(
        &mut self,
        probe: &Probe<'_>,
    ) -> Result<Option<Target>, GpuError> {
        let Some((_, hit)) = self.effect_results.lookup(probe) else {
            return Ok(None);
        };

        if self
            .effect_pins
            .iter()
            .any(|held| held.same_allocation(&hit.target))
        {
            return Ok(Some(hit.target));
        }
        let bytes = crate::gpu::targets::target_bytes(hit.target.storage_size(), self.quality)?;
        if self.effect_admission.can_retain(bytes) {
            let local = self
                .budget_scope
                .targets
                .reserve(bytes)
                .map_err(|_| GpuError::Budget {
                    domain: "offscreen targets",
                    category: Some(BudgetCategory::Offscreen),
                    requested: bytes,
                    available: self
                        .gpu
                        .limits
                        .target_bytes
                        .saturating_sub(self.budget_scope.targets.usage().bytes),
                })?;
            self.tickets.push(crate::common::renderer::Reservation {
                _shared: None,
                _local: local,
            });
            let mut owners = std::mem::take(&mut self.retained_inputs);
            let held =
                crate::common::scopes::push_stack(&mut owners, hit.allocation.clone(), |bytes| {
                    self.transient(bytes)
                });
            self.retained_inputs = owners;
            held?;
            let mut pins = std::mem::take(&mut self.effect_pins);
            let held = crate::common::scopes::push_stack(&mut pins, hit.target.clone(), |bytes| {
                self.transient(bytes)
            });
            self.effect_pins = pins;
            held?;
            self.effect_admission.retain(bytes);
            return Ok(Some(hit.target));
        }
        Ok(None)
    }
}

impl Context<'_> {
    /// The common group proof established that this effect is its isolated
    /// parent's sole source, with identical source grids and ordinary blending.
    pub(super) fn cached_source(
        &mut self,
        current: &mut Stream<'_>,
        group: &reel_ui::frame::FrameGroup,
        parent: (Affine, [u32; 2], Scissor),
        region: Scissor,
        crop: Option<crate::common::source_crop::Crop>,
    ) -> Result<crate::common::effect_result::chain::Lookup, GpuError> {
        let mut lookup = crate::common::effect_result::chain::Lookup::default();
        if !self.effect_admission.enabled() || self.capture {
            return Ok(lookup);
        }
        let quality = [
            match self.quality.format {
                wgpu::TextureFormat::Rgba8Unorm => 0,
                wgpu::TextureFormat::Rgba16Float => 1,
                _ => return Ok(lookup),
            },
            self.quality.samples,
        ];
        let Some(query) = effect_source::query(
            current,
            group,
            parent,
            region,
            crop,
            effect_source::CacheContext {
                cache: self.effect_results,
                offscreen: &self.offscreen,
                transient: &self.budgets.transient,
                size: self.size,
                quality,
            },
            &mut lookup,
        )?
        else {
            return Ok(lookup);
        };
        let Some(hit) = self.cached_effect(&query.probe)? else {
            return Ok(lookup);
        };
        let unused = current.scopes.last_mut().target.replace(hit);
        // A deferred crop borrowed the ancestor's live target as a placeholder.
        // Only an actual ordinary source allocation can become frame-local idle.
        if crop.is_none()
            && let Some(unused) = unused
        {
            self.recycle_target(unused)?;
        }
        query.advance(current, parent.0, parent.1);
        self.size = parent.1;
        self.scissor = query.scissor;
        self.mesh_clip = current.scopes.last().mesh_clip;
        lookup.hit = true;
        Ok(lookup)
    }
}
