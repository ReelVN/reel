//! Event-loop scheduling for the existing Aside session driver, without native handles.
use crate::aside_session::{AsideSessionUi, StoryProgress, StoryState};
use reel_core::clock::MonoTime;
use reel_engine::aside::{CollectionRetry, RunOutcome, SliceBudget, source::StoryFunction};
use std::time::Duration;
mod clock;
#[cfg(test)]
mod clock_sampling;
#[cfg(feature = "profiling")]
mod profile_output;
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

/// One sample is in use until its observers settle and script can run.
struct ClockBatch {
    #[cfg(feature = "profiling")]
    profile: ClockProfile,
}

/// Backend-independent VM, activity and GC scheduler. Hosts supply monotonic
/// time and call `wake_input` after submitting input to the session driver.
pub struct StoryRuntime {
    driver: Box<AsideSessionUi>,
    last_epoch: reel_engine::Epoch,
    storage: Option<crate::saves::SaveService>,
    jump_request: Option<(reel_engine::aside::saves::SaveRequestId, u64)>,
    media_factory: Option<Box<dyn Fn() -> Box<dyn reel_engine::media::MediaBackend>>>,
    frame_capture_enabled: bool,
    window_control_enabled: bool,
    retiring: Option<Box<AsideSessionUi>>,
    script: Script,
    gc_turn: Option<CollectionTurn>,
    clock: clock::StoryClock,
    clock_batch: Option<ClockBatch>,
    #[cfg(feature = "profiling")]
    deferred_frame_samples: [u64; 2],
    #[cfg(feature = "profiling")]
    frame_sample_deferred: bool,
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
}

/// Only the active script can be woken. A replacement or exit request
/// commits the outgoing script to drain, even if input or a service wakes it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Script {
    Ready,
    Parked,
    Starting(StoryFunction),
    Closing,
}

impl Script {
    fn active(self) -> bool {
        matches!(self, Self::Ready | Self::Parked)
    }

    fn wake(&mut self) -> bool {
        if *self != Self::Parked {
            return false;
        }
        *self = Self::Ready;
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CollectionTurn {
    Collector,
    Script,
    // Even a new input wake must wait for this cycle to finish.
    BeforeRetry,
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

const SHORT_POLL: Duration = Duration::from_millis(1);

/// A local continuation, an externally driven wait, or a running story whose
/// next deadline belongs to its clocks.
enum SessionTurn {
    Idle,
    Waiting,
    Local(WakeSource),
    Running { host_pending: bool },
}

impl StoryRuntime {
    /// Build a story with one ordered storage service shared across its sessions.
    /// With no service installed, script storage requests receive a failure.
    pub fn new(driver: AsideSessionUi, storage: Option<crate::saves::SaveService>) -> Self {
        Self {
            last_epoch: driver.ui().session().identity().epoch,
            driver: Box::new(driver),
            storage,
            jump_request: None,
            media_factory: None,
            frame_capture_enabled: false,
            window_control_enabled: false,
            retiring: None,
            script: Script::Ready,
            gc_turn: None,
            clock: clock::StoryClock::new(),
            clock_batch: None,
            #[cfg(feature = "profiling")]
            deferred_frame_samples: [0; 2],
            #[cfg(feature = "profiling")]
            frame_sample_deferred: false,
            #[cfg(feature = "profiling")]
            progress_profile: None,
            #[cfg(feature = "profiling")]
            trace_progress: cfg!(target_os = "vita") || crate::player::diagnostic_trace(),
            #[cfg(feature = "profiling")]
            stage_profile: None,
            #[cfg(feature = "profiling")]
            stage_batches: 0,
            #[cfg(feature = "profiling")]
            stage_batch_max_ns: 0,
        }
    }

    /// Install one media backend per game. Chapter jumps share the open device.
    pub fn with_media_for_all_sessions(
        mut self,
        factory: impl Fn() -> Box<dyn reel_engine::media::MediaBackend> + 'static,
    ) -> Result<Self, Error> {
        self.driver.adapter_mut().set_media(factory())?;
        self.media_factory = Some(Box::new(factory));
        Ok(self)
    }

    /// Inspect the current driver.
    pub fn driver(&self) -> &AsideSessionUi {
        &self.driver
    }

    /// While a chapter replays, keep ordinary input and servicing parked.
    pub fn driver_mut(&mut self) -> Option<&mut AsideSessionUi> {
        (!self.driver.adapter().jumping() || self.driver.adapter().jump_ready())
            .then_some(&mut self.driver)
    }

    pub(crate) fn host_driver(&mut self) -> &mut AsideSessionUi {
        &mut self.driver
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
        let accepted_time = self.clock.at(accepted_host_ns) as f64 / 1_000_000_000.;
        let Some(driver) = self.driver_mut() else {
            return Ok(());
        };
        let wait_revision = driver.adapter().vm().wait_revision();
        driver.presented_frame(bridge, receipt, frame, accepted_time)?;
        if self.wake_ready() || wait_revision != self.driver().adapter().vm().wait_revision() {
            self.clock.request_sample();
        }
        self.finish_jump(accepted_host_ns);
        Ok(())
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
    /// Whether a host turn can advance this session or its outstanding services.
    /// A submitted storage operation can keep the session alive without a timer.
    pub fn needs_tick(&self) -> bool {
        match self.next_turn() {
            SessionTurn::Idle => false,
            SessionTurn::Running {
                host_pending: false,
            } => {
                let driver = self.driver();
                driver.activities_need_time()
                    || driver.ui().dialogue_needs_time()
                    || driver.adapter().localization_pending()
                    || driver.adapter().media_poll_after().is_some()
            }
            _ => true,
        }
    }

    /// Suspend story time. Execution deadlines always remain on the unadjusted host clock.
    pub fn suspend(&mut self, now_ns: u64) -> Result<(), Error> {
        self.clock.suspend(now_ns);
        if self.driver().ui().session().reading().skipping() {
            self.script.wake();
        }
        self.driver
            .ui_mut()
            .session_mut()
            .set_skip_reading(false, false, false);
        let logical_ns = self.clock.at(now_ns);
        let speed = self.driver().adapter().game_settings().text_speed;
        self.driver.ui_mut().suspend_dialogue(logical_ns, speed)?;
        self.driver.suspend_media();
        Ok(())
    }
    pub fn resume(&mut self, now_ns: u64) {
        if let Some(driver) = self.driver_mut() {
            driver.resume_media();
        }
        self.clock.resume(now_ns);
    }

    fn ready_to_step(&self) -> bool {
        match self.script {
            Script::Ready => true,
            Script::Parked => self.gc_turn.is_some() || self.driver().activities_pending(),
            Script::Starting(_) | Script::Closing => false,
        }
    }

    // Only these continuations can advance inside the VM/GC slice loop.
    // Maintenance and projection run once at the host boundary.
    fn needs_work(&self) -> bool {
        self.ready_to_step() || self.driver().cleanup_pending()
    }

    fn next_turn(&self) -> SessionTurn {
        let storage_busy = self.storage_busy();
        let driver = self.driver();
        let retiring = self.retiring.is_some();
        if !self.script.active() {
            if retiring || (self.script == Script::Closing && driver.cleanup_pending()) {
                return SessionTurn::Local(WakeSource::Maintenance);
            }
            return if storage_busy {
                SessionTurn::Waiting
            } else if self.script == Script::Closing {
                SessionTurn::Idle
            } else {
                SessionTurn::Local(WakeSource::Maintenance)
            };
        }
        let adapter = driver.adapter();
        if self.clock.suspended() {
            if retiring {
                return SessionTurn::Local(WakeSource::Maintenance);
            }
            return if storage_busy {
                SessionTurn::Waiting
            } else {
                SessionTurn::Idle
            };
        }
        if self.jump_request.is_some() {
            return SessionTurn::Local(WakeSource::Ready);
        }
        let ready = self.ready_to_step();
        let cleanup = driver.cleanup_pending();
        if ready && !cleanup && !storage_busy {
            return SessionTurn::Local(WakeSource::Ready);
        }
        if adapter.save_results_pending() || (!storage_busy && adapter.has_save_requests()) {
            return SessionTurn::Local(WakeSource::Save);
        }
        if retiring || ready || cleanup {
            return SessionTurn::Local(WakeSource::Maintenance);
        }
        if adapter.capture_results_pending() {
            return SessionTurn::Local(WakeSource::Capture);
        }
        if adapter.asset_reads_need_work() {
            return SessionTurn::Local(WakeSource::AssetRead);
        }
        if driver.transitions_pending() {
            return SessionTurn::Local(WakeSource::Transition);
        }
        // The next maintenance turn rejects requests without a host service.
        // Installed services drive their own completions.
        let capture = adapter.has_capture_requests();
        let window = adapter.has_window_requests();
        if capture && !self.frame_capture_enabled {
            return SessionTurn::Local(WakeSource::Capture);
        }
        if window && !self.window_control_enabled {
            return SessionTurn::Local(WakeSource::Maintenance);
        }
        SessionTurn::Running {
            host_pending: storage_busy || capture || window,
        }
    }

    fn media_interval(&self) -> Option<(Duration, WakeSource)> {
        let adapter = self.driver().adapter();
        let media = adapter
            .media_poll_after()
            .map(|time| (time, WakeSource::Media));
        let locale = adapter
            .localization_pending()
            .then_some((Duration::from_millis(10), WakeSource::Localization));
        media
            .into_iter()
            .chain(locale)
            .min_by_key(|(time, _)| *time)
    }

    fn dialogue_interval(&self) -> Option<Duration> {
        let driver = self.driver();
        driver
            .ui()
            .dialogue_interval(driver.adapter().game_settings().text_speed)
    }

    fn activity_interval(&self, production: FrameProduction) -> Option<Duration> {
        let driver = self.driver();
        if !driver.activities_need_time() {
            return None;
        }
        match production {
            FrameProduction::Ready => driver.activities_poll_after(),
            FrameProduction::ProjectionQueued | FrameProduction::CandidateRetained => {
                driver.activities_deadline_after()
            }
        }
    }

    fn frame_time_interval(&self, production: FrameProduction) -> Option<(Duration, WakeSource)> {
        self.dialogue_interval()
            .map(|time| (time, WakeSource::Dialogue))
            .into_iter()
            .chain(
                self.activity_interval(production)
                    .map(|time| (time, WakeSource::Activity)),
            )
            .min_by_key(|(time, _)| *time)
    }

    // External wakes and idle starts take a fresh sample. A VM/GC continuation
    // keeps the previous sample until a running producer reaches its deadline.
    fn clock_sample_due(&self, now_ns: u64, production: FrameProduction) -> bool {
        if self.clock.sample_requested() {
            return true;
        }
        let dialogue = self.dialogue_interval();
        if dialogue.is_none() && !self.driver().continuous_time_pending() {
            return true;
        }
        dialogue.is_some_and(|delay| self.clock.due(now_ns, delay))
            || self
                .activity_interval(production)
                .is_some_and(|delay| self.clock.due(now_ns, delay))
    }

    /// Remaining delay at the latest story-time sample. Hosts should schedule
    /// [`Self::wake_deadline`] so execution and recording time do not rearm timers.
    pub fn tick_interval(&self) -> Duration {
        match self.next_turn() {
            SessionTurn::Idle | SessionTurn::Waiting => Duration::MAX,
            SessionTurn::Local(_) => SHORT_POLL,
            SessionTurn::Running { .. } => self
                .frame_time_interval(FrameProduction::Ready)
                .into_iter()
                .chain(self.media_interval())
                .map(|(interval, _)| interval)
                .min()
                .unwrap_or(Duration::MAX),
        }
    }

    /// Next absolute host-clock wake, or `None` while idle or suspended.
    /// Ready VM, GC and sampled activity continuations resume immediately. Story
    /// timers stay anchored to the latest logical-time sample; external work
    /// retains its maintenance polling interval.
    pub fn wake_deadline(&self, now: MonoTime) -> Option<MonoTime> {
        self.frame_wake_deadline(now, FrameProduction::Ready)
            .map(|(deadline, _)| deadline)
    }

    /// Share the story's next continuous animation sample with native widgets.
    pub(crate) fn animation_deadline(&self) -> Option<MonoTime> {
        if !self.driver().continuous_time_pending() {
            return None;
        }
        Some(
            self.clock
                .deadline(self.driver().adapter().animation_sample_after()),
        )
    }

    pub(crate) fn frame_wake_deadline(
        &self,
        now: MonoTime,
        production: FrameProduction,
    ) -> Option<(MonoTime, WakeSource)> {
        let source = match self.next_turn() {
            SessionTurn::Idle | SessionTurn::Waiting => return None,
            SessionTurn::Local(source) => Some(source),
            SessionTurn::Running { .. } => None,
        };
        if let Some(source) = source {
            let deadline = if source == WakeSource::Ready {
                now
            } else {
                MonoTime(clock::after(now.0, SHORT_POLL))
            };
            return Some((deadline, source));
        }
        let story = self
            .frame_time_interval(production)
            .map(|(interval, source)| (self.clock.deadline(interval).0, source));
        let (deadline, source) = story
            .into_iter()
            .chain(
                self.media_interval()
                    .map(|(interval, source)| (clock::after(now.0, interval), source)),
            )
            .min_by_key(|(time, _)| *time)?;
        (deadline != u64::MAX).then_some((MonoTime(deadline.max(now.0)), source))
    }

    /// Resume ready callbacks and completed waits after host input or a resource
    /// wake, requesting a fresh time sample before their next script segment.
    /// A stage with event handlers sleeps until a callback or wait is ready.
    pub fn wake_input(&mut self) {
        let driver = self.driver();
        if driver.has_runnable_tasks()
            || (driver.state() == StoryState::Running && driver.adapter().asset_reads_pending())
        {
            self.external_progress();
        }
    }

    fn external_progress(&mut self) {
        if self.script.active() {
            self.script = Script::Ready;
            self.clock.request_sample();
        }
    }

    // Rechecking after projection or presentation is not a worker notification.
    pub(crate) fn wake_ready(&mut self) -> bool {
        self.driver().has_runnable_tasks() && self.script.wake()
    }

    pub fn close(&mut self) -> Result<(), Error> {
        self.jump_request = None;
        self.script = Script::Closing;
        self.gc_turn = None;
        self.clock_batch = None;
        self.driver.cancel()
    }

    pub fn close_complete(&self) -> bool {
        self.script == Script::Closing && matches!(self.next_turn(), SessionTurn::Idle)
    }

    /// Run bounded VM/GC slices until the window deadline or an idle wait. Native
    /// continuations share that deadline, so they do not each cost a window frame.
    /// Without a deadline, run exactly one slice for manually scheduled hosts.
    pub fn tick(&mut self, budget: SliceBudget, now: impl FnMut() -> u64) -> Result<(), Error> {
        self.driver.ui().assets().run_turn(|| {
            if !self.needs_tick() {
                return Ok(());
            }
            self.tick_for_frame(budget, FrameProduction::Ready, now)
        })
    }

    // The host checks needs_tick once after shared asset maintenance. An
    // image-only turn runs projection without opening a new story clock turn.
    pub(crate) fn tick_for_frame(
        &mut self,
        budget: SliceBudget,
        production: FrameProduction,
        mut now: impl FnMut() -> u64,
    ) -> Result<(), Error> {
        let now_ns = now();
        #[cfg(feature = "profiling")]
        if self.trace_progress {
            self.profile_progress();
        }
        if let Some(retiring) = &mut self.retiring {
            if !matches!(
                retiring.state(),
                StoryState::Cancelled | StoryState::Finished
            ) {
                retiring.cancel()?;
            }
            retiring.cleanup_step(256, budget, &mut now)?;
            if !retiring.cleanup_pending() {
                self.retiring = None;
            }
        }
        let maintenance =
            reel_core::profile::Scope::new(reel_core::profile::Phase::SessionMaintenance);
        self.reject_uninstalled_requests()?;
        let save_turn = {
            let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::SessionSaves);
            self.maintain_saves(now_ns, budget, &mut now)?
        };
        if save_turn {
            return Ok(());
        }
        match self.script {
            Script::Starting(entry) => return self.start_session(entry, now_ns),
            // Revoke already closed the live services. cleanup_step drives
            // the remaining media releases and VM cleanup in the slice loop.
            Script::Closing => {}
            _ if self.clock.suspended() => return Ok(()),
            _ => self.maintain_live_services()?,
        }
        drop(maintenance);
        if self.script.active() && self.clock_batch.is_none() && self.needs_tick() {
            let sample = now();
            // Service work can exhaust the window. Keep the requested sample
            // for the turn that actually begins the next clock batch.
            if budget
                .deadline_ns
                .is_some_and(|deadline| sample >= deadline)
            {
                return Ok(());
            }
            if self.clock_sample_due(sample, production) {
                self.advance_clock(sample)?;
            } else {
                #[cfg(feature = "profiling")]
                if production != FrameProduction::Ready
                    && !self.frame_sample_deferred
                    && self
                        .activity_interval(FrameProduction::Ready)
                        .is_some_and(|delay| self.clock.due(sample, delay))
                {
                    let index = usize::from(production == FrameProduction::CandidateRetained);
                    self.deferred_frame_samples[index] += 1;
                    self.frame_sample_deferred = true;
                }
            }
        }
        loop {
            if budget.deadline_ns.is_some_and(|deadline| now() >= deadline) {
                return Ok(());
            }
            let publication_ready = self.driver().adapter().stage_ready();
            #[cfg(feature = "profiling")]
            if self.stage_profile.is_none() && (!publication_ready || self.script == Script::Ready)
            {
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
                    self.finish_clock_batch();
                }
                return Ok(());
            }
            if self.script.active() && !publication_ready && stage_ready {
                // Publish this complete batch before another script segment can
                // invalidate it. Its clock turn still owes ready script work.
                return Ok(());
            }
            if matches!(self.script, Script::Starting(_)) || budget.deadline_ns.is_none() {
                return Ok(());
            }
        }
    }

    fn reject_uninstalled_requests(&mut self) -> Result<(), Error> {
        if !self.script.active() || self.jump_request.is_some() {
            return Ok(());
        }
        if !self.frame_capture_enabled
            && let Some(request) = self.driver.adapter_mut().take_capture_request()?
        {
            self.driver.adapter_mut().complete_capture_request(
                request.id,
                Err("frame capture is not installed by this host".into()),
            )?;
            self.external_progress();
        }
        if !self.window_control_enabled
            && let Some(request) = self.driver.adapter_mut().take_window_request(true)?
        {
            self.driver.adapter_mut().complete_window_request(
                request.id,
                Err("window control is not installed by this host".into()),
            )?;
            self.external_progress();
        }
        Ok(())
    }

    fn maintain_live_services(&mut self) -> Result<(), Error> {
        if self.driver().adapter().capture_results_pending() {
            self.driver.adapter_mut().maintain_capture_results(64)?;
            self.external_progress();
        }
        let media_changed = {
            let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::SessionMedia);
            self.driver.maintain_media()?
        };
        let assets_changed = {
            let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::SessionAssets);
            self.driver.adapter_mut().maintain_localization()?
                | self.driver.adapter_mut().maintain_asset_reads(64)?
        };
        if media_changed | assets_changed
            || (self.driver().adapter().task().is_none()
                && !self.driver().adapter().has_live_work()
                && self.driver().state() == StoryState::Running)
        {
            self.external_progress();
        }
        Ok(())
    }

    fn advance_clock(&mut self, now_ns: u64) -> Result<(), Error> {
        // Keep one clock batch across host deadlines until its observers settle
        // and a script instruction completes. Then sample current time again.
        debug_assert!(self.clock_batch.is_none());
        #[cfg(feature = "profiling")]
        {
            self.frame_sample_deferred = false;
        }
        self.clock_batch = Some(ClockBatch {
            #[cfg(feature = "profiling")]
            profile: ClockProfile {
                started: std::time::Instant::now(),
                identity: self.driver().ui().session().identity(),
                stats: self.driver().adapter().vm().stats(),
            },
        });
        let logical_ns = self.clock.sample(now_ns);
        let speed = self.driver().adapter().game_settings().text_speed;
        let reading_changed = self.driver.ui_mut().advance_dialogue(logical_ns, speed)?;
        if reading_changed {
            self.wake_ready();
        }
        let progress = self
            .driver
            .advance_time(logical_ns as f64 / 1_000_000_000., 64)?;
        if progress.woke
            || (progress.work != 0
                && self.driver().adapter().task().is_none()
                && !self.driver().adapter().has_live_work())
        {
            self.script.wake();
        }
        Ok(())
    }

    fn finish_clock_batch(&mut self) {
        #[cfg(feature = "profiling")]
        if let Some(batch) = &self.clock_batch {
            self.finish_clock_profile(&batch.profile);
        }
        self.clock_batch = None;
    }

    /// Alternate VM and incremental GC work. Resource pressure completes a full
    /// collection before retrying; persistent hard-capacity failure ends the run.
    fn step(&mut self, budget: SliceBudget, now: impl FnMut() -> u64) -> Result<(), Error> {
        if self.driver().cleanup_pending() {
            self.driver.cleanup_step(256, budget, now)?;
            return Ok(());
        }
        if !self.script.active() {
            return Ok(());
        }
        if self.driver().activities_pending() {
            if self
                .driver
                .advance_time(self.clock.sampled_ns() as f64 / 1_000_000_000., 64)?
                .woke
            {
                self.script.wake();
            }
            return Ok(());
        }
        if self.collection_due_this_turn() {
            return self.advance_collection();
        }
        if self.script != Script::Ready {
            return Ok(());
        }
        let settled = self.driver().adapter().stage_ready();
        let progress = self.driver.tick(budget, 256, now)?;
        if settled
            && self.driver().adapter().ordinary_step_executed()
            && !matches!(
                &progress,
                StoryProgress::Decoding { .. } | StoryProgress::NativeBudgetYield { .. }
            )
        {
            self.finish_clock_batch();
        }
        match progress {
            StoryProgress::StartRequested(entry) => {
                self.script = Script::Starting(entry);
                self.gc_turn = None;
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
            | StoryProgress::Idle => {
                self.script = Script::Parked;
                self.wake_ready();
            }
            StoryProgress::HostFailed(_) => {
                self.script = Script::Parked;
                let failure = self.driver().host_failure().expect("host failure recorded");
                return Err(format!("story host {:?}: {}", failure.stage, failure.error).into());
            }
            StoryProgress::Faulted(_) => {
                self.script = Script::Parked;
                let fault = self
                    .driver()
                    .fault()?
                    .expect("fault delivery remains rooted");
                let location = self.location_text(fault.location);
                let value = self.driver().adapter().format_fault_value(fault)?;
                return Err(format!("{location}: story fault {:?}: {value}", fault.kind).into());
            }
            StoryProgress::Vm(RunOutcome::ResourceBlocked(blocked)) => {
                self.script = Script::Parked;
                if self
                    .driver
                    .adapter_mut()
                    .begin_collection_for_block(blocked)?
                    == CollectionRetry::Exhausted
                {
                    let vm = self.driver().adapter().vm();
                    let location = vm
                        .task_location(blocked.task)?
                        .map(|location| self.location_text(location))
                        .unwrap_or_else(|| "story".into());
                    return Err(format!(
                        "{location}: story resource {:?}: used {}, requires {} after garbage collection",
                        blocked.resource, blocked.current, blocked.required
                    ).into());
                }
                self.gc_turn = Some(CollectionTurn::BeforeRetry);
                return Ok(());
            }
            _ => {}
        }
        if self.driver().state() == StoryState::Running {
            self.schedule_collection_if_due(CollectionTurn::Collector)?;
        }
        Ok(())
    }

    fn collection_due_this_turn(&self) -> bool {
        match self.gc_turn {
            None => false,
            Some(CollectionTurn::Collector | CollectionTurn::BeforeRetry) => true,
            Some(CollectionTurn::Script) => {
                self.script != Script::Ready
                    || self.driver().adapter().vm().heap().stats().pending_bytes != 0
            }
        }
    }

    fn advance_collection(&mut self) -> Result<(), Error> {
        let forced = self.gc_turn == Some(CollectionTurn::BeforeRetry);
        let budget = self.driver().adapter().vm().heap().gc_budget();
        if self.driver.gc_step(budget)?.cycle_complete {
            if forced {
                self.script.wake();
            }
            self.gc_turn = None;
            self.schedule_collection_if_due(CollectionTurn::Script)?;
        } else if !forced {
            self.gc_turn = Some(CollectionTurn::Script);
        }
        Ok(())
    }

    fn schedule_collection(&mut self, turn: CollectionTurn) -> Result<(), Error> {
        if self.gc_turn.is_none() {
            self.driver.begin_collection()?;
        }
        self.gc_turn = Some(turn);
        Ok(())
    }

    fn schedule_collection_if_due(&mut self, turn: CollectionTurn) -> Result<(), Error> {
        if self.gc_turn.is_some() || self.driver().adapter().vm().heap().collection_due() {
            self.schedule_collection(turn)?;
        }
        Ok(())
    }

    #[cfg(feature = "profiling")]
    fn profile_progress(&mut self) {
        let now = std::time::Instant::now();
        if self
            .progress_profile
            .as_ref()
            .is_some_and(|profile| now.duration_since(profile.started) < Duration::from_secs(1))
        {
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
                self.clock.sampled_ns(),
                self.driver().adapter().stage_ready(),
                self.driver().adapter().vm().heap().derived_pending(),
                self.script == Script::Ready,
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
        if elapsed >= Duration::from_millis(50) {
            profile_output::log(format_args!(
                "[reel-runtime] stage-batch wall_ms={:.3} logical_ns={} native_entries={} vm_slices={}",
                elapsed.as_secs_f64() * 1000.,
                self.clock.sampled_ns(),
                self.driver().adapter().vm().stats().native_entries,
                self.driver().adapter().vm().stats().slices,
            ));
        }
    }

    #[cfg(feature = "profiling")]
    fn finish_clock_profile(&self, profile: &ClockProfile) {
        let elapsed = profile.started.elapsed();
        if elapsed < Duration::from_millis(50)
            || profile.identity != self.driver().ui().session().identity()
        {
            return;
        }
        let stats = self.driver().adapter().vm().stats();
        profile_output::log(format_args!(
            "[reel-runtime] clock logical_ns={} wall_ms={:.3} native_entries={} native_resumes={} vm_slices={} collections={} live_objects={} heap_bytes={}",
            self.clock.sampled_ns(),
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
        let adapter = self.driver().adapter();
        if let Some(span) = location.source {
            adapter.source_location(span)
        } else {
            let package = adapter.vm().program().package();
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
