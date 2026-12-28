//! Native GXM execution of the common retained-frame plans.
#[path = "draw.rs"]
mod draw;
#[path = "effect.rs"]
mod effect;
#[path = "geometry.rs"]
mod geometry;
#[path = "mask.rs"]
mod mask;
#[path = "ownership.rs"]
mod ownership;
#[path = "programs.rs"]
mod programs;
#[path = "replay.rs"]
mod replay;
#[path = "resources.rs"]
mod resources;
type TargetPool = crate::common::target_cache::TargetPool<resources::Target>;
#[path = "target_encoding.rs"]
mod target_encoding;
#[path = "targets.rs"]
mod targets;
use super::{Options, native, native_error};
use crate::common::{GpuError, resources::FrameRequest};
use crate::*;
use reel_core::budget::{BudgetPool, Domain, OwnedBytes};
use resources::{Image, Images, UploadImage};
use std::{
    collections::{HashMap, VecDeque},
    rc::Rc,
};

/// Only CPU preparation enters the pool. Native owners stay on the renderer thread.
struct Workers {
    pool: rayon::ThreadPool,
    raster: crate::common::glyph::Rasterizers,
}
impl Workers {
    fn new() -> Result<Self, GpuError> {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(3)
            .stack_size(256 * 1024)
            .build()
            .map_err(|e| GpuError::Device(e.to_string()))?;
        let raster = Self::rasterizers(&pool);
        Ok(Self { pool, raster })
    }

    fn rasterizers(pool: &rayon::ThreadPool) -> crate::common::glyph::Rasterizers {
        // Even a short run can contain several expensive stroked glyphs.
        crate::common::glyph::Rasterizers::new(pool.current_num_threads(), 1)
    }
}

struct CacheRetry {
    cause: GpuError,
    released: bool,
}

enum FlightWork {
    Upload(Vec<UploadImage>),
    Replay {
        frame: RenderFrame,
        prepared: Rc<replay::Prepared>,
        presentation: Option<SubmissionId>,
    },
}

struct Flight {
    fence: Rc<native::Fence>,
    work: FlightWork,
}
/// The renderer owns its native context; the host supplies only portable lifecycle
/// and presentation callbacks. Submitted resources survive until their GPU fence.
pub struct Backend {
    context: ownership::Device,
    programs: Rc<programs::Programs>,
    limits: crate::common::GpuLimits,
    images: Images,
    glyphs: draw::GlyphCache,
    workers: Workers,
    effects: effect::Cache,
    targets: TargetPool,
    retained: crate::common::retained::Cache<resources::Target, u8>,
    feedback: crate::common::feedback::Cache<resources::Target>,
    geometry: geometry::Cache,
    info: Option<SurfaceInfo>,
    suspended: bool,
    next_submission: u64,
    device_generation: u64,
    flights: VecDeque<Flight>,
    readbacks: crate::common::resources::Readbacks,
    events: VecDeque<RenderEvent<GpuError>>,
    failed_work: Vec<replay::Work>,
    failed_prepared: Vec<Rc<replay::Prepared>>,
    failed_images: Vec<UploadImage>,
    drain_failed: bool,
}
impl Backend {
    /// Create the device and notify the host after display completion.
    /// The wake callback only signals the host; graphics work stays on this thread.
    /// Physical admission shares MAIN with CPU arenas and accounts CDRAM separately.
    #[cfg(target_os = "vita")]
    pub fn new(
        options: Options,
        wake: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
    ) -> Result<Self, GpuError> {
        let context = super::create_context(&options, wake).map_err(native_error)?;
        if options.limits.max_inflight == 0 || options.limits.image_upload_bytes_per_prepare == 0 {
            return Err(GpuError::InvalidSize);
        }
        static NEXT_DEVICE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let device_generation = NEXT_DEVICE
            .try_update(
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
                |generation| generation.checked_add(1),
            )
            .map_err(|_| GpuError::IdentityExhausted)?;
        let limits = options.limits.common(context.memory_state());
        let context = ownership::Device::new(context, limits.pool(limits.resource_bytes));
        let programs = Rc::new(programs::Programs::new(&context)?);
        Ok(Self {
            context,
            programs,
            limits,
            images: Default::default(),
            glyphs: Default::default(),
            workers: Workers::new()?,
            effects: Default::default(),
            targets: Default::default(),
            retained: Default::default(),
            feedback: Default::default(),
            geometry: Default::default(),
            info: None,
            suspended: false,
            next_submission: 1,
            device_generation,
            flights: VecDeque::new(),
            readbacks: Default::default(),
            events: VecDeque::new(),
            failed_work: Vec::new(),
            failed_prepared: Vec::new(),
            failed_images: Vec::new(),
            drain_failed: false,
        })
    }
    fn check_native(&self) -> Result<(), GpuError> {
        self.context.check()
    }
    /// Physical output dimensions used when configuring the common surface.
    pub fn output_size(&self) -> [u32; 2] {
        self.context.output_size()
    }
    /// Renderer-owned domains and their shared simultaneous budget peak.
    /// Native driver allocations have separate ownership from these budgets.
    pub fn usage(&self) -> crate::Usage {
        let [cached_images, retired_images, retired_image_readers] = self.images.usage();
        crate::Usage {
            targets: self.context.pool.used(Domain::Target),
            resources: self.context.pool.used(Domain::Texture),
            cached_images,
            retired_images,
            retired_image_readers,
            cached_geometry: self.geometry.bytes(),
            shared: Some(self.context.pool.usage()),
        }
    }
    /// Physical page commitment and capacity, read in constant time.
    pub fn native_memory_state(&self) -> native::MemoryState {
        self.context.memory_state()
    }
    /// Explicitly sample native allocator domains, separately from renderer budgets.
    /// Heap snapshots are adjacent observations; registered storage, its device
    /// suballocations and independent historical peaks must not be added together.
    pub fn native_memory_usage(&self) -> Result<super::MemoryUsage, GpuError> {
        self.context.memory_usage().map_err(native_error)
    }
    /// Drain all submitted work before releasing a departed player's resources.
    /// Call only after that player and its captures have been dropped. The native
    /// device and offline programs remain owned by this backend for the next player.
    /// A failed drain retains all owners and prevents mounting another session.
    pub fn reset_session(&mut self) -> Result<(), GpuError> {
        self.context.refresh();
        self.check_native()?;
        self.suspended = true;
        self.info = None;
        self.context.finish().map_err(native_error)?;
        self.flights.clear();
        self.check_native()?;
        self.failed_work.clear();
        self.check_native()?;
        self.failed_prepared.clear();
        self.check_native()?;
        self.failed_images.clear();
        self.check_native()?;
        self.events.clear();
        self.readbacks.cancel_window(None);
        self.images = Images::default();
        self.check_native()?;
        self.glyphs = draw::GlyphCache::default();
        // Font handles belong to the departed session. Keep only the threads.
        self.workers.raster = Workers::rasterizers(&self.workers.pool);
        self.check_native()?;
        self.feedback.clear();
        self.check_native()?;
        self.targets = TargetPool::default();
        self.check_native()?;
        self.retained.clear();
        self.check_native()?;
        self.geometry.clear();
        self.check_native()?;
        self.drain_failed = false;
        Ok(())
    }
    /// Release session resources, drain display work, and close the native device.
    /// The underlying close rejects any outstanding resource or capture owner and
    /// reports the actual device failure.
    pub fn close(mut self) -> Result<(), GpuError> {
        self.reset_session()?;
        let context = self.context.clone();
        drop(self);
        context.close().map_err(|(_, error)| native_error(error))
    }
    // A failed command can already have reached the device. Retire its owners
    // only after a successful drain; a failed drain makes this backend terminal.
    fn drain_error(&mut self) -> Result<(), GpuError> {
        let result = (|| {
            self.context.refresh();
            self.check_native()?;
            self.context.finish().map_err(native_error)?;
            self.glyphs.after_drain();
            self.context.refresh();
            self.check_native()
        })();
        self.drain_failed |= result.is_err();
        result
    }
    fn check_preparation(&self) -> Result<(), GpuError> {
        self.check_native()?;
        if self.drain_failed {
            return Err(GpuError::NativeDeviceLost(
                "GPU failure could not be drained".into(),
            ));
        }
        Ok(())
    }

    fn upload_images(
        &mut self,
        request: FrameRequest<'_>,
        required: &[crate::common::image_plan::Required<'_>],
        images: &mut HashMap<ResourceHandle, Rc<Image>>,
    ) -> Result<Vec<UploadImage>, GpuError> {
        let mut touched = Vec::new();
        let mut slice = resources::UploadSlice {
            workers: &self.workers.pool,
            remaining: self.limits.image_upload_bytes_per_prepare,
        };
        let upload = {
            let _uploading = reel_core::profile::Scope::new(reel_core::profile::Phase::Upload);
            self.images.prepare(
                &self.context,
                request,
                required,
                &mut slice,
                images,
                &mut touched,
            )
        };
        let ready = match upload {
            Ok(ready) => ready,
            // Finish submitted copies before asking for the next reload batch.
            Err(error @ GpuError::PixelsNeeded(_)) if touched.is_empty() => return Err(error),
            Err(GpuError::PixelsNeeded(_)) => false,
            Err(error) => {
                self.images.release_idle();
                if let Err(fault) = self.drain_error() {
                    self.failed_images.extend(touched);
                    return Err(fault);
                }
                return Err(error);
            }
        };
        if !ready || (matches!(request, FrameRequest::Stage) && !touched.is_empty()) {
            let fence = match self.context.fence() {
                Ok(fence) => Rc::new(fence),
                Err(error) => {
                    if let Err(fault) = self.drain_error() {
                        self.failed_images.extend(touched);
                        return Err(fault);
                    }
                    return Err(error.into());
                }
            };
            if let Err(error) = self.context.flush() {
                if let Err(fault) = self.drain_error() {
                    self.failed_images.extend(touched);
                    return Err(fault);
                }
                return Err(error.into());
            }
            self.flights.push_back(Flight {
                fence,
                work: FlightWork::Upload(touched),
            });
            return if ready {
                Ok(Vec::new())
            } else {
                Err(GpuError::Busy)
            };
        }
        Ok(touched)
    }

    fn prepare(
        &mut self,
        frame: &RenderFrame,
        size: [u32; 2],
        capture: bool,
    ) -> Result<replay::Prepared, GpuError> {
        if capture {
            self.images.release_idle();
            self.check_native()?;
        }
        let result = self.prepare_cached(frame, size, capture, None);
        if result
            .as_ref()
            .is_err_and(|error| error.is_memory_pressure())
            && !self.drain_failed
        {
            let cause = result.err().unwrap();
            let resident = self.context.pool.usage().bytes;
            self.targets.release_idle(resources::Target::cache_only);
            self.check_native()?;
            self.geometry.clear();
            self.check_native()?;
            self.images.release_idle();
            self.check_native()?;
            // Rebuild image demand once before replay. A shared-pressure retry
            // must release real capacity; flights keep all active owners alive.
            self.prepare_cached(
                frame,
                size,
                capture,
                Some(CacheRetry {
                    cause,
                    released: self.context.pool.usage().bytes < resident,
                }),
            )
        } else {
            result
        }
        .map_err(|error| {
            self.readbacks.resolve_pressure(
                error,
                FrameRequest::new(frame, capture, false),
                !self.flights.is_empty(),
            )
        })
    }

    fn prepare_cached(
        &mut self,
        frame: &RenderFrame,
        size: [u32; 2],
        capture: bool,
        retry: Option<CacheRetry>,
    ) -> Result<replay::Prepared, GpuError> {
        self.check_preparation()?;
        self.feedback.prune();
        let limits = self.limits;
        if !capture && self.retained.pending(&frame.key()) {
            return Err(GpuError::Preparing);
        }
        if self.flights.len() >= limits.max_inflight {
            return Err(GpuError::Busy);
        }
        self.images.prune();
        self.glyphs.prune();
        self.effects.prune();
        self.check_native()?;
        let selection = std::sync::Arc::new(crate::common::retained::Plan::collect(
            std::iter::once(frame),
            size,
            capture,
            |key| self.retained.lookup(key, 0, &frame.key()),
        )?);
        self.retained.retain(&selection, capture);
        let warm = selection
            .warm
            .map(|index| {
                self.retained
                    .start(selection.entries[index].key.clone(), 0, frame.key())
            })
            .transpose()?;
        let plan = {
            crate::common::image_plan::collect(
                std::iter::once(frame),
                self.context.capabilities().max_texture_size,
                capture,
                &selection,
            )?
        };
        if let Some(retry) = retry
            && retry.cause.is_memory_pressure()
        {
            let resident = self.context.pool.usage().bytes;
            self.images.retain_demand(&plan.images);
            self.check_native()?;
            self.glyphs.prune_idle();
            self.check_native()?;
            if !retry.released && self.context.pool.usage().bytes >= resident {
                return Err(retry.cause);
            }
        }
        let image_growth = self.images.validate(&plan.images, limits.resource_bytes)?;
        // Captures need independent outputs; release the ordinary scratch cache
        // before reserving them. New images also take priority under pressure.
        // Flights keep any targets that the device still owns alive.
        if capture || image_growth > self.context.pool.available(Domain::Texture) {
            self.targets = TargetPool::default();
            self.check_native()?;
        }
        for mask in &plan.masks {
            let caps = self.context.capabilities();
            if mask.definition.program.operations().len() > mask::OPERATION_CAPACITY {
                return Err(GpuError::Unsupported {
                    at: mask.at,
                    record: "mask graph exceeds the device interpreter capacity",
                });
            }
            if mask.definition.images.len() > 4 || caps.max_texture_units < 6 {
                return Err(GpuError::Unsupported {
                    at: mask.at,
                    record: "mask exceeds device texture-unit capacity",
                });
            }
            for handle in &mask.definition.images {
                if plan.images.iter().any(|image| {
                    image.source.handle() == *handle
                        && matches!(
                            image.source.view(),
                            reel_ui::resources::ResourceView::Yuv420(_)
                        )
                }) {
                    return Err(GpuError::Unsupported {
                        at: mask.at,
                        record: "mask requires an image source",
                    });
                }
            }
        }
        let mut images = HashMap::new();
        let touched = self.upload_images(
            FrameRequest::new(frame, capture, selection.warm.is_some()),
            &plan.images,
            &mut images,
        )?;
        drop(plan);
        // Captures retain their output until readback, independently of later frames.
        let mut capture_targets = TargetPool::default();
        self.check_native()?;
        let targets = if capture {
            &mut capture_targets
        } else {
            &mut self.targets
        };
        match replay::prepare(
            &self.context,
            limits,
            &self.programs,
            replay::Caches {
                images: &mut self.images,
                glyphs: &mut self.glyphs,
                workers: &self.workers,
                effects: &mut self.effects,
                targets,
                geometry: &mut self.geometry,
                retained: &self.retained,
                feedback: &self.feedback,
            },
            images,
            frame,
            size,
            capture,
            selection,
            warm,
        ) {
            Ok(prepared) => {
                if let Some(token) = prepared.retained {
                    self.retained.stage(
                        token,
                        prepared.output.clone(),
                        prepared.output.view.allocated_bytes() as u64,
                        prepared.retained_capture_excluded,
                    );
                    self.check_native()?;
                    if let Err(error) = self.submit(frame, prepared) {
                        self.retained.cancel(&frame.key());
                        return Err(error);
                    }
                    Err(GpuError::Preparing)
                } else {
                    Ok(prepared)
                }
            }
            Err((error, work)) => {
                self.images.release_idle();
                if error.is_memory_pressure() {
                    if !work.stream_started {
                        self.context.refresh();
                        if let Err(fault) = self.check_native() {
                            self.failed_work.push(work);
                            return Err(fault);
                        }
                        // Preparation has issued no draws. Native transfer leases
                        // retain any glyph uploads independently of this work owner.
                        drop(work);
                        self.check_native()?;
                        let fence = self.context.fence().map_err(native_error)?;
                        if fence.poll().map_err(native_error)? {
                            self.images.complete_uploads(&touched);
                        } else {
                            // Give pending uploads the normal completion wakeup
                            // needed for pressure reclamation and another attempt.
                            self.flights.push_back(Flight {
                                fence: Rc::new(fence),
                                work: FlightWork::Upload(touched),
                            });
                        }
                        return Err(error);
                    }
                }
                if let Err(fault) = self.drain_error() {
                    self.failed_work.push(work);
                    return Err(fault);
                }
                Err(error)
            }
        }
    }
    fn submit(
        &mut self,
        frame: &RenderFrame,
        prepared: replay::Prepared,
    ) -> Result<(Rc<replay::Prepared>, Rc<native::Fence>), GpuError> {
        let mut queued_frame = frame.clone();
        queued_frame.retain_feedback();
        let prepared = Rc::new(prepared);
        if let Err(error) = prepared.validate_feedback(&self.feedback) {
            // Replay has already encoded commands. Drain them before releasing
            // their target leases, even though this frame will not be presented.
            if let Err(fault) = self.drain_error() {
                self.failed_prepared.push(prepared);
                return Err(fault);
            }
            return Err(error);
        }
        let fence_timing = reel_core::profile::Scope::new(reel_core::profile::Phase::RenderFence);
        let fence = match self.context.fence() {
            Ok(fence) => Rc::new(fence),
            Err(error) => {
                if let Err(fault) = self.drain_error() {
                    self.failed_prepared.push(prepared);
                    return Err(fault);
                }
                return Err(error.into());
            }
        };
        if let Err(error) = self.context.flush() {
            if let Err(fault) = self.drain_error() {
                self.failed_prepared.push(prepared);
                return Err(fault);
            }
            return Err(error.into());
        }
        drop(fence_timing);
        self.flights.push_back(Flight {
            fence: fence.clone(),
            work: FlightWork::Replay {
                frame: queued_frame,
                prepared: prepared.clone(),
                presentation: None,
            },
        });
        self.check_native()?;
        self.images.submitted();
        if prepared.readback.is_none() {
            for target in prepared.targets() {
                if prepared.retained.is_none() || !target.same_allocation(&prepared.output) {
                    self.targets.put(target.view.size(), target.clone());
                }
            }
        }
        Ok((prepared, fence))
    }
}
impl RenderBackend for Backend {
    fn device_generation(&self) -> u64 {
        self.device_generation
    }
    type Error = GpuError;
    fn vsync(&self) -> Option<bool> {
        Some(self.context.vsync())
    }
    fn set_vsync(&mut self, enabled: bool) -> Result<Option<bool>, GpuError> {
        self.context.set_vsync(enabled).map_err(native_error)?;
        Ok(Some(enabled))
    }
    fn capabilities(&self) -> RenderCaps {
        RenderCaps {
            consumer: ConsumerKind::Device,
            rasterizes: true,
            effects: &[
                RenderEffect::Groups,
                RenderEffect::Clips,
                RenderEffect::AlphaMask,
                RenderEffect::LuminanceMask,
                RenderEffect::ImageMask,
                RenderEffect::ShaderEffect,
            ],
            max_texture_size: self.context.capabilities().max_texture_size,
            max_offscreen_size: self.context.capabilities().max_texture_size,
        }
    }
    fn configure(&mut self, info: SurfaceInfo) -> Result<(), GpuError> {
        self.check_native()?;
        self.readbacks.cancel_window(None);
        self.images.clear_window();
        self.retained.clear();
        self.check_native()?;
        if info.physical_size != self.output_size()
            || info.surface_epoch.0 == 0
            || !info.scale_factor.is_finite()
            || info.scale_factor <= 0.
            || info.color_encoding != ColorEncoding::Srgb
            || info.alpha_mode != AlphaMode::Opaque
        {
            return Err(GpuError::InvalidSurface);
        }
        self.info = Some(info);
        self.suspended = false;
        Ok(())
    }
    fn prepare_images(
        &mut self,
        root: WidgetId,
        images: &[ResourceLease],
    ) -> Result<(), Self::Error> {
        if self.suspended || images.is_empty() {
            self.images.cancel(FrameRequest::Stage);
            return Ok(());
        }
        self.check_preparation()?;
        if self.flights.len() >= self.limits.max_inflight {
            return Err(GpuError::Busy);
        }
        self.images.prune();
        let plan: Vec<_> = crate::common::image_plan::stage(
            root,
            images,
            self.context.capabilities().max_texture_size,
            |handle| self.images.prepared(handle),
        )
        .collect();
        let growth = self.images.validate(&plan, self.limits.resource_bytes)?;
        if growth > self.context.pool.available(Domain::Texture) {
            self.images.release_idle();
        }
        self.upload_images(FrameRequest::Stage, &plan, &mut HashMap::new())?;
        Ok(())
    }

    fn render_present(
        &mut self,
        frame: &RenderFrame,
        before_present: impl FnOnce(),
    ) -> Result<PresentOutcome, GpuError> {
        self.check_native()?;
        if self.suspended {
            return Ok(PresentOutcome::Skipped(SkipReason::Suspended));
        }
        let info = self.info.ok_or(GpuError::InvalidSurface)?;
        if frame.surface_epoch() != info.surface_epoch
            || frame.info().physical_size != info.physical_size
        {
            return Err(GpuError::WrongSurface);
        }
        let id = SubmissionId(self.next_submission);
        let next = self
            .next_submission
            .checked_add(1)
            .ok_or(GpuError::IdentityExhausted)?;
        #[cfg(feature = "profiling")]
        let completion = crate::profiling::FrameCompletion::start();
        self.readbacks.cancel_window(None);
        let preparation = self.prepare(frame, info.physical_size, false);
        let prepared = match preparation {
            Err(GpuError::Preparing) => return Ok(PresentOutcome::Preparing),
            result => result?,
        };
        if let Err(error) =
            self.programs
                .present(&self.context, &prepared.output, info.physical_size)
        {
            if let Err(fault) = self.drain_error() {
                self.failed_prepared.push(Rc::new(prepared));
                return Err(fault);
            }
            return Err(error);
        }
        self.next_submission = next;
        let (prepared, fence) = self.submit(frame, prepared)?;
        #[cfg(feature = "profiling")]
        if let Some(completion) = completion {
            completion
                .complete(|timeout| fence.wait(timeout))
                .map_err(native_error)?;
        }
        #[cfg(not(feature = "profiling"))]
        let _ = fence;
        before_present();
        {
            let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::Present);
            self.context.present().map_err(native_error)?;
        }
        let FlightWork::Replay { presentation, .. } = &mut self.flights.back_mut().unwrap().work
        else {
            unreachable!("submitted frame")
        };
        *presentation = Some(id);
        self.feedback
            .accept(frame.surface_epoch(), prepared.take_feedback_pending());
        Ok(PresentOutcome::PresentAccepted(frame.frame_id()))
    }
    fn cancel_preparation(&mut self, frame: &RenderFrame) {
        self.readbacks.cancel_window(Some(frame));
        self.images
            .cancel(crate::common::resources::FrameRequest::Window(frame));
        self.retained.cancel(&frame.key());
    }
    fn poll(&mut self, out: &mut Vec<RenderEvent<GpuError>>, limit: usize) -> Result<(), GpuError> {
        self.check_native()?;
        while self.events.len() < limit {
            let Some(flight) = self.flights.front() else {
                break;
            };
            if !flight.fence.poll().map_err(native_error)? {
                break;
            }
            let flight = self.flights.pop_front().unwrap();
            let event = match &flight.work {
                FlightWork::Upload(uploads) => {
                    self.images.complete_uploads(uploads);
                    RenderEvent::ResourcesAvailable
                }
                FlightWork::Replay {
                    frame,
                    prepared,
                    presentation,
                } => {
                    for image in prepared.images().values() {
                        self.images.complete_upload(image);
                    }
                    prepared.recycle_geometry(&mut self.geometry);
                    if let Some(token) = prepared.retained {
                        self.retained.complete(token);
                    }
                    match presentation {
                        Some(id) => RenderEvent::RenderFinished {
                            id: *id,
                            frame: frame.frame_id(),
                        },
                        None => RenderEvent::ResourcesAvailable,
                    }
                }
            };
            self.events.push_back(event);
        }
        // A frame fence represents its last scene. Retire every completed native
        // scene and transfer before pruning pools or admitting the next frame.
        self.context.poll().map_err(native_error)?;
        if self.events.len() < limit
            && self.readbacks.take_available()
            && !self
                .events
                .iter()
                .any(|event| matches!(event, RenderEvent::ResourcesAvailable))
        {
            self.events.push_back(RenderEvent::ResourcesAvailable);
        }
        out.extend(self.events.drain(..limit.min(self.events.len())));
        self.images.prune();
        self.glyphs.prune();
        self.effects.prune();
        self.check_native()
    }
    fn has_pending(&self) -> bool {
        !self.flights.is_empty() || !self.events.is_empty() || self.readbacks.pending()
    }
    fn suspend(&mut self) {
        self.readbacks.cancel_window(None);
        self.images.clear_window();
        self.retained.clear();
        self.suspended = true;
        self.info = None;
    }
}
/// Requested readback owns the exact frame and its GPU result until completion.
pub struct Capture {
    prepared: Option<Rc<replay::Prepared>>,
    fence: Rc<native::Fence>,
    size: [u32; 2],
    output: BudgetPool,
    _frame: RenderFrame,
    pixels: Option<OwnedBytes>,
    wake: reel_core::wake::WakeSignal,
}
impl crate::capture::CaptureBackend for Backend {
    type Error = GpuError;
    type Capture = Capture;
    fn capture(
        &mut self,
        frame: &RenderFrame,
        size: [u32; 2],
        output: &BudgetPool,
        wake: reel_core::wake::WakeSignal,
    ) -> Result<Capture, GpuError> {
        if size.contains(&0)
            || size
                .iter()
                .any(|&n| n > self.context.capabilities().max_texture_size)
        {
            return Err(GpuError::InvalidSize);
        }
        let _feedback = frame.drawing().capture_feedback();
        let mut prepared = self.prepare(frame, size, true)?;
        prepared.readback = Some(self.readbacks.lease(&wake));
        let (prepared, fence) = self.submit(frame, prepared)?;
        wake.wake();
        Ok(Capture {
            prepared: Some(prepared),
            fence,
            size,
            output: output.clone(),
            _frame: frame.clone(),
            pixels: None,
            wake,
        })
    }
    fn cancel_capture_preparation(&mut self, frame: &RenderFrame) {
        self.images
            .cancel(crate::common::resources::FrameRequest::Capture(frame));
    }
    fn poll_capture(
        &mut self,
        capture: &mut Capture,
        max_bytes: u64,
    ) -> Result<Option<crate::capture::CapturedPixels>, GpuError> {
        self.check_native()?;
        if !capture.fence.poll().map_err(native_error)? {
            return Ok(None);
        }
        let Some(prepared) = capture.prepared.as_ref() else {
            return Ok(None);
        };
        let row = capture.size[0] as usize * 4;
        let total = row
            .checked_mul(capture.size[1] as usize)
            .ok_or(GpuError::InvalidSize)?;
        if capture.pixels.is_none() {
            capture.pixels = Some(
                OwnedBytes::with_capacity(total, &capture.output, Domain::Image)
                    .map_err(|e| GpuError::Readback(e.message))?,
            );
        }
        let rgba = capture.pixels.as_mut().unwrap();
        let first_row = rgba.as_slice().len() / row;
        let rows =
            crate::capture::readback_rows(row, capture.size[1] as usize - first_row, max_bytes);
        self.context
            .read_rgba(
                &prepared.output.framebuffer,
                first_row as u32,
                rgba.append_zeroed(rows * row),
            )
            .map_err(native_error)?;
        if rgba.as_slice().len() < total {
            capture.wake.wake();
            return Ok(None);
        }
        let prepared = capture.prepared.take().unwrap();
        let encoding = match prepared.output.framebuffer.encoding() {
            native::SurfaceEncoding::Linear => crate::capture::CaptureEncoding::Linear,
            native::SurfaceEncoding::Srgb => crate::capture::CaptureEncoding::Srgb,
        };
        prepared.recycle_geometry(&mut self.geometry);
        let rgba = capture.pixels.take().unwrap();
        Ok(Some(crate::capture::CapturedPixels {
            size: capture.size,
            rgba,
            encoding,
        }))
    }
}
impl Drop for Backend {
    fn drop(&mut self) {
        if !self.context.refresh() && self.context.finish().is_ok() {
            self.flights.clear();
            self.failed_work.clear();
            self.failed_prepared.clear();
            self.failed_images.clear();
            self.glyphs.after_drain();
            self.targets = TargetPool::default();
        } else {
            std::mem::forget(self.programs.clone());
            std::mem::forget(std::mem::take(&mut self.flights));
            std::mem::forget(std::mem::take(&mut self.failed_work));
            std::mem::forget(std::mem::take(&mut self.failed_prepared));
            std::mem::forget(std::mem::take(&mut self.failed_images));
            std::mem::forget(std::mem::take(&mut self.images));
            std::mem::forget(std::mem::take(&mut self.glyphs));
            std::mem::forget(std::mem::take(&mut self.targets));
        }
    }
}
