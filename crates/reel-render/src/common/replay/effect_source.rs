//! Prove the same effect identity during source selection and materialization.
use super::{FrameEffect, RecordLocation, RectClip, Scope, Stream};
use crate::common::{
    GpuError, effect_inputs, effect_plan,
    effect_result::{self, Cache, Grid, Probe, Raster, SourceCommands, Token},
    offscreen::Plan,
    scissor::Scissor,
    source_crop::Crop,
};
use reel_core::budget::BudgetPool;
use reel_ui::{frame::FrameDrawing, kurbo::Affine};

/// A shader call must name its actual source and destination rasters. Only
/// canonical sources admit the uploaded color context in place of the affine.
fn invocation(
    drawing: &FrameDrawing,
    effect: &FrameEffect,
    at: RecordLocation,
    grid: Grid,
    crop: Option<Crop>,
) -> Result<Option<Grid>, GpuError> {
    let mut grid = crop.map_or(grid, |crop| crop.original_grid(grid));
    if crop.is_none_or(|crop| crop.original_coordinates()) {
        grid = grid.shader_grid(drawing, effect, at)?.0;
    }
    // A stored color context already proves that all uploaded values are finite.
    // Scalar and reduced passes keep the affine and need the same validation.
    if grid.effect_context.is_none() {
        let transform = Affine::new(grid.effect_transform.map(f64::from_bits));
        if effect_plan::context(effect, transform, grid.output_size, grid.source_size).is_none() {
            return Ok(None);
        }
    }
    Ok(Some(grid))
}

/// An actual source after its draw. A token names a preceding effect's
/// pixels. Otherwise the immutable source commands must prove its identity.
pub(crate) struct Materialized<'a> {
    pub drawing: &'a FrameDrawing,
    pub effect: &'a FrameEffect,
    pub transform: Affine,
    pub at: RecordLocation,
    pub commands: Option<SourceCommands>,
    pub token: Option<Token>,
    pub crop: Option<Crop>,
}

impl<'a> Materialized<'a> {
    pub(crate) fn output_crop(&self, schedule: &Plan) -> Option<Crop> {
        schedule.output_crop(self.commands.as_ref()?.commands.start)
    }

    pub(crate) fn early_reusable(&self) -> bool {
        self.commands
            .as_ref()
            .is_some_and(|source| source.early_reusable)
            && self.crop.is_none_or(|crop| crop.original_coordinates())
    }

    pub(crate) fn probe<T>(
        &self,
        source: &effect_plan::Source<'_, T>,
        size: [u32; 2],
        scissor: Scissor,
        schedule: &Plan,
        quality: Option<[u32; 2]>,
    ) -> Result<Option<Probe<'a>>, GpuError> {
        let Some(quality) = quality.filter(|_| !scissor.empty()) else {
            return Ok(None);
        };
        let (transform, region) = self
            .commands
            .as_ref()
            .map_or((Affine::IDENTITY, Scissor::full(source.size)), |source| {
                (source.transform, source.region)
            });
        let grid = Grid::new(
            Raster::new(transform, source.size, source.storage_size, region),
            Raster::new(self.transform, size, schedule.storage_size(size), scissor),
            quality,
        );
        let Some(grid) = invocation(self.drawing, self.effect, self.at, grid, self.crop)? else {
            return Ok(None);
        };
        Ok(if let Some(token) = self.token {
            Some(Probe::from_output(token, self.effect, grid))
        } else {
            self.commands.as_ref().and_then(|source| {
                Probe::new(
                    self.drawing,
                    source.commands.clone(),
                    self.effect,
                    grid,
                    self.crop.is_none_or(|crop| crop.original_coordinates()),
                )
            })
        })
    }
}

impl<T> Stream<'_, T> {
    /// Only a frozen source root and its forwarding descendants can defer a
    /// target. Its consumer installs the selected input and keeps its Pop.
    pub(crate) fn select_effect_input<'b>(
        &mut self,
        scope: &mut Scope<'_, T>,
        schedule: &'b Plan,
    ) -> Option<&'b effect_inputs::Entry> {
        let plan = schedule.effect_inputs();
        if plan.is_empty() {
            return None;
        }
        let offset = self.cursor.offset()?;
        let key = effect_inputs::Key::new(
            self.cursor.drawing,
            offset + self.cursor.next - 1,
            Raster::new(
                self.transform,
                self.size,
                schedule.storage_size(self.size),
                scope.scissor,
            ),
        );
        let index = self
            .scopes
            .last()
            .effect_input
            .filter(|_| scope.forward_source)
            .or_else(|| plan.root(&key))?;
        scope.effect_input = Some(index);
        // The chosen content also replaces any deferred physical crop leaf.
        self.source_crop = None;
        let entry = plan.entry(index);
        if entry.input != key {
            return None;
        }
        self.cursor.next = entry.resume - offset;
        #[cfg(feature = "profiling")]
        if let reel_ui::frame::FrameOp::PushGroup(producer) =
            self.cursor.drawing.commands().at(entry.commands.start).op
            && let Some(effect) = &producer.effect
        {
            record_hit(effect, true);
        }
        Some(entry)
    }
}

#[cfg(feature = "profiling")]
pub(crate) fn record_hit(effect: &FrameEffect, early: bool) {
    crate::profiling::record_effect(crate::profiling::EffectSample {
        definition: effect.definition,
        variant: 3,
        hits: 1,
        early_hits: u64::from(early),
        ..Default::default()
    });
}

pub(crate) struct CacheContext<'a, C> {
    pub(crate) cache: &'a Cache<C>,
    pub(crate) offscreen: &'a Plan,
    pub(crate) transient: &'a BudgetPool,
    pub(crate) quality: [u32; 2],
}

pub(crate) struct Query<'a> {
    pub(crate) probe: Probe<'a>,
    #[cfg(feature = "profiling")]
    effect: &'a FrameEffect,
    end: usize,
    cropped: bool,
}

impl Query<'_> {
    /// A hit has exactly the same parent and clip as a completed group.
    /// A deferred crop borrowed its ancestor's target as a placeholder.
    pub(crate) fn install<T>(
        self,
        current: &mut Stream<'_, T>,
        scope: &Scope<'_, T>,
        hit: T,
        size: &mut [u32; 2],
        scissor: &mut Scissor,
        mesh_clip: &mut Option<RectClip>,
    ) -> Option<T> {
        let unused = current.scopes.last_mut().target.replace(hit);
        current.cursor.next = self.end;
        current.restore_parent(scope, size, scissor, mesh_clip);
        #[cfg(feature = "profiling")]
        record_hit(self.effect, true);
        unused.filter(|_| !self.cropped)
    }
}

pub(crate) fn query<'a, T, C: Clone>(
    current: &Stream<'a, T>,
    scope: &mut Scope<'a, T>,
    crop: Option<Crop>,
    context: CacheContext<'_, C>,
) -> Result<Option<Query<'a>>, GpuError> {
    if scope.effect_input.is_some() || !scope.forward_source || current.source_crop.is_some() {
        return Ok(None);
    }
    let Some(offset) = current.cursor.offset() else {
        return Ok(None);
    };
    let push = current.cursor.next - 1;
    let Some(end) = effect_result::source_end(current.cursor.commands, push) else {
        return Ok(None);
    };
    let (effect, transform) = scope.effect.expect("forwarded effect");
    let (_, size, bounds) = scope.source_parent.expect("forwarded source raster");
    let scissor = current.scopes.last().scissor.intersect(bounds);
    if scissor.empty() {
        return Ok(None);
    }
    let storage_size = |size| context.offscreen.storage_size(size);
    let grid = Grid::new(
        Raster::new(
            current.transform,
            current.size,
            storage_size(current.size),
            scope.scissor,
        ),
        Raster::new(transform, size, storage_size(size), scissor),
        context.quality,
    );
    let Some(grid) = invocation(
        current.cursor.drawing,
        effect,
        current.cursor.commands.at(push).origin.at,
        grid,
        crop,
    )?
    else {
        return Ok(None);
    };
    // Neutral wrappers and their scissors are part of the exclusive source proof.
    let range = offset + push..offset + end;
    let probe = if crop.is_none_or(|crop| crop.original_coordinates()) {
        let Some(source) = effect_result::chain::source(
            current.cursor.drawing,
            range,
            grid,
            &current.groups,
            &storage_size,
            context.transient,
        ) else {
            return Ok(None);
        };
        // A proved source may miss the cache and publish a replacement later.
        scope.early_reusable = true;
        source.resolve(context.cache)
    } else {
        Probe::new(current.cursor.drawing, range, effect, grid, false)
    };
    Ok(probe.map(|probe| Query {
        probe,
        #[cfg(feature = "profiling")]
        effect,
        end,
        cropped: crop.is_some(),
    }))
}
