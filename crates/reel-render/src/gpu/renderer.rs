use super::{
    Gpu, GpuError, Quality,
    pipeline::{CompositeOperation, PipelineSlots},
    replay::Context,
};
use crate::Usage;
use reel_core::budget::{BudgetCategory, BudgetPool, BudgetTicket, QueueLimits};
use reel_ui::frame::RenderFrame;
use reel_ui::kurbo::Affine;
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

pub struct Prepared {
    pub(super) capture: Option<Arc<super::capture::ReadbackStorage>>,
    pub(super) encoder: wgpu::CommandEncoder,
    pub(super) output: wgpu::TextureView,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) texture: wgpu::Texture,
    pub(super) quality: Quality,
    pub(super) size: [u32; 2],
    cache_targets: bool,
    frames: Vec<RenderFrame>,
    tickets: Vec<Reservation>,
    images: HashMap<reel_ui::resources::ResourceHandle, Arc<super::resources::Image>>,
    white: Option<Arc<super::resources::WhiteTexture>>,
    glyphs: super::glyph_cache::FrameGlyphs,
    effects: Vec<Arc<super::effect::Compiled>>,
    targets: Vec<Arc<super::target_cache::Allocation>>,
    transition_reads: Vec<super::retained::TransitionRead>,
    effect_pending: Vec<crate::common::effect_result::Pending<super::targets::Target>>,
    feedback_pending: Vec<crate::common::feedback::Pending<super::targets::Target>>,
    effect_pins: Vec<super::targets::Target>,
    effect_uniform_slots: Vec<super::effect_uniform::Storage>,
    geometry: Vec<super::geometry::Storage>,
    budget_scope: Budgets,
    admission: BudgetTicket,
    generation: super::DeviceGeneration,
    owner: Arc<()>,
}
impl Prepared {
    pub(super) fn retain_capture_target(&mut self, reservation: Reservation) {
        self.tickets.push(reservation);
    }
    pub fn quality(&self) -> Quality {
        self.quality
    }
    pub fn size(&self) -> [u32; 2] {
        self.size
    }
}
pub(super) struct Inflight {
    _capture: Option<Arc<super::capture::ReadbackStorage>>,
    present_id: Option<u64>,
    pending_fence: Option<Arc<AtomicBool>>,
    frames: Vec<RenderFrame>,
    _tickets: Vec<Reservation>,
    images: HashMap<reel_ui::resources::ResourceHandle, Arc<super::resources::Image>>,
    _white: Option<Arc<super::resources::WhiteTexture>>,
    _glyphs: super::glyph_cache::FrameGlyphs,
    _effects: Vec<Arc<super::effect::Compiled>>,
    targets: Vec<Arc<super::target_cache::Allocation>>,
    _transition_reads: Vec<super::retained::TransitionRead>,
    _effect_pins: Vec<super::targets::Target>,
    effect_uniform_slots: Vec<super::effect_uniform::Storage>,
    _admission: BudgetTicket,
    geometry: Vec<super::geometry::Storage>,
}
impl Inflight {
    // Check all remaps before publishing any completions. A finished flight may
    // still be waiting for room in the caller's event queue.
    fn poll_completion(&mut self) -> Result<(), GpuError> {
        if self
            .pending_fence
            .as_ref()
            .is_some_and(|done| done.load(Ordering::Acquire))
        {
            let mut mapped = true;
            for slot in &self.geometry {
                mapped &= slot.storage.ready()?;
            }
            if mapped {
                self.pending_fence = None;
            }
        }
        Ok(())
    }
}

struct CacheRetry {
    cause: GpuError,
    released: bool,
}
fn pressured_usage(cause: &GpuError, usage: Usage) -> Option<u64> {
    match pressure_pool(cause)? {
        BudgetCategory::Offscreen => Some(usage.targets),
        BudgetCategory::GpuResource => Some(usage.resources),
        BudgetCategory::Temporary => Some(usage.transient),
        _ => None,
    }
}
fn pressure_pool(cause: &GpuError) -> Option<BudgetCategory> {
    match cause {
        GpuError::Pressure { category, .. } => *category,
        _ => None,
    }
}
pub struct Renderer {
    pub(super) gpu: Gpu,
    pub(super) capture_output: Option<super::SurfacePass>,
    pub(super) readbacks: crate::common::resources::Readbacks,
    inflight: Vec<Inflight>,
    next: u64,
    budgets: Budgets,
    admission: BudgetPool,
    owner: Arc<()>,
    pipelines: PipelineSlots,
    images: super::image_cache::ImageCache,
    white: Mutex<Option<Arc<super::resources::WhiteTexture>>>,
    glyphs: super::glyph_cache::GlyphCache,
    targets: super::target_cache::TargetCache,
    coverage_targets: super::target_cache::TargetCache,
    geometry: super::geometry::Cache,
    #[cfg(test)]
    sprite_instances_enabled: bool,
    retained: super::retained::Cache,
    pub(super) effect_results: crate::common::effect_result::Cache<super::targets::Target>,
    pub(super) effect_uniforms: super::effect_uniform::Cache,
    pub(super) feedback: crate::common::feedback::Cache<super::targets::Target>,
}
pub(super) use crate::common::renderer::{Budgets, Reservation, reserve};

impl Renderer {
    pub fn gpu(&self) -> &Gpu {
        &self.gpu
    }
    pub fn new(gpu: Gpu) -> Self {
        let budgets = Budgets::new(gpu.limits);
        let admission = BudgetPool::new(
            BudgetCategory::Temporary,
            QueueLimits {
                max_requests: gpu.limits.max_inflight.min(u32::MAX as usize) as u32,
                max_bytes: 0,
            },
        );
        Self {
            gpu,
            capture_output: None,
            readbacks: Default::default(),
            inflight: Vec::new(),
            next: 1,
            budgets,
            admission,
            owner: Arc::new(()),
            pipelines: PipelineSlots::default(),
            images: Default::default(),
            white: Default::default(),
            glyphs: Default::default(),
            targets: Default::default(),
            coverage_targets: Default::default(),
            geometry: Default::default(),
            #[cfg(test)]
            sprite_instances_enabled: true,
            retained: Default::default(),
            effect_results: Default::default(),
            effect_uniforms: Default::default(),
            feedback: Default::default(),
        }
    }
    /// Warm the preferred surface quality before showing its first frame.
    pub(super) fn prepare_quality(&self, quality: Quality) -> Result<(), GpuError> {
        // Start desktop upload workers before the first interactive frame.
        #[cfg(not(target_arch = "wasm32"))]
        rayon::current_num_threads();
        let pipelines = self.pipelines.get(&self.gpu, quality)?;
        if self.gpu.coverage_quality(quality).is_some() {
            self.pipelines
                .get_coverage(&self.gpu, quality, &pipelines)?;
        }
        pipelines
            .masks
            .prepare_builtin(&self.gpu, quality, &self.budgets.resources)
    }
    #[cfg(all(test, feature = "gpu-tests"))]
    pub(crate) fn prepare_pipelines(&self) -> Result<(), GpuError> {
        for quality in self.gpu.supported_qualities() {
            self.prepare_quality(quality)?;
        }
        Ok(())
    }
    /// Prepare viewport-sized transition scratch at the highest supported tier
    /// and one allocation at lower tiers, within target and metadata quotas.
    pub(super) fn prepare_viewport(&self, size: [u32; 2]) -> Result<(), GpuError> {
        if size.contains(&0) {
            return Ok(());
        }
        for (index, quality) in self.gpu.supported_qualities().enumerate() {
            let cost = super::targets::target_bytes(size, quality)?;
            let count = if index == 0 && cost <= self.gpu.limits.target_bytes / 3 {
                3
            } else {
                1
            };
            self.targets.warm(
                &self.gpu,
                size,
                quality,
                count,
                &self.budgets.targets,
                &self.budgets.transient,
            )?;
        }
        let viewport_upload =
            super::resources::row_bytes(size[0]).saturating_mul(u64::from(size[1]));
        self.images
            .prepare_staging(&self.gpu, &self.budgets, viewport_upload)?;
        self.gpu.check()
    }
    pub(super) fn reserve_readback(
        &self,
        prepared: &Prepared,
        bytes: u64,
    ) -> Result<Reservation, GpuError> {
        let result = reserve(
            &self.budgets.transient,
            &prepared.budget_scope.transient,
            bytes,
            self.gpu.limits.transient_bytes,
            "readback",
        );
        if matches!(result, Err(GpuError::Pressure { .. })) {
            self.geometry.clear();
            self.effect_uniforms.clear();
            self.effect_results.clear();
            self.images.clear_staging_and_retired();
            return reserve(
                &self.budgets.transient,
                &prepared.budget_scope.transient,
                bytes,
                self.gpu.limits.transient_bytes,
                "readback",
            );
        }
        result
    }
    /// Set the CPU time target for image and texture conversion. Native hosts
    /// can set this before viewport warmup and update it when the display
    /// changes. Batches respect the device's byte limit, except for one full
    /// row. Passing `None` or zero restores the fixed byte limit.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_image_upload_target(&mut self, target: Option<std::time::Duration>) {
        self.images
            .set_upload_target(target, self.gpu.limits.image_upload_bytes_per_prepare);
    }

    /// Respond to a host memory warning without waiting for the device.
    /// Keep live feedback, transition inputs and in-progress preparations.
    pub fn release_idle(&mut self) {
        self.feedback.prune();
        self.geometry.clear();
        self.effect_uniforms.clear();
        self.effect_results.clear();
        self.glyphs.prune_idle();
        self.images.release_idle();
        self.pipelines.prune_masks();
        for targets in [&self.targets, &self.coverage_targets] {
            targets.release_idle();
            targets.groups.lock().unwrap().clear();
        }
    }

    /// Current renderer-owned residency across the shared accounting domains.
    pub fn usage(&self) -> Usage {
        let [cached_images, retired_images, retired_image_readers] = self.images.usage();
        Usage {
            targets: self.budgets.targets.usage().bytes,
            resources: self.budgets.resources.usage().bytes,
            cached_images,
            retired_images,
            retired_image_readers,
            transient: self.budgets.transient.usage().bytes,
            cached_geometry: self.geometry.bytes(),
            shared: None,
        }
    }
    pub fn poll(&mut self) -> Result<Vec<u64>, GpuError> {
        let mut completed = Vec::new();
        self.poll_completed(usize::MAX, |id, _| completed.push(id))?;
        Ok(completed)
    }
    pub fn has_pending(&self) -> bool {
        !self.inflight.is_empty()
            || self.has_pending_image_uploads()
            || !self.retained.pending.lock().unwrap().entries.is_empty()
    }
    /// Submitted texture initialization may release staging or make a resource
    /// evictable. Hosts can poll these short-lived completions more frequently.
    pub fn has_pending_image_uploads(&self) -> bool {
        self.images.has_pending()
            || self
                .white
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|white| white.initialization_pending())
    }
    pub(super) fn poll_completed(
        &mut self,
        mut limit: usize,
        mut completed: impl FnMut(u64, &RenderFrame),
    ) -> Result<bool, GpuError> {
        self.gpu.check()?;
        self.feedback.prune();
        let result = self.gpu.device.poll(wgpu::PollType::Poll);
        self.gpu.check()?;
        result.map_err(|e| GpuError::Device(e.to_string()))?;
        let mut resources_available = limit != 0 && self.images.poll();
        if resources_available {
            limit -= 1;
        }
        if limit != 0
            && self
                .white
                .get_mut()
                .unwrap()
                .as_ref()
                .is_some_and(|white| white.poll_initialization())
        {
            resources_available = true;
            limit -= 1;
        }
        {
            let mut retained = self.retained.pending.lock().unwrap();
            for pending in &mut retained.entries {
                if limit != 0 && std::mem::take(&mut pending.notify_ready) {
                    resources_available = true;
                    limit -= 1;
                }
                pending.flight.poll_completion()?;
            }
            retained.entries.retain_mut(|pending| {
                if limit == 0 || pending.flight.pending_fence.is_some() {
                    return true;
                }
                self.geometry.recycle(&mut pending.flight.geometry);
                self.effect_uniforms.recycle(
                    &mut pending.flight.effect_uniform_slots,
                    &self.budgets.transient,
                );
                resources_available = true;
                limit -= 1;
                false
            });
        }
        for submission in &mut self.inflight {
            submission.poll_completion()?;
        }
        self.inflight.retain_mut(|submission| {
            if limit == 0 || submission.pending_fence.is_some() {
                return true;
            }
            if let Some(id) = submission.present_id {
                completed(
                    id,
                    submission
                        .frames
                        .last()
                        .expect("submission owns its output frame"),
                );
            } else {
                resources_available = true;
            }
            self.images.discard_uploaded_pixels(&submission.images);
            self.geometry.recycle(&mut submission.geometry);
            self.effect_uniforms.recycle(
                &mut submission.effect_uniform_slots,
                &self.budgets.transient,
            );
            limit -= 1;
            false
        });
        // Collect cache entries after the last upload and frame leases can drop.
        self.images.prune();
        self.glyphs.prune();
        self.pipelines.prune_masks();
        if limit != 0 || resources_available {
            resources_available |= self.readbacks.take_available();
        }
        Ok(resources_available)
    }
    /// Prepare an immutable candidate. `Preparing` means internal GPU dependencies
    /// were submitted; poll completions and retry this same candidate. Cancellation
    /// releases cache ownership while submitted owners remain until their fence.
    pub fn prepare(&self, frame: &RenderFrame) -> Result<Prepared, GpuError> {
        self.prepare_frames(frame, None, frame.info().physical_size, false)
    }
    /// Cancel exact-candidate continuation while submitted owners await their fence.
    pub fn cancel_preparation(&mut self, frame: &RenderFrame) {
        self.readbacks.cancel_window(Some(frame));
        self.images
            .cancel(crate::common::resources::FrameRequest::Window(frame));
        self.retained.inputs.cancel(&frame.key());
        let mut ceiling = self.retained.ceiling.lock().unwrap();
        if ceiling.as_ref().is_some_and(|(key, _)| *key == frame.key()) {
            *ceiling = None;
        }
    }
    /// Abandon unfinished screenshot uploads without affecting the window
    /// or any device work that has already been submitted.
    pub fn cancel_capture_preparation(&mut self, frame: &RenderFrame) {
        self.images
            .cancel(crate::common::resources::FrameRequest::Capture(frame));
    }

    pub(super) fn cancel_preparations(&mut self) {
        self.readbacks.cancel_window(None);
        self.images.clear_window();
        self.retained.inputs.clear();
        *self.retained.ceiling.lock().unwrap() = None;
    }
    pub(super) fn prepare_capture(
        &self,
        frame: &RenderFrame,
        size: [u32; 2],
    ) -> Result<Prepared, GpuError> {
        self.prepare_frames(frame, None, size, true)
    }
    /// Both immutable input frames stay leased through queue completion. No input acceptance.
    /// On `Preparing`, poll completions and continue with the same input frames.
    pub fn crossfade(
        &self,
        from: &RenderFrame,
        to: &RenderFrame,
        progress: f32,
    ) -> Result<Prepared, GpuError> {
        if !progress.is_finite()
            || !(0. ..=1.).contains(&progress)
            || from.info() != to.info()
            || from.surface_epoch() != to.surface_epoch()
        {
            return Err(GpuError::InvalidSize);
        }
        self.prepare_frames(from, Some((to, progress)), from.info().physical_size, false)
    }
    fn prepare_frames(
        &self,
        frame: &RenderFrame,
        second: Option<(&RenderFrame, f32)>,
        size: [u32; 2],
        capture: bool,
    ) -> Result<Prepared, GpuError> {
        let result = self.prepare_frames_inner(frame, second, size, capture);
        #[cfg(feature = "profiling")]
        {
            use crate::profiling::EffectInputEvent;
            let event = match &result {
                Err(GpuError::Busy) => Some(EffectInputEvent::BusyReturns),
                Err(GpuError::Preparing) => Some(EffectInputEvent::PreparingReturns),
                Err(GpuError::Pressure { .. }) => Some(EffectInputEvent::PressureReturns),
                _ => None,
            };
            if let Some(event) = event {
                crate::profiling::record_effect_input_event(event, 1);
            }
        }
        result
    }
    fn prepare_frames_inner(
        &self,
        frame: &RenderFrame,
        second: Option<(&RenderFrame, f32)>,
        size: [u32; 2],
        capture: bool,
    ) -> Result<Prepared, GpuError> {
        if !capture {
            self.feedback.prune();
        }
        let mut epoch = self.retained.epoch.lock().unwrap();
        if !capture && *epoch != Some(frame.surface_epoch()) {
            self.retained.inputs.clear();
            self.feedback.reset_live();
            self.effect_results.clear();
            self.effect_uniforms.clear();
            *self.retained.ceiling.lock().unwrap() = None;
            *epoch = Some(frame.surface_epoch());
        }
        drop(epoch);
        if !capture && self.retained.inputs.pending(&frame.key()) {
            return Err(GpuError::Preparing);
        }
        let policy = super::geometry::UploadPolicy::new(!capture);
        let result = self.prepare_cached(frame, second, size, capture, &policy, None);
        let fallback = policy.optional.get()
            && matches!(
                result,
                Err(GpuError::Budget {
                    domain: "transient" | "mesh scratch" | "geometry",
                    ..
                } | GpuError::Pressure {
                    domain: "transient" | "mesh scratch" | "geometry",
                    ..
                })
            );
        if fallback || matches!(result, Err(GpuError::Pressure { .. })) {
            let cause = result.err().unwrap();
            #[cfg(feature = "profiling")]
            {
                use crate::profiling::{EffectInputEvent, record_effect_input_event};
                record_effect_input_event(EffectInputEvent::PrepareRetries, 1);
                if pressure_pool(&cause) == Some(BudgetCategory::Offscreen) {
                    record_effect_input_event(EffectInputEvent::OffscreenRetries, 1);
                }
            }
            let resident = pressured_usage(&cause, self.usage());
            if pressure_pool(&cause) == Some(BudgetCategory::Offscreen) {
                self.effect_results.release_outputs();
            } else {
                self.effect_results.clear();
            }
            self.effect_uniforms.clear();
            let metadata_pressure =
                fallback || pressure_pool(&cause) == Some(BudgetCategory::Temporary);
            if metadata_pressure {
                self.targets.groups.lock().unwrap().disable();
                self.coverage_targets.groups.lock().unwrap().disable();
                self.geometry.clear();
                self.targets.release_idle();
                self.coverage_targets.release_idle();
            }
            match pressure_pool(&cause) {
                Some(BudgetCategory::Offscreen) => {
                    self.targets.release_idle();
                    self.coverage_targets.release_idle();
                }
                Some(BudgetCategory::GpuResource) => {
                    self.images.clear_staging_and_retired();
                    let mut white = self.white.lock().unwrap();
                    if white
                        .as_ref()
                        .is_some_and(|white| Arc::strong_count(white) == 1)
                    {
                        *white = None;
                    }
                }
                _ => {}
            }
            #[cfg(test)]
            self.gpu
                .upload_creations
                .geometry_retries
                .fetch_add(1, Ordering::Relaxed);
            // Rebuild demand before replaying. If optional cache reclamation
            // releases no capacity, preserve the original pressure result.
            let result = self.prepare_cached(
                frame,
                second,
                size,
                capture,
                &super::geometry::UploadPolicy::new(!capture && !fallback),
                Some(CacheRetry {
                    released: fallback
                        || resident.is_some_and(|before| {
                            pressured_usage(&cause, self.usage())
                                .is_some_and(|after| after < before)
                        }),
                    cause,
                }),
            );
            if metadata_pressure {
                self.targets.groups.lock().unwrap().clear();
                self.coverage_targets.groups.lock().unwrap().clear();
            }
            return result;
        }
        result
    }
    fn prepare_cached(
        &self,
        frame: &RenderFrame,
        second: Option<(&RenderFrame, f32)>,
        size: [u32; 2],
        capture: bool,
        geometry_policy: &super::geometry::UploadPolicy,
        mut retry: Option<CacheRetry>,
    ) -> Result<Prepared, GpuError> {
        // Capture owns a separate scratch namespace. A thumbnail must not
        // reconfigure the live viewport's target pool or publish its output there.
        let capture_targets = super::target_cache::TargetCache::default();
        let capture_coverage = super::target_cache::TargetCache::default();
        let capture_geometry = super::geometry::Cache::default();
        let target_cache = if capture {
            &capture_targets
        } else {
            &self.targets
        };
        let coverage_target_cache = if capture {
            &capture_coverage
        } else {
            &self.coverage_targets
        };
        let geometry_cache = if capture {
            &capture_geometry
        } else {
            &self.geometry
        };
        let effect_results_enabled = retry.is_none();
        loop {
            self.gpu.check()?;
            self.images.prune();
            self.glyphs.prune();
            let budget_scope = Budgets::new(self.gpu.limits);
            let mut tickets = Vec::new();
            let cached_quality = self.retained.inputs.quality();
            let selection = Arc::new(crate::common::retained::Plan::collect(
                std::iter::once(frame).chain(second.map(|(frame, _)| frame)),
                size,
                capture,
                &self.budgets,
                &budget_scope,
                self.gpu.limits.transient_bytes,
                |key| {
                    cached_quality
                        .and_then(|quality| self.retained.inputs.lookup(key, quality, &frame.key()))
                },
                |bytes| {
                    tickets.push(reserve(
                        &self.budgets.transient,
                        &budget_scope.transient,
                        bytes,
                        self.gpu.limits.transient_bytes,
                        "retained plan",
                    )?);
                    Ok(())
                },
            )?);
            self.retained.inputs.retain(&selection, capture);
            let preferred = cached_quality.filter(|_| selection.has_cached());
            let mut plan = super::image_plan::collect(
                std::iter::once(frame).chain(second.map(|(frame, _)| frame)),
                self.gpu.device.limits().max_texture_dimension_2d,
                capture,
                &selection,
                |bytes| {
                    tickets.push(reserve(
                        &self.budgets.transient,
                        &budget_scope.transient,
                        bytes,
                        self.gpu.limits.transient_bytes,
                        "image plan",
                    )?);
                    Ok(())
                },
            )?;
            if let Some(retry) = retry.take()
                && matches!(retry.cause, GpuError::Pressure { .. })
            {
                let resident = pressured_usage(&retry.cause, self.usage());
                if pressure_pool(&retry.cause) == Some(BudgetCategory::GpuResource) {
                    self.images.retain_demand(&plan.images);
                    self.geometry.glyphs.lock().unwrap().clear();
                    self.glyphs.prune_idle();
                }
                if !retry.released
                    && !resident.is_some_and(|before| {
                        pressured_usage(&retry.cause, self.usage())
                            .is_some_and(|after| after < before)
                    })
                {
                    return Err(retry.cause);
                }
            }
            for mask in &plan.masks {
                if mask.definition.program.sources().len() + 3
                    > self
                        .gpu
                        .device
                        .limits()
                        .max_sampled_textures_per_shader_stage as usize
                {
                    return Err(GpuError::Unsupported {
                        at: mask.at,
                        record: "mask exceeds device sampled texture capacity",
                    });
                }
            }
            // Cold image uploads may yield Busy. Complete that admission before
            // preparing glyphs so retries cannot discard and rerasterize their work.
            let mut images = self.images.prepare(
                &self.gpu,
                crate::common::resources::FrameRequest::new(frame, capture),
                &mut plan.images,
                &self.budgets,
                &budget_scope,
                &self.admission,
                &self.glyphs,
            )?;
            // Image uploads own a separate submission slot. Claim the frame's
            // slot after they submit, before building anything a busy retry drops.
            let admission = self.admission.reserve(0).map_err(|_| GpuError::Busy)?;
            if !plan.aliases.is_empty() {
                let bytes = (plan.aliases.len() * 128) as u64;
                tickets.push(reserve(
                    &self.budgets.transient,
                    &budget_scope.transient,
                    bytes,
                    self.gpu.limits.transient_bytes,
                    "image plan",
                )?);
                images.reserve(plan.aliases.len());
                for alias in &plan.aliases {
                    let backing = images
                        .get(&alias.backing.handle())
                        .ok_or(GpuError::InvalidSize)?
                        .clone();
                    let storage = reserve(
                        &self.budgets.transient,
                        &budget_scope.transient,
                        (size_of::<super::resources::Image>() + 2 * size_of::<usize>()) as u64,
                        self.gpu.limits.transient_bytes,
                        "image plan",
                    )?;
                    let image = super::resources::Image::atlas(backing, alias.source, storage)?;
                    images.insert(alias.source.handle(), Arc::new(image));
                }
            }
            let transform = Affine::scale_non_uniform(
                f64::from(size[0]) / frame.info().logical_size[0],
                f64::from(size[1]) / frame.info().logical_size[1],
            );
            let mut encoder = self.gpu.device.create_command_encoder(&Default::default());
            let mut glyphs = super::glyph_cache::FrameGlyphs::default();
            let glyph_plan = crate::common::glyph_plan::Plan::collect(
                std::iter::once(frame).chain(second.map(|(frame, _)| frame)),
                transform,
                self.gpu.device.limits().max_texture_dimension_2d,
                capture,
                &selection,
                &mut super::glyph_cache::Preparation {
                    uploads: Default::default(),
                    gpu: &self.gpu,
                    encoder: &mut encoder,
                    cache: &self.glyphs,
                    frame: &mut glyphs,
                    budgets: &self.budgets,
                    local: &budget_scope,
                    tickets: &mut tickets,
                    images: &self.images,
                },
            )?;
            let groups = target_cache.groups.lock().unwrap().get(
                frame.drawing(),
                capture,
                &self.budgets.transient,
            );
            let mut offscreen = crate::common::offscreen::Plan::default();
            let mut offscreen_tickets = Vec::new();
            let mut required_target_bytes = 0;
            let mut selected_effect_inputs = None;
            let feedback_bytes = self.feedback.resident_bytes_unique(
                &self.budgets.transient,
                |target| {
                    target
                        .allocation
                        .as_ref()
                        .expect("pinned feedback allocation")
                        .as_ptr() as usize
                },
                |target, grid| {
                    super::targets::target_bytes(
                        target.storage_size(),
                        Quality {
                            format: target.texture.format(),
                            samples: grid.quality[1],
                            degraded: false,
                        },
                    )
                },
            )?;
            // History pixels occupy the same capacity during both quality
            // selection and optional effect retention. They cannot be scratch.
            let scratch_capacity = self.gpu.limits.target_bytes.saturating_sub(feedback_bytes);
            let mut target_plan = |quality: Quality| {
                selected_effect_inputs = None;
                offscreen = Default::default();
                offscreen_tickets.clear();
                let coverage_quality = self.gpu.coverage_quality(quality);
                let coverage_cost = |extent| {
                    super::targets::target_bytes(extent, coverage_quality.expect("coverage format"))
                };
                let mut resident_tickets = Vec::new();
                let resident = target_cache.capacities(size, quality, |bytes| {
                    resident_tickets.push(reserve(
                        &self.budgets.transient,
                        &budget_scope.transient,
                        bytes,
                        self.gpu.limits.transient_bytes,
                        "target capacities",
                    )?);
                    Ok(())
                })?;
                let (schedule, targets, retained, inputs) =
                    crate::common::offscreen::Plan::choose_with_groups(
                        frame,
                        second.map(|(frame, _)| frame),
                        size,
                        capture,
                        quality.samples,
                        self.gpu.device.limits().max_texture_dimension_2d,
                        &glyph_plan,
                        scratch_capacity,
                        &|extent| super::targets::target_bytes(extent, quality),
                        coverage_quality
                            .map(|_| &coverage_cost as &dyn Fn([u32; 2]) -> Result<u64, GpuError>),
                        crate::common::target_plan::MaskExecution::Inline,
                        &selection,
                        groups.clone(),
                        Some(crate::common::offscreen::ResidentTargets {
                            direct: &resident,
                            sampled: &resident,
                            borrow_viewport: true,
                        }),
                        |input, bytes, limit| {
                            Context::collect_effect_inputs(
                                input,
                                bytes,
                                limit,
                                effect_results_enabled.then_some(&self.effect_results),
                                quality,
                                &self.budgets,
                                &budget_scope,
                                self.gpu.limits.transient_bytes,
                            )
                        },
                        |bytes| {
                            reserve(
                                &self.budgets.transient,
                                &budget_scope.transient,
                                bytes,
                                self.gpu.limits.transient_bytes,
                                "transient",
                            )
                        },
                    )?;
                offscreen = schedule;
                required_target_bytes = targets;
                offscreen_tickets = retained;
                selected_effect_inputs = Some(inputs);
                targets
                    .checked_add(feedback_bytes)
                    .ok_or(GpuError::InvalidSize)
            };
            let quality = if let Some(quality) = preferred {
                let bytes = target_plan(quality)?;
                if bytes > self.gpu.limits.target_bytes {
                    let mut qualities = self
                        .gpu
                        .supported_qualities()
                        .skip_while(|candidate| *candidate != quality);
                    qualities.next();
                    if let Some(lower) = qualities.next() {
                        self.retained.inputs.clear();
                        *self.retained.ceiling.lock().unwrap() = Some((frame.key(), lower));
                        continue;
                    }
                    return Err(GpuError::Budget {
                        domain: "targets",
                        category: Some(BudgetCategory::Offscreen),
                        requested: bytes,
                        available: self.gpu.limits.target_bytes,
                    });
                }
                quality
            } else {
                let ceiling = self
                    .retained
                    .ceiling
                    .lock()
                    .unwrap()
                    .as_ref()
                    .filter(|(key, _)| *key == frame.key())
                    .map(|(_, quality)| *quality);
                let mut allowed = ceiling.is_none();
                self.gpu
                    .quality_for_targets(size, |quality| {
                        allowed |= Some(quality) == ceiling;
                        if !allowed {
                            return Ok(self.gpu.limits.target_bytes.saturating_add(1));
                        }
                        target_plan(quality)
                    })?
                    .0
            };
            #[cfg(feature = "profiling")]
            reel_core::profile::count(match (quality.format, quality.samples) {
                (wgpu::TextureFormat::Rgba16Float, 4) => reel_core::profile::Phase::RenderTier16f4x,
                (wgpu::TextureFormat::Rgba16Float, 1) => reel_core::profile::Phase::RenderTier16f1x,
                (wgpu::TextureFormat::Rgba8Unorm, 1) => reel_core::profile::Phase::RenderTier8u1x,
                _ => unreachable!("negotiated color target quality"),
            });
            let pipelines = self.pipelines.get(&self.gpu, quality)?;
            let coverage_pipeline = if offscreen.coverage_requirements().iter().len() != 0 {
                Some(
                    self.pipelines
                        .get_coverage(&self.gpu, quality, &pipelines)?,
                )
            } else {
                None
            };
            for mask in plan.masks {
                let pass = match mask.group_blend {
                    Some(blend) => {
                        let code =
                            super::replay::blend_code(blend).ok_or(GpuError::Unsupported {
                                at: mask.at,
                                record: "group blend mode",
                            })?;
                        super::mask::Pass::group(code)
                    }
                    None => super::mask::Pass::Transition,
                };
                pipelines.masks.get(
                    &self.gpu,
                    quality,
                    &mask.definition.program,
                    mask.definition.parameters,
                    pass,
                    &self.budgets.resources,
                )?;
            }
            for image in images.values() {
                if image.backing.is_some() {
                    continue;
                }
                tickets.push(Reservation {
                    _shared: None,
                    _local: super::image_cache::reserve_local(
                        &budget_scope.resources,
                        image.residency.as_ref().unwrap().bytes(),
                        self.gpu.limits.resource_bytes,
                    )?,
                });
            }
            target_cache.configure(size, quality);
            let coverage_quality = self.gpu.coverage_quality(quality);
            if let Some(coverage_quality) = coverage_quality {
                coverage_target_cache.configure(size, coverage_quality);
            } else {
                coverage_target_cache.clear();
            }
            let warm = selection
                .warm
                .map(|index| {
                    self.retained.inputs.start(
                        selection.entries[index].key.clone(),
                        quality,
                        frame.key(),
                        &self.budgets.transient,
                        self.gpu.limits.transient_bytes,
                    )
                })
                .transpose()?;
            let mut ctx = Context {
                capture,
                gpu: &self.gpu,
                encoder,
                pipelines,
                quality,
                size,
                budgets: &self.budgets,
                budget_scope,
                tickets,
                images,
                image_cache: &self.images,
                glyph_cache: &self.glyphs,
                glyphs,
                glyph_plan,
                offscreen,
                effects: Vec::new(),
                white: None,
                white_cache: &self.white,
                target_cache,
                coverage_target_cache,
                coverage_quality,
                coverage_pipeline,
                retained_cache: &self.retained.inputs,
                effect_results: &self.effect_results,
                frame_effects: crate::common::effect_result::FrameEffects::new(
                    effect_results_enabled && !capture,
                ),
                feedback: &self.feedback,
                feedback_pending: Vec::new(),
                feedback_provenance: Default::default(),
                effect_inputs: Vec::new(),
                effect_uniform_cache: &self.effect_uniforms,
                effect_uniform_slots: Vec::new(),
                selection,
                transition_reads: Vec::new(),
                warm,
                warmed: false,
                warmed_capture_excluded: false,
                target_allocations: Vec::new(),
                available_targets: Vec::new(),
                target_writes: Default::default(),
                scissor: super::targets::Scissor::full(size),
                mesh_clip: None,
                paint_batch: None,
                instance_batch: None,
                #[cfg(test)]
                sprite_instances_enabled: self.sprite_instances_enabled,
                geometry_policy,
                geometry_cache,
                geometry: Vec::new(),
            };
            let transform = Affine::scale_non_uniform(
                f64::from(size[0]) / frame.info().logical_size[0],
                f64::from(size[1]) / frame.info().logical_size[1],
            );
            ctx.frame_effects
                .plan(required_target_bytes, scratch_capacity);
            ctx.adopt_effect_inputs(
                selected_effect_inputs.expect("selected target plan owns its resolved inputs"),
            )?;
            let mut output = ctx.stream(frame.drawing(), transform, second.is_none())?;
            ctx.offscreen.disable_batches();
            let mut frames = vec![frame.clone()];
            if let Some((second, progress)) = second
                && !ctx.warmed
            {
                let b = ctx.stream(second.drawing(), transform, true)?;
                if ctx.warmed {
                    output = b;
                } else {
                    let mixed = ctx.target()?;
                    ctx.combine(
                        &mixed,
                        &output.view,
                        &b.view,
                        1.,
                        0.,
                        CompositeOperation::Crossfade(progress),
                    )?;
                    output = mixed;
                }
                frames.push(second.clone());
            }
            ctx.frame_effects.seal(
                &ctx.target_writes,
                |target, token| target.pin_effect(token, &ctx.budgets.transient),
                ctx.budgets.transient_reservations(
                    &ctx.budget_scope,
                    self.gpu.limits.transient_bytes,
                    &mut ctx.tickets,
                ),
            );
            let (effect_pending, effect_pins) = ctx.frame_effects.into_work();
            drop(ctx.offscreen);
            drop(offscreen_tickets);
            self.gpu.check()?;
            let retained = if ctx.warmed {
                self.retained
                    .pending
                    .lock()
                    .unwrap()
                    .reserve(&self.budgets.transient, self.gpu.limits.transient_bytes)?;
                ctx.tickets.push(Reservation {
                    _shared: None,
                    _local: ctx
                        .budget_scope
                        .transient
                        .reserve(size_of::<super::retained::Pending>() as u64)
                        .map_err(|_| GpuError::Budget {
                            domain: "retained submission",
                            category: Some(ctx.budget_scope.transient.category()),
                            requested: size_of::<super::retained::Pending>() as u64,
                            available: self
                                .gpu
                                .limits
                                .transient_bytes
                                .saturating_sub(ctx.budget_scope.transient.usage().bytes),
                        })?,
                });
                let token = ctx
                    .warm
                    .expect("cold retained phase has an admitted output");
                let allocation = ctx
                    .target_allocations
                    .iter()
                    .find(|allocation| allocation.target.view == output.view)
                    .expect("cold retained output belongs to this preparation")
                    .clone();
                let storage = output.storage_size();
                self.retained.inputs.stage(
                    token,
                    super::retained::TransitionOutput {
                        read: super::retained::TransitionRead::new(allocation),
                        target: output.clone(),
                    },
                    super::targets::target_bytes(storage, quality)?,
                    ctx.warmed_capture_excluded,
                );
                Some(token)
            } else {
                None
            };
            let prepared = Prepared {
                capture: None,
                cache_targets: !capture,
                encoder: ctx.encoder,
                output: output.view,
                #[cfg(not(target_arch = "wasm32"))]
                texture: output.texture,
                quality,
                size,
                frames,
                tickets: ctx.tickets,
                images: ctx.images,
                white: ctx.white,
                glyphs: ctx.glyphs,
                effects: ctx.effects,
                targets: ctx.target_allocations,
                transition_reads: ctx.transition_reads,
                effect_pending,
                feedback_pending: ctx.feedback_pending,
                effect_pins,
                effect_uniform_slots: ctx.effect_uniform_slots,
                geometry: ctx.geometry,
                budget_scope: ctx.budget_scope,
                admission,
                generation: self.gpu.generation,
                owner: self.owner.clone(),
            };
            if let Some(token) = retained {
                let flight = self.submit_flight(prepared, None);
                target_cache.reserve_metadata(
                    size,
                    quality,
                    &flight.targets,
                    &self.budgets.transient,
                    self.gpu.limits.transient_bytes,
                );
                target_cache.publish(size, quality, &flight.targets);
                if let Some(coverage) = self.gpu.coverage_quality(quality) {
                    coverage_target_cache.reserve_metadata(
                        size,
                        coverage,
                        &flight.targets,
                        &self.budgets.transient,
                        self.gpu.limits.transient_bytes,
                    );
                    coverage_target_cache.publish(size, coverage, &flight.targets);
                }
                self.retained
                    .pending
                    .lock()
                    .unwrap()
                    .entries
                    .push(super::retained::Pending {
                        notify_ready: true,
                        flight,
                    });
                // Subsequent sampling uses this queue, just like effect-result
                // reuse. The flight keeps every producer lease until completion.
                self.retained.inputs.complete(token);
                return Err(GpuError::Preparing);
            }
            return Ok(prepared);
        }
    }
    pub(super) fn validate_prepared(&self, prepared: &Prepared) -> Result<(), GpuError> {
        self.gpu.check()?;
        if !Arc::ptr_eq(&prepared.owner, &self.owner) || prepared.generation != self.gpu.generation
        {
            return Err(GpuError::WrongDevice);
        }
        Ok(())
    }
    // Retained transition inputs use the same submission and buffer lifetime
    // as ordinary frames, but only a submitted frame advances feedback.
    fn submit_flight(&self, mut prepared: Prepared, id: Option<u64>) -> Inflight {
        for slot in &mut prepared.effect_uniform_slots {
            slot.upload(&self.gpu);
        }
        if id.is_some() {
            for frame in &mut prepared.frames {
                frame.retain_feedback();
            }
        }
        self.gpu.submit(prepared.encoder);
        if id.is_some() {
            for pending in prepared.feedback_pending {
                self.feedback.publish(pending);
            }
        }
        self.effect_results.submitted();
        self.effect_uniforms.submitted();
        for pending in prepared.effect_pending {
            self.effect_results
                .publish(pending, &self.budgets.transient);
        }
        self.glyphs.publish(&mut prepared.glyphs);
        let pending_fence = Arc::new(AtomicBool::new(false));
        let signal = pending_fence.clone();
        self.gpu
            .queue
            .on_submitted_work_done(move || signal.store(true, Ordering::Release));
        Inflight {
            present_id: id.filter(|_| prepared.capture.is_none()),
            _capture: prepared.capture,
            pending_fence: Some(pending_fence),
            frames: prepared.frames,
            _tickets: prepared.tickets,
            images: prepared.images,
            _white: prepared.white,
            _glyphs: prepared.glyphs,
            _effects: prepared.effects,
            targets: prepared.targets,
            _transition_reads: prepared.transition_reads,
            _effect_pins: prepared.effect_pins,
            effect_uniform_slots: prepared.effect_uniform_slots,
            _admission: prepared.admission,
            geometry: prepared.geometry,
        }
    }

    pub fn submit(&mut self, prepared: Prepared) -> Result<u64, GpuError> {
        self.validate_prepared(&prepared)?;
        self.feedback.validate(&prepared.feedback_pending)?;
        if self.inflight.len() >= self.gpu.limits.max_inflight {
            return Err(GpuError::Busy);
        }
        let id = self.next;
        self.next = id.checked_add(1).ok_or(GpuError::IdentityExhausted)?;
        if prepared.cache_targets {
            self.targets.reserve_metadata(
                prepared.size,
                prepared.quality,
                &prepared.targets,
                &self.budgets.transient,
                self.gpu.limits.transient_bytes,
            );
            if let Some(coverage_quality) = self.gpu.coverage_quality(prepared.quality) {
                self.coverage_targets.reserve_metadata(
                    prepared.size,
                    coverage_quality,
                    &prepared.targets,
                    &self.budgets.transient,
                    self.gpu.limits.transient_bytes,
                );
            }
        }
        let (cache_targets, size, quality) =
            (prepared.cache_targets, prepared.size, prepared.quality);
        let flight = self.submit_flight(prepared, Some(id));
        self.inflight.push(flight);
        self.gpu.check()?;
        self.images.submitted();
        if cache_targets {
            let targets = &self.inflight.last().unwrap().targets;
            self.targets.publish(size, quality, targets);
            if let Some(coverage) = self.gpu.coverage_quality(quality) {
                self.coverage_targets.publish(size, coverage, targets);
            }
        }
        Ok(id)
    }
}
impl Drop for Renderer {
    fn drop(&mut self) {
        // The queue may own the last references to buffers and images. Keep frame
        // leases and accounting live until it has completed or reported device loss.
        #[cfg(not(target_arch = "wasm32"))]
        let _ = self.gpu.device.poll(wgpu::PollType::wait_indefinitely());
        self.inflight.clear();
    }
}
#[cfg(test)]
mod tests;
