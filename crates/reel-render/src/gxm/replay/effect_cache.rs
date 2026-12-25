//! Reuse a forwarded effect before its otherwise redundant source draw.
use super::*;
use crate::common::replay::effect_source;

impl Context<'_> {
    pub(in crate::gxm) fn cached_effect(
        &mut self,
        probe: &crate::common::effect_result::Probe<'_>,
    ) -> Result<Option<Target>, GpuError> {
        let Some((_, hit)) = self.effect_results.lookup(probe) else {
            return Ok(None);
        };
        if self.frame_effects.holds(|held| held.same_allocation(&hit)) {
            return Ok(Some(hit));
        }
        let bytes = hit.view.allocated_bytes() as u64;
        if !self.admit_effect_hit(bytes) {
            return Ok(None);
        }
        self.tickets.push(
            self.budget_scope
                .borrow_target(bytes, self.limits.target_bytes)?,
        );
        self.frame_effects.retain_hit(
            hit.clone(),
            bytes,
            self.budgets.transient_reservations(
                &self.budget_scope,
                self.limits.transient_bytes,
                &mut self.tickets,
            ),
        )?;
        Ok(Some(hit))
    }

    pub(super) fn cached_source<'a>(
        &mut self,
        current: &mut Stream<'a>,
        scope: &mut replay::Scope<'a, Target>,
        crop: Option<crate::common::source_crop::Crop>,
    ) -> Result<bool, GpuError> {
        let Some(quality) = self.effect_quality() else {
            return Ok(false);
        };
        if !current.cursor.drawing.transitions().is_empty()
            || !current.cursor.drawing.capture_exclusions().is_empty()
        {
            return Ok(false);
        }
        let Some(query) = effect_source::query(
            current,
            scope,
            crop,
            effect_source::CacheContext {
                cache: self.effect_results,
                offscreen: &self.offscreen,
                transient: &self.budgets.transient,
                quality,
            },
        )?
        else {
            return Ok(false);
        };
        let Some(hit) = self.cached_effect(&query.probe)? else {
            return Ok(false);
        };
        if let Some(unused) = query.install(
            current,
            scope,
            hit,
            &mut self.state.size,
            &mut self.state.scissor,
            &mut self.state.mesh_clip,
        ) {
            self.recycle_target(unused)?;
        }
        Ok(true)
    }
}
