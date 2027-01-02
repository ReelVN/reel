use super::{
    Gpu, GpuError, Quality,
    pipeline::{CompositeOperation, PipelineSlots},
    replay::Context,
};
use crate::Usage;
use hashbrown::HashMap;
use reel_core::budget::{Domain, BudgetPool};
use reel_ui::frame::RenderFrame;
use reel_ui::kurbo::Affine;
use smallvec::SmallVec;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

// Claim first so concurrent preparations cannot both use the last slot.
// The renderer itself owns the only reference outside uploads and frames.
pub(super) fn admit(owner: &Arc<()>, limit: usize) -> Result<Arc<()>, GpuError> {
    let claim = owner.clone();
    if Arc::strong_count(&claim) - 1 > limit {
        return Err(GpuError::Busy);
    }
    Ok(claim)
}

pub struct Prepared {
    pub(super) capture: Option<Arc<super::capture::ReadbackStorage>>,
    pub(super) encoder: wgpu::CommandEncoder,
    pub(super) output: Arc<super::target_cache::Allocation>,
    pub(super) quality: Quality,
    pub(super) size: [u32; 2],
    cache_targets: bool,
    frames: SmallVec<[RenderFrame; 2]>,
    images: HashMap<reel_ui::resources::ResourceHandle, Arc<super::resources::Image>>,
    white: Option<Arc<super::resources::WhiteTexture>>,
    glyphs: super::glyph_cache::FrameGlyphs,
    effects: Vec<Arc<super::effect::Compiled>>,
    targets: super::target_cache::Checkout,
    transition_reads: Vec<super::retained::TransitionRead>,
    feedback_pending: Vec<crate::common::feedback::Pending<super::targets::Target>>,
    feedback_reads: Vec<super::targets::Target>,
    uniforms: super::uniform::Pages,
    generation: super::DeviceGeneration,
    owner: Arc<()>,
}
impl Prepared {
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
    frames: SmallVec<[RenderFrame; 2]>,
    images: HashMap<reel_ui::resources::ResourceHandle, Arc<super::resources::Image>>,
    _white: Option<Arc<super::resources::WhiteTexture>>,
    _glyphs: super::glyph_cache::FrameGlyphs,
    _effects: Vec<Arc<super::effect::Compiled>>,
    targets: super::target_cache::Slots,
    _transition_reads: Vec<super::retained::TransitionRead>,
    _feedback_reads: Vec<super::targets::Target>,
    uniforms: super::uniform::Pages,
    _owner: Arc<()>,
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
            if self.uniforms.mapped()? {
                self.pending_fence = None;
            }
        }
        Ok(())
    }
}

pub struct Renderer {
    pub(super) gpu: Gpu,
    pub(super) capture_output: Option<super::SurfacePass>,
    pub(super) readbacks: crate::common::resources::Readbacks,
    inflight: Vec<Inflight>,
    next: u64,
    pub(super) budgets: BudgetPool,
    owner: Arc<()>,
    pipelines: PipelineSlots,
    images: super::image_cache::ImageCache,
    white: Mutex<Option<Arc<super::resources::WhiteTexture>>>,
    glyphs: super::glyph_cache::GlyphCache,
    targets: Arc<super::target_cache::TargetCache>,
    geometry: super::geometry::Cache,
    retained: super::retained::Cache,
    uniforms: super::uniform::Ring,
    pub(super) feedback: crate::common::feedback::Cache<super::targets::Target>,
}

impl Renderer {
    pub fn gpu(&self) -> &Gpu {
        &self.gpu
    }
    pub fn new(gpu: Gpu) -> Self {
        let budgets = gpu.limits.pool(u64::MAX);
        Self {
            uniforms: super::uniform::Ring::new(&gpu),
            gpu,
            capture_output: None,
            readbacks: Default::default(),
            inflight: Vec::new(),
            next: 1,
            budgets,
            owner: Arc::new(()),
            pipelines: PipelineSlots::default(),
            images: Default::default(),
            white: Default::default(),
            glyphs: Default::default(),
            targets: Default::default(),
            geometry: Default::default(),
            retained: Default::default(),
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
        pipelines.masks.prepare_builtin(&self.gpu, quality)
    }
    #[cfg(all(test, feature = "gpu-tests"))]
    pub(crate) fn prepare_pipelines(&self) -> Result<(), GpuError> {
        for quality in self.gpu.supported_qualities() {
            self.prepare_quality(quality)?;
        }
        Ok(())
    }
    /// Size the image staging cache for the viewport before the first frame.
    pub(super) fn prepare_viewport(&self, size: [u32; 2]) -> Result<(), GpuError> {
        if size.contains(&0) {
            return Ok(());
        }
        let viewport_upload =
            super::resources::row_bytes(size[0]).saturating_mul(u64::from(size[1]));
        self.images.prepare_staging(&self.gpu, viewport_upload)?;
        self.gpu.check()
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
        self.gpu.bindings.clear();
        self.feedback.prune();
        self.geometry.clear();
        self.uniforms.clear();
        self.glyphs.prune_idle();
        self.images.release_idle();
        self.pipelines.prune_masks();
        self.targets.release_idle();
    }

    /// Current renderer-owned residency across the shared accounting domains.
    pub fn usage(&self) -> Usage {
        let [cached_images, retired_images, retired_image_readers] = self.images.usage();
        Usage {
            targets: self.budgets.used(Domain::Target),
            resources: self.budgets.used(Domain::Texture),
            cached_images,
            retired_images,
            retired_image_readers,
            cached_geometry: self.geometry.bytes() + self.uniforms.bytes(),
            shared: Some(self.budgets.usage()),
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
            || !self.retained.pending.lock().unwrap().is_empty()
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
            for pending in retained.iter_mut() {
                if limit != 0 && std::mem::take(&mut pending.notify_ready) {
                    resources_available = true;
                    limit -= 1;
                }
                pending.flight.poll_completion()?;
            }
            retained.retain_mut(|pending| {
                if limit == 0 || pending.flight.pending_fence.is_some() {
                    return true;
                }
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
    /// Queue decoded stage images without preparing a frame or changing input.
    pub fn prepare_images(
        &self,
        root: reel_ui::core::WidgetId,
        sources: &[reel_ui::resources::ResourceLease],
    ) -> Result<(), GpuError> {
        use crate::common::resources::FrameRequest;
        if sources.is_empty() {
            self.images.cancel(FrameRequest::Stage);
            return Ok(());
        }
        self.gpu.check()?;
        self.images.prune();
        let mut plan = self.images.stage(
            root,
            sources,
            self.gpu.device.limits().max_texture_dimension_2d,
        );
        let _upload = reel_core::profile::Scope::new(reel_core::profile::Phase::Upload);
        self.images.prepare(
            &self.gpu,
            FrameRequest::Stage,
            &mut plan,
            &self.budgets,
            &self.owner,
            &self.glyphs,
        )?;
        Ok(())
    }

    /// Prepare an immutable candidate. `Preparing` means internal GPU dependencies
    /// were submitted; poll completions and retry this same candidate. Cancellation
    /// releases cache ownership while submitted owners remain until their fence.
    pub fn prepare(&self, frame: &RenderFrame) -> Result<Prepared, GpuError> {
        self.prepare_frames(frame, None, frame.info().physical_size, None)
    }
    /// Cancel exact-candidate continuation while submitted owners await their fence.
    pub fn cancel_preparation(&mut self, frame: &RenderFrame) {
        self.readbacks.cancel_window(Some(frame));
        self.images
            .cancel(crate::common::resources::FrameRequest::Window(frame));
        self.retained.inputs.cancel(&frame.key());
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
    pub(super) fn release_idle_targets(&self) {
        self.targets.release_idle();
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
        self.prepare_frames(from, Some((to, progress)), from.info().physical_size, None)
    }
    pub(super) fn prepare_frames(
        &self,
        frame: &RenderFrame,
        second: Option<(&RenderFrame, f32)>,
        size: [u32; 2],
        readback: Option<u64>,
    ) -> Result<Prepared, GpuError> {
        let capture = readback.is_some();
        if !capture {
            self.feedback.prune();
        }
        let mut epoch = self.retained.epoch.lock().unwrap();
        if !capture && *epoch != Some(frame.surface_epoch()) {
            self.retained.inputs.clear();
            self.uniforms.clear();
            *self.retained.ceiling.lock().unwrap() = None;
            *epoch = Some(frame.surface_epoch());
        }
        drop(epoch);
        if !capture && self.retained.inputs.pending(&frame.key()) {
            return Err(GpuError::Preparing);
        }
        let best = self.gpu.quality(size)?;
        let mut quality = best;
        let workload = super::retained::Workload {
            size,
            commands: frame.commands().len(),
            masks: frame.masks().len(),
        };
        let single = !capture && second.is_none() && frame.drawing().transitions().is_empty();
        let mut previous_cost = 0;
        if single
            && let Some((previous, limit, cost)) = *self.retained.ceiling.lock().unwrap()
            && previous == workload
        {
            quality = limit;
            previous_cost = cost;
        }
        let mut retry_images = false;
        loop {
            let cached = self.retained.inputs.quality();
            let selection = crate::common::retained::Plan::collect(
                std::iter::once(frame).chain(second.map(|(frame, _)| frame)),
                size,
                capture,
                |key| cached.and_then(|q| self.retained.inputs.lookup(key, q, &frame.key())),
            )?;
            self.retained.inputs.retain(&selection, capture);
            if selection.has_cached() {
                quality = cached.expect("retained transition quality");
            }
            let attempt = self.prepare_cached(
                frame,
                second,
                size,
                readback,
                quality,
                selection,
                retry_images,
            );
            match attempt {
                Ok((prepared, cost)) => {
                    // Equal command counts can hide a smaller isolated area or a group
                    // that now draws inline. Re-evaluate once when actual demand falls.
                    if cost < previous_cost {
                        quality = best;
                        previous_cost = 0;
                        *self.retained.ceiling.lock().unwrap() = None;
                        continue;
                    }
                    if single && quality != best {
                        *self.retained.ceiling.lock().unwrap() = Some((workload, quality, cost));
                    }
                    return Ok(prepared);
                }
                Err(
                    error @ GpuError::Budget {
                        category: Some(Domain::Target),
                        ..
                    },
                ) => {
                    let Some(lower) = self
                        .gpu
                        .supported_qualities()
                        .skip_while(|candidate| *candidate != quality)
                        .nth(1)
                    else {
                        return Err(error);
                    };
                    quality = lower;
                    if !capture {
                        self.retained.inputs.clear();
                        previous_cost = 0;
                    }
                }
                Err(GpuError::Pressure {
                    category: Some(Domain::Texture),
                    ..
                }) if !retry_images => {
                    self.images.clear_staging_and_retired();
                    let mut white = self.white.lock().unwrap();
                    if white
                        .as_ref()
                        .is_some_and(|white| Arc::strong_count(white) == 1)
                    {
                        *white = None;
                    }
                    retry_images = true;
                }
                Err(error) => return Err(error),
            }
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn prepare_cached(
        &self,
        frame: &RenderFrame,
        second: Option<(&RenderFrame, f32)>,
        size: [u32; 2],
        readback: Option<u64>,
        quality: Quality,
        selection: crate::common::retained::Plan,
        retry_images: bool,
    ) -> Result<(Prepared, u64), GpuError> {
        let capture = readback.is_some();
        // Capture checks out independent scratch and never publishes it.
        let capture_geometry = super::geometry::Cache::default();
        let geometry_cache = if capture {
            &capture_geometry
        } else {
            &self.geometry
        };
        self.gpu.check()?;
        self.images.prune();
        self.glyphs.prune();
        let mut plan = super::image_plan::collect(
            std::iter::once(frame).chain(second.map(|(frame, _)| frame)),
            self.gpu.device.limits().max_texture_dimension_2d,
            capture,
            &selection,
        )?;
        if retry_images {
            self.images.retain_demand(&plan.images);
            self.geometry.glyphs.lock().unwrap().clear();
            self.glyphs.prune_idle();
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
        let upload = reel_core::profile::Scope::new(reel_core::profile::Phase::Upload);
        let images = self.images.prepare(
            &self.gpu,
            crate::common::resources::FrameRequest::new(frame, capture, selection.warm.is_some()),
            &mut plan.images,
            &self.budgets,
            &self.owner,
            &self.glyphs,
        )?;
        drop(upload);
        // Image uploads own a separate submission slot. Claim the frame's
        // slot after they submit, before building anything a busy retry drops.
        let owner = admit(&self.owner, self.gpu.limits.max_inflight)?;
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
                images: &self.images,
            },
        )?;
        let feedback_bytes = self.feedback.resident_bytes_unique(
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
        // Feedback and the capture's sRGB target and aligned readback buffer
        // stay resident alongside scratch, regardless of the selected tier.
        let fixed_bytes = feedback_bytes
            .checked_add(readback.unwrap_or(0))
            .ok_or(GpuError::InvalidSize)?;
        let target_bytes = fixed_bytes
            .checked_add(selection.retained_bytes())
            .ok_or(GpuError::InvalidSize)?;
        let coverage_quality = self.gpu.coverage_quality(quality);
        let pipelines = self.pipelines.get(&self.gpu, quality)?;
        let coverage_pipeline = if coverage_quality.is_some() {
            Some(
                self.pipelines
                    .get_coverage(&self.gpu, quality, &pipelines)?,
            )
        } else {
            None
        };
        let mut ctx = Context {
            capture,
            gpu: &self.gpu,
            encoder,
            pipelines,
            quality,
            state: crate::common::replay::State::new(size),
            budgets: &self.budgets,
            images,
            image_cache: &self.images,
            glyph_cache: &self.glyphs,
            glyphs,
            glyph_plan,
            effects: Vec::new(),
            white: None,
            white_cache: &self.white,
            coverage_quality,
            coverage_pipeline,
            retained_cache: &self.retained.inputs,
            feedback: &self.feedback,
            surface: frame.surface_epoch(),
            feedback_pending: Vec::new(),
            feedback_reads: Vec::new(),
            uniforms: self.uniforms.begin(&self.gpu),
            selection,
            transition_reads: Vec::new(),
            target_bytes,
            target_allocations: self.targets.checkout(),
            available_targets: Default::default(),
            target_writes: Default::default(),
            paint_batch: None,
            geometry_cache,
        };
        let replay = reel_core::profile::Scope::new(reel_core::profile::Phase::Replay);
        let mut output = ctx.stream(frame.drawing(), transform, second.is_none())?;
        let mut frames = smallvec::smallvec![frame.clone()];
        if let Some((second, progress)) = second
            && ctx.state.warmed.is_none()
        {
            let b = ctx.stream(second.drawing(), transform, true)?;
            if ctx.state.warmed.is_some() {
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
        drop(replay);
        self.gpu.check()?;
        let retained = if let Some(excluded) = ctx.state.warmed {
            let index = ctx.selection.warm.expect("cold retained transition");
            let token = self.retained.inputs.start(
                ctx.selection.entries[index].key.clone(),
                quality,
                frame.key(),
            )?;
            Some((
                token,
                excluded,
                super::targets::target_bytes(output.storage_size(), quality)?,
            ))
        } else {
            None
        };
        let prepared = Prepared {
            capture: None,
            cache_targets: !capture,
            encoder: ctx.encoder,
            output: ctx.target_allocations.slots[output.slot].clone(),
            quality,
            size,
            frames,
            images: ctx.images,
            white: ctx.white,
            glyphs: ctx.glyphs,
            effects: ctx.effects,
            targets: ctx.target_allocations,
            transition_reads: ctx.transition_reads,
            feedback_pending: ctx.feedback_pending,
            feedback_reads: ctx.feedback_reads,
            uniforms: ctx.uniforms.pages,
            generation: self.gpu.generation,
            owner,
        };
        if let Some((token, excluded, bytes)) = retained {
            let flight = self.submit_flight(prepared, false)?;
            let read = super::retained::TransitionRead::new(flight.targets[output.slot].clone());
            self.retained.inputs.stage(
                token,
                super::retained::TransitionOutput {
                    read,
                    target: output,
                },
                bytes,
                excluded,
            );
            self.targets.publish(&flight.targets);
            self.retained
                .pending
                .lock()
                .unwrap()
                .push(super::retained::Pending {
                    notify_ready: true,
                    flight,
                });
            // Queue order allows the next submission to sample this output.
            self.retained.inputs.complete(token);
            return Err(GpuError::Preparing);
        }
        Ok((prepared, ctx.target_bytes))
    }
    pub(super) fn validate_prepared(&self, prepared: &Prepared) -> Result<(), GpuError> {
        self.gpu.check()?;
        if !Arc::ptr_eq(&prepared.owner, &self.owner) || prepared.generation != self.gpu.generation
        {
            return Err(GpuError::WrongDevice);
        }
        Ok(())
    }
    // Encoded work stays alive until the fence, even if presentation fails.
    fn submit_flight(&self, mut prepared: Prepared, live: bool) -> Result<Inflight, GpuError> {
        if live {
            for frame in &mut prepared.frames {
                frame.retain_feedback();
            }
        }
        prepared.uniforms.submit(&self.gpu, prepared.encoder)?;
        self.glyphs.publish(&mut prepared.glyphs);
        let pending_fence = Arc::new(AtomicBool::new(false));
        let signal = pending_fence.clone();
        self.gpu
            .queue
            .on_submitted_work_done(move || signal.store(true, Ordering::Release));
        Ok(Inflight {
            present_id: None,
            _capture: prepared.capture,
            pending_fence: Some(pending_fence),
            frames: prepared.frames,
            images: prepared.images,
            _white: prepared.white,
            _glyphs: prepared.glyphs,
            _effects: prepared.effects,
            targets: prepared.targets.submitted(),
            _transition_reads: prepared.transition_reads,
            _feedback_reads: prepared.feedback_reads,
            uniforms: prepared.uniforms,
            _owner: prepared.owner,
        })
    }

    pub fn submit(&mut self, prepared: Prepared) -> Result<u64, GpuError> {
        self.submit_with(prepared, |_| Ok(()))
    }
    pub(super) fn submit_with(
        &mut self,
        mut prepared: Prepared,
        present: impl FnOnce(&Gpu) -> Result<(), GpuError>,
    ) -> Result<u64, GpuError> {
        self.validate_prepared(&prepared)?;
        self.feedback.validate(&prepared.feedback_pending)?;
        if self.inflight.len() >= self.gpu.limits.max_inflight {
            return Err(GpuError::Busy);
        }
        let id = self.next;
        self.next = id.checked_add(1).ok_or(GpuError::IdentityExhausted)?;
        let cache_targets = prepared.cache_targets;
        let surface = prepared.frames[0].surface_epoch();
        let feedback = std::mem::take(&mut prepared.feedback_pending);
        let flight = self.submit_flight(prepared, cache_targets)?;
        self.inflight.push(flight);
        self.gpu.check()?;
        self.images.submitted();
        present(&self.gpu)?;
        if cache_targets {
            let flight = self.inflight.last_mut().unwrap();
            flight.present_id = Some(id);
            self.targets.publish(&flight.targets);
            self.feedback.accept(surface, feedback);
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
