//! Event-loop scheduling for the existing Aside session driver, without native handles.
use crate::aside_session::{AsideSessionUi, StoryProgress, StoryState};
use reel_engine::aside::{GcBudget, RunOutcome, SliceBudget};
#[cfg(test)]
mod checkpoints;
#[cfg(test)]
mod clock_sampling;
pub(crate) mod history;
#[cfg(feature = "profiling")]
mod profile_output;
#[cfg(test)]
mod save_cost;
mod saves;
mod start;
#[cfg(test)]
mod transition_timing;

type Error = Box<dyn std::error::Error>;

#[cfg(feature = "profiling")]
struct ClockProfile {
    started: std::time::Instant,
    identity: reel_engine::SessionIdentity,
    stats: aside_vm::executor::VmStats,
}

/// Backend-independent VM, activity and GC scheduler. Hosts supply monotonic
/// time and call `wake_input` after submitting input to the session driver.
pub struct StoryRuntime {
    driver: Option<Box<AsideSessionUi>>,
    saves: Option<Box<crate::saves::RuntimeSaves>>,
    capture: Option<crate::saves::Capture>,
    capture_started: Option<u64>,
    frame_capture_enabled: bool,
    window_control_enabled: bool,
    media_factory: Option<Box<dyn Fn() -> Box<dyn reel_engine::media::MediaBackend>>>,
    retiring: Option<Box<AsideSessionUi>>,
    starting: Option<reel_engine::aside::source::StoryFunction>,
    runnable: bool,
    collecting: bool,
    gc_turn: bool,
    retry_after_collection: bool,
    retried_collection: bool,
    closing: bool,
    logical_ns: u64,
    clock_turn_pending: bool,
    clock_sample_requested: bool,
    #[cfg(feature = "profiling")]
    deferred_frame_samples: [u64; 2],
    #[cfg(feature = "profiling")]
    frame_sample_deferred: bool,
    #[cfg(feature = "profiling")]
    clock_profile: Option<ClockProfile>,
    #[cfg(feature = "profiling")]
    progress_profile: Option<ClockProfile>,
    #[cfg(feature = "profiling")]
    trace_progress: bool,
    #[cfg(feature = "profiling")]
    stage_profile: Option<(std::time::Instant, reel_engine::SessionIdentity)>,
    #[cfg(feature = "profiling")]
    stage_batches: u64,
    #[cfg(feature = "profiling")]
    stage_batch_max_ns: u64,
    time_offset_ns: u64,
    suspended_at: Option<u64>,
    suspended_ns: u64,
}

/// Availability of the next drawing, independent of VM and service work.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameProduction {
    Ready,
    ProjectionQueued,
    CandidateRetained,
}

/// The producer that selected the next host wake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WakeSource {
    Ready,
    Maintenance,
    Save,
    AssetRead,
    Transition,
    Dialogue,
    Activity,
    Media,
    Localization,
    UiAnimation,
    Capture,
}

impl StoryRuntime {
    pub fn new(driver: AsideSessionUi) -> Self {
        Self {
            driver: Some(Box::new(driver)),
            saves: None,
            capture: None,
            capture_started: None,
            frame_capture_enabled: false,
            window_control_enabled: false,
            media_factory: None,
            retiring: None,
            starting: None,
            runnable: true,
            collecting: false,
            gc_turn: false,
            retry_after_collection: false,
            retried_collection: false,
            closing: false,
            logical_ns: 0,
            clock_turn_pending: false,
            clock_sample_requested: true,
            #[cfg(feature = "profiling")]
            deferred_frame_samples: [0; 2],
            #[cfg(feature = "profiling")]
            frame_sample_deferred: false,
            #[cfg(feature = "profiling")]
            clock_profile: None,
            #[cfg(feature = "profiling")]
            progress_profile: None,
            #[cfg(feature = "profiling")]
            trace_progress: cfg!(target_os = "vita")
                || std::env::var_os("REEL_DIAGNOSTIC_TRACE").is_some(),
            #[cfg(feature = "profiling")]
            stage_profile: None,
            #[cfg(feature = "profiling")]
            stage_batches: 0,
            #[cfg(feature = "profiling")]
            stage_batch_max_ns: 0,
            time_offset_ns: 0,
            suspended_at: None,
            suspended_ns: 0,
        }
    }

    pub fn driver(&self) -> &AsideSessionUi {
        self.driver
            .as_deref()
            .unwrap_or_else(|| self.capture.as_ref().unwrap().owner())
    }
    pub fn capturing(&self) -> bool {
        self.capture.is_some()
    }
    pub fn driver_mut(&mut self) -> Result<&mut AsideSessionUi, Error> {
        self.interrupt_capture()?;
        Ok(self.driver.as_mut().unwrap())
    }
    /// Accept the actual compiled frame at the host's monotonic nanosecond time.
    /// Transition starts use the same restored offset and suspension accounting
    /// as story ticks, without advancing activities or executing script here.
    pub fn presented_frame(
        &mut self,
        bridge: &reel_ui::bridge::PresentationBridge,
        receipt: &crate::session::RecordedProjection,
        frame: &reel_ui::frame::RenderFrame,
        accepted_host_ns: u64,
    ) -> Result<(), Error> {
        if self.capturing() {
            return Ok(());
        }
        let accepted_time = self.logical_time_at(accepted_host_ns) as f64 / 1_000_000_000.;
        let wait_revision = self.driver().adapter().vm().wait_revision();
        let was_runnable = self.runnable;
        self.driver
            .as_mut()
            .unwrap()
            .presented_frame(bridge, receipt, frame, accepted_time)?;
        self.wake_ready();
        self.clock_sample_requested |= (!was_runnable && self.runnable)
            || wait_revision != self.driver().adapter().vm().wait_revision();
        self.remember_dialogue(receipt);
        Ok(())
    }
    fn logical_time_at(&self, host_ns: u64) -> u64 {
        self.logical_ns.max(
            self.suspended_at
                .unwrap_or(host_ns)
                .saturating_add(self.time_offset_ns)
                .saturating_sub(self.suspended_ns),
        )
    }
    pub fn with_saves(mut self, saves: crate::saves::RuntimeSaves) -> Self {
        self.saves = Some(Box::new(saves));
        self
    }
    pub fn set_saves(&mut self, saves: crate::saves::RuntimeSaves) {
        self.saves = Some(Box::new(saves));
    }
    /// Enable only when the host drives CaptureService against its accepted frame.
    /// Otherwise capture requests fail explicitly instead of waiting for a backend.
    pub fn set_frame_capture_enabled(&mut self, enabled: bool) {
        self.frame_capture_enabled = enabled;
    }
    /// Enable only when the host consumes and completes window requests.
    pub fn set_window_control_enabled(&mut self, enabled: bool) {
        self.window_control_enabled = enabled;
    }
    /// Supply fresh device adapters for new sessions and restored saves.
    /// This is independent of whether the host installs save storage.
    pub fn set_media_factory(
        &mut self,
        factory: impl Fn() -> Box<dyn reel_engine::media::MediaBackend> + 'static,
    ) {
        self.media_factory = Some(Box::new(factory));
    }
    pub fn with_media_factory(
        mut self,
        factory: impl Fn() -> Box<dyn reel_engine::media::MediaBackend> + 'static,
    ) -> Self {
        self.set_media_factory(factory);
        self
    }
    pub fn needs_tick(&self) -> bool {
        if self.starting.is_some()
            || self.retiring.is_some()
            || self.capture.is_some()
            || self.saves.as_ref().is_some_and(|s| s.busy())
        {
            return true;
        }
        (self.suspended_at.is_none() || self.closing)
            && (self.needs_work()
                || self.host_work_pending()
                || self.driver().adapter().has_save_requests()
                || self.driver().adapter().save_results_pending()
                || self.driver().adapter().has_capture_requests()
                || self.driver().adapter().has_window_requests()
                || self.driver().adapter().media_poll_after().is_some()
                || self.driver().adapter().localization_pending()
                || self.driver().activities_need_time()
                || self.driver().ui().dialogue_needs_time())
    }

    /// Suspend story time. Execution deadlines always remain on the unadjusted host clock.
    pub fn suspend(&mut self, now_ns: u64) -> Result<(), Error> {
        self.interrupt_capture()?;
        self.suspended_at.get_or_insert(now_ns);
        self.runnable |= self.driver().ui().session().reading().skipping();
        self.driver
            .as_mut()
            .unwrap()
            .ui_mut()
            .session_mut()
            .set_skip_reading(false, false, false);
        let logical_ns = self.logical_time_at(now_ns);
        let speed = self.driver().adapter().game_settings().text_speed;
        self.driver
            .as_mut()
            .unwrap()
            .ui_mut()
            .suspend_dialogue(logical_ns, speed)?;
        self.driver.as_mut().unwrap().suspend_media();
        Ok(())
    }
    pub fn resume(&mut self, now_ns: u64) {
        self.driver.as_mut().unwrap().resume_media();
        self.clock_sample_requested = true;
        if let Some(start) = self.suspended_at.take() {
            self.suspended_ns = self
                .suspended_ns
                .saturating_add(now_ns.saturating_sub(start));
        }
    }

    fn needs_work(&self) -> bool {
        self.runnable
            || self.collecting
            || self.driver().cleanup_pending()
            || self.driver().activities_pending()
    }

    // These continuations advance once at the host boundary (maintenance before
    // VM execution or projection sync afterwards), rather than in step(). Waiting
    // for a retained/accepted drawing must not keep an empty VM clock turn alive.
    fn host_work_pending(&self) -> bool {
        self.host_work_source().is_some()
    }

    fn host_work_source(&self) -> Option<WakeSource> {
        let driver = self.driver();
        if driver.adapter().capture_results_pending() {
            Some(WakeSource::Capture)
        } else if driver.adapter().asset_reads_need_work() {
            Some(WakeSource::AssetRead)
        } else {
            driver
                .transitions_pending()
                .then_some(WakeSource::Transition)
        }
    }

    fn short_poll(&self) -> Option<WakeSource> {
        if self.capture.is_some() {
            return Some(WakeSource::Capture);
        }
        let adapter = self.driver().adapter();
        let queued = adapter.has_save_requests();
        if adapter.save_results_pending()
            || self
                .saves
                .as_ref()
                .map_or(queued, |saves| saves.needs_local_progress(queued))
        {
            Some(WakeSource::Save)
        } else if self.starting.is_some() || self.retiring.is_some() || self.needs_work() {
            Some(WakeSource::Maintenance)
        } else {
            self.host_work_source()
        }
    }

    fn media_interval(&self) -> Option<(std::time::Duration, WakeSource)> {
        let adapter = self.driver().adapter();
        let media = adapter
            .media_poll_after()
            .map(|time| (time, WakeSource::Media));
        let locale = adapter.localization_pending().then_some((
            std::time::Duration::from_millis(10),
            WakeSource::Localization,
        ));
        media
            .into_iter()
            .chain(locale)
            .min_by_key(|(time, _)| *time)
    }

    fn time_interval(&self) -> std::time::Duration {
        self.frame_time_interval(FrameProduction::Ready)
            .map_or(std::time::Duration::MAX, |(time, _)| time)
    }

    fn frame_time_interval(
        &self,
        production: FrameProduction,
    ) -> Option<(std::time::Duration, WakeSource)> {
        let driver = self.driver();
        let activity = if production == FrameProduction::Ready {
            driver.activities_poll_after()
        } else {
            driver.activities_deadline_after()
        };
        let dialogue = (production == FrameProduction::Ready || driver.ui().dialogue_needs_time())
            .then(|| {
                (
                    driver
                        .ui()
                        .dialogue_interval(driver.adapter().game_settings().text_speed),
                    WakeSource::Dialogue,
                )
            });
        dialogue
            .into_iter()
            .chain(activity.map(|time| (time, WakeSource::Activity)))
            .min_by_key(|(time, _)| *time)
    }

    /// Remaining delay at the latest story-time sample. Hosts should schedule
    /// [`Self::wake_deadline`] so execution and recording time do not rearm timers.
    pub fn tick_interval(&self) -> std::time::Duration {
        if self.short_poll().is_some() {
            return std::time::Duration::from_millis(1);
        }
        let interval = self.time_interval();
        self.media_interval()
            .map_or(interval, |(media, _)| media.min(interval))
    }

    /// Next absolute host-clock wake, or `None` while idle or suspended.
    /// Ready VM, GC and sampled activity continuations resume immediately. Story
    /// timers stay anchored to the latest logical-time sample; external work
    /// retains its maintenance polling interval.
    pub fn wake_deadline(
        &self,
        now: reel_core::clock::MonoTime,
    ) -> Option<reel_core::clock::MonoTime> {
        self.frame_wake_deadline(now, FrameProduction::Ready)
            .map(|(deadline, _)| deadline)
    }

    /// Share the story's next continuous animation sample with native widgets.
    pub(crate) fn animation_deadline(&self) -> Option<reel_core::clock::MonoTime> {
        if !self.driver().continuous_time_pending() {
            return None;
        }
        Some(self.sampled_deadline(self.driver().adapter().animation_sample_after()))
    }

    fn sampled_deadline(&self, delay: std::time::Duration) -> reel_core::clock::MonoTime {
        let sample = self
            .logical_ns
            .saturating_add(self.suspended_ns)
            .saturating_sub(self.time_offset_ns);
        reel_core::clock::MonoTime(
            sample.saturating_add(u64::try_from(delay.as_nanos()).unwrap_or(u64::MAX)),
        )
    }

    pub(crate) fn frame_wake_deadline(
        &self,
        now: reel_core::clock::MonoTime,
        production: FrameProduction,
    ) -> Option<(reel_core::clock::MonoTime, WakeSource)> {
        use reel_core::clock::MonoTime;
        let after = |base: u64, interval: std::time::Duration| {
            base.saturating_add(u64::try_from(interval.as_nanos()).unwrap_or(u64::MAX))
        };
        let short_deadline = |source| {
            (
                MonoTime(after(now.0, std::time::Duration::from_millis(1))),
                source,
            )
        };
        if self.closing {
            return (self.retiring.is_some() || self.driver().cleanup_pending())
                .then(|| short_deadline(WakeSource::Maintenance));
        }
        if !self.needs_tick() {
            return None;
        }
        if self.suspended_at.is_none()
            && self.retiring.is_none()
            && let Some(saves) = &self.saves
            && let (Some(restore), Some(candidate)) = (&saves.restore, &saves.candidate)
            && restore.ready(candidate.driver.adapter())
        {
            return Some((now, WakeSource::Ready));
        }
        if self.starting.is_none()
            && self.capture.is_none()
            && self.saves.as_ref().is_none_or(|s| !s.busy())
            && self.suspended_at.is_none()
            && !self.driver().cleanup_pending()
            && (self.runnable || self.collecting || self.driver().activities_pending())
        {
            return Some((now, WakeSource::Ready));
        }
        if let Some(source) = self.short_poll() {
            return Some(short_deadline(source));
        }
        let story = self
            .frame_time_interval(production)
            .map(|(interval, source)| (self.sampled_deadline(interval).0, source));
        let (deadline, source) = story
            .into_iter()
            .chain(
                self.media_interval()
                    .map(|(interval, source)| (after(now.0, interval), source)),
            )
            .min_by_key(|(time, _)| *time)?;
        (deadline != u64::MAX).then_some((MonoTime(deadline.max(now.0)), source))
    }

    /// Resume ready callbacks and completed waits after host input or a resource
    /// wake, requesting a fresh time sample before their next script segment.
    /// A stage with event handlers sleeps until a callback or wait is ready.
    pub fn wake_input(&mut self) {
        if self.wake_ready() {
            self.clock_sample_requested = true;
        }
    }

    pub(crate) fn wake_ready(&mut self) -> bool {
        if self.driver().state() == StoryState::Running
            && (self.driver().has_runnable_tasks() || self.driver().adapter().asset_reads_pending())
        {
            self.runnable = true;
            return true;
        }
        false
    }

    pub fn close(&mut self) -> Result<(), Error> {
        self.interrupt_capture()?;
        self.closing = true;
        self.starting = None;
        self.runnable = false;
        self.collecting = false;
        self.driver.as_mut().unwrap().cancel()
    }

    pub fn close_complete(&self) -> bool {
        self.closing
            && self.retiring.is_none()
            && !self.driver().cleanup_pending()
            && self.saves.as_ref().is_none_or(|s| !s.busy())
    }

    /// Run bounded VM/GC slices until the window deadline or an idle wait. Native
    /// continuations share that deadline, so they do not each cost a window frame.
    /// Without a deadline, run exactly one slice for manually scheduled hosts.
    pub fn tick(&mut self, budget: SliceBudget, mut now: impl FnMut() -> u64) -> Result<(), Error> {
        self.tick_for_frame(budget, FrameProduction::Ready, &mut now)
    }

    pub(crate) fn tick_for_frame(
        &mut self,
        budget: SliceBudget,
        production: FrameProduction,
        mut now: impl FnMut() -> u64,
    ) -> Result<(), Error> {
        if !self.needs_tick() {
            return Ok(());
        }
        let now_ns = now();
        #[cfg(feature = "profiling")]
        if self.trace_progress {
            self.profile_progress();
        }
        if let Some(retiring) = &mut self.retiring {
            retiring.cleanup_step(256, budget, || now_ns)?;
            if !retiring.cleanup_pending() {
                self.retiring = None;
            }
        }
        if self.capture.is_none()
            && let Some(start) = self.capture_started.take()
        {
            self.suspended_ns += now_ns.saturating_sub(start);
            self.clock_sample_requested = true;
        }
        let maintenance =
            reel_core::profile::Scope::new(reel_core::profile::Phase::SessionMaintenance);
        if !self.frame_capture_enabled && self.capture.is_none() {
            let adapter = self.driver.as_mut().unwrap().adapter_mut();
            if let Some(request) = adapter.take_capture_request()? {
                adapter.complete_capture_request(
                    request.id,
                    Err("frame capture is not installed by this host".into()),
                )?;
                self.runnable = true;
                self.clock_sample_requested = true;
            }
        }
        if !self.window_control_enabled && self.capture.is_none() {
            let adapter = self.driver.as_mut().unwrap().adapter_mut();
            if let Some(request) = adapter.take_window_request(true)? {
                adapter.complete_window_request(
                    request.id,
                    Err("window control is not installed by this host".into()),
                )?;
                self.runnable = true;
                self.clock_sample_requested = true;
            }
        }
        let save_pending = {
            let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::SessionSaves);
            self.maintain_saves(now_ns, budget, &mut now)?
        };
        if save_pending {
            return Ok(());
        }
        if self.starting.is_some() {
            self.start_session(now_ns)?;
            return Ok(());
        }
        if self.suspended_at.is_some() && !self.closing {
            return Ok(());
        }
        if self.driver().adapter().capture_results_pending() {
            self.driver
                .as_mut()
                .unwrap()
                .adapter_mut()
                .maintain_capture_results(64)?;
            self.runnable = true;
            self.clock_sample_requested = true;
        }
        let media_changed = {
            let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::SessionMedia);
            self.driver.as_mut().unwrap().maintain_media()?
        };
        let assets_changed = {
            let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::SessionAssets);
            self.driver.as_mut().unwrap().maintain_localization()?
                | self
                    .driver
                    .as_mut()
                    .unwrap()
                    .adapter_mut()
                    .maintain_asset_reads(64)?
        };
        if media_changed | assets_changed
            || (self.driver().adapter().task().is_none()
                && !self.driver().adapter().has_live_work()
                && self.driver().state() == StoryState::Running)
        {
            self.runnable = true;
            self.clock_sample_requested = true;
        }
        drop(maintenance);
        if !self.closing && self.needs_tick() && !self.clock_turn_pending {
            let sample = now();
            let timed =
                self.driver().continuous_time_pending() || self.driver().ui().dialogue_needs_time();
            let due = self
                .frame_time_interval(production)
                .is_some_and(|(interval, _)| {
                    self.logical_time_at(sample)
                        >= self
                            .logical_ns
                            .saturating_add(u64::try_from(interval.as_nanos()).unwrap_or(u64::MAX))
                });
            // VM/GC continuations preserve the current producer sample until
            // its existing deadline. External wakes and idle starts sample
            // immediately, including when no producer previously had a deadline.
            if self.clock_sample_requested || !timed || due {
                self.advance_clock(sample)?;
            } else {
                #[cfg(feature = "profiling")]
                if production != FrameProduction::Ready && !self.frame_sample_deferred {
                    let interval = self.time_interval();
                    if self.logical_time_at(sample)
                        >= self
                            .logical_ns
                            .saturating_add(u64::try_from(interval.as_nanos()).unwrap_or(u64::MAX))
                    {
                        let index = usize::from(production == FrameProduction::CandidateRetained);
                        self.deferred_frame_samples[index] += 1;
                        self.frame_sample_deferred = true;
                    }
                }
            }
        }
        loop {
            if budget.deadline_ns.is_some_and(|deadline| now() >= deadline) {
                return Ok(());
            }
            let publication_ready = self.driver().adapter().stage_ready();
            #[cfg(feature = "profiling")]
            if self.stage_profile.is_none() && (!publication_ready || self.runnable) {
                self.stage_profile = Some((
                    std::time::Instant::now(),
                    self.driver().ui().session().identity(),
                ));
            }
            self.step(budget, &mut now)?;
            let stage_ready = self.driver().adapter().stage_ready();
            #[cfg(feature = "profiling")]
            if stage_ready {
                self.finish_stage_profile();
            }
            if self.driver().adapter().virtual_feedback_boundary() {
                return Ok(());
            }
            if !self.needs_work() {
                // External work may still block presentation. Release a settled
                // producer sample so independent clocks keep running, while an
                // incomplete VM/reactive batch keeps its original time sample.
                if stage_ready {
                    self.clock_turn_pending = false;
                    #[cfg(feature = "profiling")]
                    self.finish_clock_profile();
                }
                return Ok(());
            }
            if !self.closing && !publication_ready && stage_ready {
                // Publish this complete batch before another script segment can
                // invalidate it. Its clock turn still owes ready script work.
                return Ok(());
            }
            if self.starting.is_some() || budget.deadline_ns.is_none() {
                return Ok(());
            }
        }
    }

    fn advance_clock(&mut self, now_ns: u64) -> Result<(), Error> {
        // Keep one clock batch across host deadlines until its observers settle
        // and a script instruction completes. Then sample current time again.
        self.clock_turn_pending = true;
        self.clock_sample_requested = false;
        #[cfg(feature = "profiling")]
        {
            self.frame_sample_deferred = false;
        }
        #[cfg(feature = "profiling")]
        {
            self.clock_profile = Some(ClockProfile {
                started: std::time::Instant::now(),
                identity: self.driver().ui().session().identity(),
                stats: self.driver().adapter().vm().stats(),
            });
        }
        self.logical_ns = self.logical_time_at(now_ns);
        let speed = self.driver().adapter().game_settings().text_speed;
        let reading_changed = self
            .driver
            .as_mut()
            .unwrap()
            .ui_mut()
            .advance_dialogue(self.logical_ns, speed)?;
        if reading_changed && self.driver().has_runnable_tasks() {
            self.runnable = true;
        }
        let progress = self
            .driver
            .as_mut()
            .unwrap()
            .advance_time(self.logical_ns as f64 / 1_000_000_000., 64)?;
        if progress.woke
            || (progress.work != 0
                && self.driver().adapter().task().is_none()
                && !self.driver().adapter().has_live_work())
        {
            self.runnable = true;
        }
        Ok(())
    }

    /// Alternate VM and incremental GC work. Resource pressure completes a full
    /// collection before retrying; persistent hard-capacity failure ends the run.
    fn step(&mut self, budget: SliceBudget, now: impl FnMut() -> u64) -> Result<(), Error> {
        if self.driver().cleanup_pending() {
            self.driver
                .as_mut()
                .unwrap()
                .cleanup_step(256, budget, now)?;
            return Ok(());
        }
        if self.driver().activities_pending() {
            if self
                .driver
                .as_mut()
                .unwrap()
                .advance_time(self.logical_ns as f64 / 1_000_000_000., 64)?
                .woke
            {
                self.runnable = true;
            }
            return Ok(());
        }
        if self.collecting
            && (self.gc_turn
                || self.retry_after_collection
                || !self.runnable
                || self.driver().adapter().vm().heap().stats().pending_bytes != 0)
        {
            if self
                .driver
                .as_mut()
                .unwrap()
                .gc_step(GcBudget::default())?
                .cycle_complete
            {
                self.collecting = false;
                if self.retry_after_collection {
                    self.runnable = true;
                    self.retry_after_collection = false;
                }
                self.start_collection_if_due()?;
            }
            self.gc_turn = false;
            return Ok(());
        }
        if !self.runnable {
            return Ok(());
        }
        let settled = self.driver().adapter().stage_ready();
        let progress = self.driver.as_mut().unwrap().tick(budget, 256, now)?;
        if settled
            && self.driver().adapter().ordinary_step_executed()
            && !matches!(
                &progress,
                StoryProgress::Decoding { .. } | StoryProgress::NativeBudgetYield { .. }
            )
        {
            self.clock_turn_pending = false;
            #[cfg(feature = "profiling")]
            self.finish_clock_profile();
        }
        match progress {
            StoryProgress::StartRequested(entry) => {
                self.starting = Some(entry);
                self.runnable = false;
                self.collecting = false;
                return Ok(());
            }
            StoryProgress::ExitRequested => {
                self.close()?;
                return Ok(());
            }
            StoryProgress::Interaction(_)
            | StoryProgress::Vm(RunOutcome::Waiting(_))
            | StoryProgress::Finished
            | StoryProgress::Cancelled
            | StoryProgress::Idle => self.runnable = self.driver().has_runnable_tasks(),
            StoryProgress::HostFailed(_) => {
                self.runnable = false;
                let failure = self.driver().host_failure().expect("host failure recorded");
                return Err(format!("story host {:?}: {}", failure.stage, failure.error).into());
            }
            StoryProgress::Faulted(_) => {
                self.runnable = false;
                let fault = self
                    .driver()
                    .fault()?
                    .expect("fault delivery remains rooted");
                let location = self.location_text(fault.location);
                let value = self.driver().adapter().format_fault_value(fault)?;
                return Err(format!("{location}: story fault {:?}: {value}", fault.kind).into());
            }
            StoryProgress::Vm(RunOutcome::ResourceBlocked(blocked)) => {
                self.runnable = false;
                if self.retried_collection {
                    let vm = self.driver().adapter().vm();
                    let location = vm
                        .task_location(blocked.task)?
                        .map(|location| self.location_text(location))
                        .unwrap_or_else(|| "story".into());
                    return Err(format!(
                        "{location}: story resource {:?}: used {}, requires {} after garbage collection",
                        blocked.resource, blocked.current, blocked.required
                    ).into());
                } else {
                    if !self.collecting {
                        self.driver.as_mut().unwrap().begin_collection()?;
                        self.collecting = true;
                    }
                    self.retried_collection = true;
                    self.retry_after_collection = true;
                }
                return Ok(());
            }
            _ => self.retried_collection = false,
        }
        if self.driver().state() == StoryState::Running {
            self.start_collection_if_due()?;
            self.gc_turn = true;
        }
        Ok(())
    }

    fn start_collection_if_due(&mut self) -> Result<(), Error> {
        if !self.collecting && self.driver().adapter().vm().heap().collection_due() {
            self.driver.as_mut().unwrap().begin_collection()?;
            self.collecting = true;
        }
        Ok(())
    }

    #[cfg(feature = "profiling")]
    fn profile_progress(&mut self) {
        let now = std::time::Instant::now();
        if self.progress_profile.as_ref().is_some_and(|profile| {
            now.duration_since(profile.started) < std::time::Duration::from_secs(1)
        }) {
            return;
        }
        let identity = self.driver().ui().session().identity();
        let stats = self.driver().adapter().vm().stats();
        if let Some(before) = self
            .progress_profile
            .take()
            .filter(|before| before.identity == identity)
        {
            let location = self
                .driver()
                .adapter()
                .vm()
                .task_id()
                .and_then(|task| {
                    self.driver()
                        .adapter()
                        .vm()
                        .task_location(task)
                        .ok()
                        .flatten()
                })
                .map(|location| self.location_text(location));
            profile_output::log(format_args!(
                "[reel-runtime] progress logical_ns={} ready={} derived_pending={} runnable={} native_entries={} native_resumes={} binding_hits={} binding_misses={} vm_slices={} collections={} gc_units={} chunk_allocations={} live_objects={} pending_objects={} heap_bytes={} stage_batches={} max_stage_batch_ms={:.3} frame_deferred_projection={} frame_deferred_candidate={} location={location:?}",
                self.logical_ns,
                self.driver().adapter().stage_ready(),
                self.driver().adapter().vm().heap().derived_pending(),
                self.runnable,
                stats.native_entries - before.stats.native_entries,
                stats.native_resumes - before.stats.native_resumes,
                stats.native_binding_hits - before.stats.native_binding_hits,
                stats.native_binding_misses - before.stats.native_binding_misses,
                stats.slices - before.stats.slices,
                stats.heap.collections - before.stats.heap.collections,
                stats.heap.gc_units - before.stats.heap.gc_units,
                stats.heap.chunk_allocations - before.stats.heap.chunk_allocations,
                stats.heap.live_objects,
                stats.heap.pending_objects,
                stats.heap.charged_bytes,
                self.stage_batches,
                self.stage_batch_max_ns as f64 / 1_000_000.,
                self.deferred_frame_samples[0],
                self.deferred_frame_samples[1]
            ));
        }
        self.stage_batches = 0;
        self.stage_batch_max_ns = 0;
        self.deferred_frame_samples = [0; 2];
        self.progress_profile = Some(ClockProfile {
            started: now,
            identity,
            stats,
        });
    }

    #[cfg(feature = "profiling")]
    fn finish_stage_profile(&mut self) {
        let Some((started, identity)) = self.stage_profile.take() else {
            return;
        };
        if identity != self.driver().ui().session().identity() {
            return;
        }
        let elapsed = started.elapsed();
        self.stage_batches += 1;
        self.stage_batch_max_ns = self
            .stage_batch_max_ns
            .max(u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX));
        if elapsed >= std::time::Duration::from_millis(50) {
            profile_output::log(format_args!(
                "[reel-runtime] stage-batch wall_ms={:.3} logical_ns={} native_entries={} vm_slices={}",
                elapsed.as_secs_f64() * 1000.,
                self.logical_ns,
                self.driver().adapter().vm().stats().native_entries,
                self.driver().adapter().vm().stats().slices,
            ));
        }
    }

    #[cfg(feature = "profiling")]
    fn finish_clock_profile(&mut self) {
        let Some(profile) = self.clock_profile.take() else {
            return;
        };
        let elapsed = profile.started.elapsed();
        if elapsed < std::time::Duration::from_millis(50)
            || profile.identity != self.driver().ui().session().identity()
        {
            return;
        }
        let stats = self.driver().adapter().vm().stats();
        profile_output::log(format_args!(
            "[reel-runtime] clock logical_ns={} wall_ms={:.3} native_entries={} native_resumes={} vm_slices={} collections={} live_objects={} heap_bytes={}",
            self.logical_ns,
            elapsed.as_secs_f64() * 1000.,
            stats.native_entries - profile.stats.native_entries,
            stats.native_resumes - profile.stats.native_resumes,
            stats.slices - profile.stats.slices,
            stats.heap.collections - profile.stats.heap.collections,
            stats.heap.live_objects,
            stats.heap.charged_bytes
        ));
    }

    fn location_text(&self, location: aside_vm::executor::Location) -> String {
        let package = self.driver().adapter().vm().program().package();
        if let Some(span) = location.source {
            let source = &package.sources[span.file.index()];
            let before = &source.text[..span.start as usize];
            let line = before.bytes().filter(|byte| *byte == b'\n').count() + 1;
            let column = before.rsplit('\n').next().unwrap().chars().count() + 1;
            format!("{}:{line}:{column}", package.symbols[source.path.index()])
        } else {
            let id = location.code.function;
            let function = &package.functions[id.index()];
            let module = &package.modules[function.module.index()];
            format!(
                "{}::{} [function {}, pc {}]",
                package.symbols[module.path.index()],
                package.symbols[function.name.index()],
                id.0,
                location.pc.0
            )
        }
    }
}

#[cfg(test)]
mod tests;
