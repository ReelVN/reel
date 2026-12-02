//! Reuse a forwarded effect before its otherwise redundant source draw.
use super::*;
use crate::common::replay::effect_source;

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
        if !self.effect_admission.enabled()
            || self.capture
            || !current.drawing.transitions().is_empty()
            || !current.drawing.capture_exclusions().is_empty()
        {
            return Ok(lookup);
        }
        let quality = [0, 1];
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
        let unused = current
            .scopes
            .last_mut()
            .target
            .replace(hit)
            .expect("forwarded source target");
        // A deferred crop borrowed the ancestor's live target as a placeholder.
        // Only an actual ordinary source allocation can become frame-local idle.
        if crop.is_none() {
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
