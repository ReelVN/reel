//! Build the same forwarded-effect cache key before either backend draws its source.
use super::Stream;
use crate::common::{
    GpuError, effect_plan,
    effect_result::{self, Cache, Grid, Probe, chain::Lookup},
    offscreen::Plan,
    scissor::Scissor,
    source_crop::Crop,
};
use reel_core::budget::BudgetPool;
use reel_ui::{frame::FrameGroup, kurbo::Affine, stage::effect::EffectType};

pub(crate) struct CacheContext<'a, C> {
    pub(crate) cache: &'a Cache<C>,
    pub(crate) offscreen: &'a Plan,
    pub(crate) transient: &'a BudgetPool,
    pub(crate) size: [u32; 2],
    pub(crate) quality: [u32; 2],
}

pub(crate) struct Query<'a> {
    pub(crate) probe: Probe<'a>,
    #[cfg(feature = "profiling")]
    effect: &'a reel_ui::frame::FrameEffect,
    end: usize,
    pub(crate) scissor: Scissor,
}

impl Query<'_> {
    pub(crate) fn advance<T, O, B>(
        &self,
        current: &mut Stream<'_, T, O, B>,
        transform: Affine,
        size: [u32; 2],
    ) {
        current.next = self.end;
        current.transform = transform;
        current.size = size;
        #[cfg(feature = "profiling")]
        crate::profiling::record_effect(crate::profiling::EffectSample {
            definition: self.effect.definition,
            variant: 3,
            hits: 1,
            early_hits: 1,
            ..Default::default()
        });
    }
}

pub(crate) fn query<'a, T, O, B, C: Clone>(
    current: &Stream<'a, T, O, B>,
    group: &'a FrameGroup,
    parent: (Affine, [u32; 2], Scissor),
    region: Scissor,
    crop: Option<Crop>,
    context: CacheContext<'_, C>,
    lookup: &mut Lookup,
) -> Result<Option<Query<'a>>, GpuError> {
    let Some(offset) = current.offset else {
        return Ok(None);
    };
    let push = current.next - 1;
    let Some(end) = effect_result::source_end(current.commands, push) else {
        return Ok(None);
    };
    let effect = group.effect.as_ref().expect("forwarded effect");
    let scope = current.scopes.last();
    let effect_transform = effect_plan::output_transform(
        group,
        scope.group.zip(scope.source_effect_transform),
        parent.0,
    );
    let scissor = scope.scissor.intersect(parent.2);
    if scissor.empty()
        || effect_plan::context(effect, effect_transform, parent.1, context.size).is_none()
    {
        return Ok(None);
    }

    let (source_transform, effect_transform) =
        Grid::transforms(current.transform, effect_transform);
    let storage_size = |size| context.offscreen.storage_size(size);
    let mut grid = Grid {
        source_transform,
        effect_transform,
        effect_context: None,
        source_size: context.size,
        source_storage: storage_size(context.size),
        source_scissor: [region.x, region.y, region.width, region.height],
        output_size: parent.1,
        output_storage: storage_size(parent.1),
        scissor: [scissor.x, scissor.y, scissor.width, scissor.height],
        quality: context.quality,
    };
    if let Some(crop) = crop {
        grid = crop.original_grid(grid);
    }
    let canonical_source = crop.is_none_or(|crop| crop.original_coordinates());
    if canonical_source
        && effect_plan::shader(current.drawing, effect, current.commands[push].origin.at)?
            .descriptor
            .output
            == EffectType::Vec4
    {
        grid = grid.color_context(effect);
    }

    // Neutral wrappers and their scissors are part of the exclusive source proof.
    let range = offset + push..offset + end;
    let probe = if canonical_source {
        let Some(source) = effect_result::chain::source(
            current.drawing,
            range,
            grid,
            &current.groups,
            &storage_size,
            context.transient,
        ) else {
            return Ok(None);
        };
        lookup.early_reusable = true;
        source.resolve(context.cache)
    } else {
        Probe::new(current.drawing, range, effect, grid, false)
    };
    Ok(probe.map(|probe| Query {
        probe,
        #[cfg(feature = "profiling")]
        effect,
        end,
        scissor,
    }))
}
