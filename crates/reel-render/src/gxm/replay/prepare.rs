//! Plan physical storage and assemble one native replay work owner.
use super::*;
use reel_core::budget::BudgetCategory;
#[expect(
    clippy::too_many_arguments,
    reason = "one immutable frame and its native preparation owners"
)]
pub(in crate::gxm) fn prepare(
    device: DeviceResources<'_>,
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
    let DeviceResources {
        gpu,
        budgets,
        limits,
    } = device;
    let Caches {
        images: image_cache,
        glyphs: glyph_cache,
        effects: effect_cache,
        effect_results,
        effect_results_enabled,
        feedback: feedback_cache,
        masks: mask_cache,
        targets: target_cache,
        coverage_targets: coverage_target_cache,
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
        budgets,
        budget_scope: Budgets::new(limits),
        tickets: Vec::new(),
        failed_native: Vec::new(),
        images,
        image_cache,
        glyph_cache,
        glyphs: Vec::new(),
        glyph_uploads: Default::default(),
        glyph_plan: Default::default(),
        offscreen: Default::default(),
        effect_cache,
        mask_cache,
        effects: Vec::new(),
        effect_results,
        frame_effects: crate::common::effect_result::FrameEffects::new(
            effect_results_enabled && !capture,
        ),
        feedback_cache,
        surface: frame.surface_epoch(),
        feedback_pending: Vec::new(),
        feedback_inputs: Vec::new(),
        effect_inputs: Vec::new(),
        effect_replacements: Default::default(),
        macrotile_outputs: Vec::new(),
        macrotile_sources: Vec::new(),
        planned_targets: None,
        preparing_targets: false,
        staged_targets: Vec::new(),
        target_cache,
        coverage_target_cache,
        retained_cache,
        selection: selection.clone(),
        retained_inputs: Vec::new(),
        warm,
        targets: Vec::new(),
        available_targets: Vec::new(),
        target_writes: Default::default(),
        target_storage: crate::gxm::target_storage(),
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
        // Glyph preparation has established this frame's non-target CDRAM
        // owners. Existing target payload can be reused; other committed pages
        // remain occupied while choosing the scratch schedule and cache lifetime.
        let memory = gpu.memory_state();
        let target_capacity = memory
            .cdram
            .available_bytes()
            .saturating_add(budgets.targets.usage().bytes)
            .min(limits.target_bytes);
        let history_bytes = feedback_cache
            .resident_bytes_unique(Target::allocation_identity, |target, _| {
                Ok(target.view.allocated_bytes() as u64)
            })?;
        // Histories are mandatory resident pixels, not reusable scratch. They
        // reduce admission without adding phantom targets to preallocation.
        let scratch_capacity = target_capacity.saturating_sub(history_bytes);
        context.limits.target_bytes = scratch_capacity;
        let groups = context
            .target_cache
            .groups
            .get(frame.drawing(), capture, &budgets.transient);
        let color_cost = |size| super::targets::cost(gpu, size, false);
        let coverage_cost = |size| super::targets::cost(gpu, size, true);
        let mut resident_tickets = Vec::new();
        let mut resident_reserve = |bytes| {
            resident_tickets.push(reserve(
                &budgets.transient,
                &context.budget_scope.transient,
                bytes,
                limits.transient_bytes,
                "target capacities",
            )?);
            Ok(())
        };
        let direct = context.target_cache.capacities(
            context.target_storage,
            &context.targets,
            &mut resident_reserve,
        )?;
        let sampled = (context.target_storage != native::TargetStorage::Linear)
            .then(|| {
                context.target_cache.capacities(
                    native::TargetStorage::Linear,
                    &context.targets,
                    &mut resident_reserve,
                )
            })
            .transpose()?;
        let (schedule, bytes, retained, inputs) =
            crate::common::offscreen::Plan::choose_with_groups(
                frame,
                None,
                size,
                capture,
                1,
                gpu.capabilities().max_texture_size,
                &context.glyph_plan,
                scratch_capacity,
                &color_cost,
                Some(&coverage_cost),
                crate::common::target_plan::MaskExecution::Sampled,
                &selection,
                groups,
                Some(crate::common::offscreen::ResidentTargets {
                    direct: &direct,
                    sampled: sampled.as_ref().unwrap_or(&direct),
                    borrow_viewport: false,
                }),
                |input, bytes, limit| {
                    crate::common::effect_inputs::Resolved::collect(
                        input,
                        bytes,
                        limit,
                        context
                            .frame_effects
                            .enabled()
                            .then_some((context.effect_results, EFFECT_QUALITY)),
                        (budgets, &context.budget_scope, limits.transient_bytes),
                        Target::same_allocation,
                        |target| Some(target.view.allocated_bytes() as u64),
                    )
                },
                |bytes| {
                    reserve(
                        &budgets.transient,
                        &context.budget_scope.transient,
                        bytes,
                        limits.transient_bytes,
                        "transient",
                    )
                },
            )?;
        if bytes > scratch_capacity {
            return Err(GpuError::Budget {
                domain: "offscreen targets",
                category: Some(BudgetCategory::Offscreen),
                requested: bytes
                    .checked_add(history_bytes)
                    .ok_or(GpuError::InvalidSize)?,
                available: target_capacity,
            });
        }
        context.offscreen = schedule;
        if context.offscreen.sampled_backdrop() {
            context.target_storage = native::TargetStorage::Linear;
        }
        context.effect_inputs = inputs.adopt(
            context.effect_results,
            &mut context.frame_effects,
            &mut context.offscreen,
            &context.budget_scope,
            context.limits.target_bytes,
            &mut context.tickets,
        )?;
        let bytes = context.prepare_target_plan(frame, bytes)?;
        context.frame_effects.plan(bytes, scratch_capacity);
        context.prepare_effect_replacements()?;
        stream_started = true;
        let result = context.stream(frame.drawing(), transform);
        if result.is_ok() {
            context.frame_effects.seal(
                &context.target_writes,
                |target, token| target.pin_effect(token, &budgets.transient),
                budgets.transient_reservations(
                    &context.budget_scope,
                    limits.transient_bytes,
                    &mut context.tickets,
                ),
            );
        }
        drop(std::mem::take(&mut context.offscreen));
        drop(retained);
        result
    });
    drop(std::mem::take(&mut context.effect_replacements));
    // Keep the compatible high-water pool across effect endpoints. Residency
    // pressure and output-size changes retire it at the admission boundary.
    // A failed preparation can leave unflushed atlas entries. Work still pins
    // their allocations through the outstanding uploads.
    if output.is_err() {
        context.glyph_cache.discard_unready();
    }
    context.glyphs.extend(context.glyph_cache.take_uploads());
    let (effect_pending, effect_pins) = context.frame_effects.into_work();
    let work = Work {
        stream_started,
        _tickets: context.tickets,
        _failed_native: context.failed_native,
        _images: context.images,
        _glyphs: context.glyphs,
        _effects: context.effects,
        effect_pending: std::cell::RefCell::new(effect_pending),
        feedback_pending: std::cell::RefCell::new(context.feedback_pending),
        _feedback_inputs: context.feedback_inputs,
        _effect_pins: effect_pins,
        _effect_inputs: context.effect_inputs,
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
