//! Assemble a native replay and preserve its owners even if encoding fails.
use super::*;
use reel_core::budget::Domain;
#[expect(
    clippy::too_many_arguments,
    reason = "one immutable frame and its native preparation owners"
)]
pub(in crate::gxm) fn prepare(
    gpu: &super::super::ownership::Device,
    limits: crate::common::GpuLimits,
    programs: &programs::Programs,
    caches: Caches<'_>,
    images: HashMap<ResourceHandle, Rc<Image>>,
    frame: &RenderFrame,
    size: [u32; 2],
    capture: bool,
    selection: std::sync::Arc<crate::common::retained::Plan>,
    warm: Option<usize>,
) -> Result<Prepared, (GpuError, Work)> {
    let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::Replay);
    let Caches {
        images: image_cache,
        glyphs: glyph_cache,
        effects: effect_cache,
        feedback: feedback_cache,
        masks: mask_cache,
        targets: target_cache,
        geometry: geometry_cache,
        retained: retained_cache,
    } = caches;
    geometry_cache.begin_replay();
    let mut context = Context {
        capture,
        gpu,
        programs,
        limits,
        state: replay::State::new(size),
        images,
        image_cache,
        glyph_cache,
        glyphs: Vec::new(),
        glyph_uploads: Default::default(),
        glyph_plan: Default::default(),
        effect_cache,
        mask_cache,
        effects: Vec::new(),
        feedback_cache,
        surface: frame.surface_epoch(),
        feedback_pending: Vec::new(),
        feedback_inputs: Vec::new(),
        target_cache,
        retained_cache,
        selection: selection.clone(),
        retained_inputs: Vec::new(),
        warm,
        targets: Vec::new(),
        available_targets: Default::default(),
        target_writes: Default::default(),
        target_bytes: 0,
        geometry_cache,
        buffers: Vec::new(),
        paint_batch: None,
        instance_batch: None,
    };
    let transform = Affine::scale_non_uniform(
        f64::from(size[0]) / frame.info().logical_size[0],
        f64::from(size[1]) / frame.info().logical_size[1],
    );
    let mut stream_started = false;
    let output = crate::common::glyph_plan::Plan::collect(
        std::iter::once(frame),
        transform,
        gpu.capabilities().max_texture_size,
        capture,
        &selection,
        &mut context,
    )
    .and_then(|plan| {
        context.glyph_plan = plan;
        // Account for glyph and media residency before starting native draws.
        let memory = gpu.memory_state();
        let target_capacity = memory
            .cdram
            .available_bytes()
            .saturating_add(gpu.pool.used(Domain::Target))
            .min(limits.target_bytes);
        let history_bytes = feedback_cache
            .resident_bytes_unique(Target::allocation_identity, |target, _| {
                Ok(target.view.allocated_bytes() as u64)
            })?;
        context.limits.target_bytes = target_capacity;
        context.target_bytes = history_bytes
            .checked_add(selection.retained_bytes())
            .ok_or(GpuError::InvalidSize)?;
        stream_started = true;
        context.stream(frame.drawing(), transform)
    });
    // A failed preparation can leave unflushed atlas entries. Work still pins
    // their allocations through the outstanding uploads.
    if output.is_err() {
        context.glyph_cache.discard_unready();
    }
    context.glyphs.extend(context.glyph_cache.take_uploads());
    let work = Work {
        stream_started,
        _images: context.images,
        _glyphs: context.glyphs,
        _effects: context.effects,
        feedback_pending: std::cell::RefCell::new(context.feedback_pending),
        _feedback_inputs: context.feedback_inputs,
        _targets: context.targets,
        _retained_inputs: context.retained_inputs,
        buffers: std::cell::RefCell::new(context.buffers),
    };
    match output {
        Ok(output) => Ok(Prepared {
            output,
            retained: context.state.warmed.and(context.warm),
            retained_capture_excluded: context.state.warmed.unwrap_or(false),
            _work: work,
            readback: None,
        }),
        Err(error) => Err((error, work)),
    }
}
