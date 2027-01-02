use crate::*;
use atomic_refcell::AtomicRefCell;
use reel_core::{
    clock::MonoTime,
    result::{RejectCode, RejectReason, Rejected},
    wake::WakeSignal,
};
use rtrb::RingBuffer;
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use sync_wrapper::SyncWrapper;
use triple_buffer::{Input, Output as SnapshotOutput, TripleBuffer};

const ACTIVE: u8 = 1;
const CLOSED: u8 = 2;
const FAULT: u8 = 4;

pub(crate) struct Shared {
    gate: AtomicU8,
    fault: AtomicU8,
    metrics: Arc<Telemetry>,
}
struct Telemetry {
    underruns: AtomicUsize,
    silent_frames: AtomicUsize,
    realtime_denied: AtomicUsize,
    dirty: AtomicBool,
    notify_failed: AtomicBool,
}
impl Telemetry {
    fn new() -> Self {
        Self {
            underruns: AtomicUsize::new(0),
            silent_frames: AtomicUsize::new(0),
            realtime_denied: AtomicUsize::new(0),
            dirty: AtomicBool::new(false),
            notify_failed: AtomicBool::new(false),
        }
    }
    fn reset(&self) {
        self.underruns.store(0, Ordering::Relaxed);
        self.silent_frames.store(0, Ordering::Relaxed);
        self.realtime_denied.store(0, Ordering::Relaxed);
    }
    fn underrun(&self, frames: usize) {
        self.underruns.fetch_add(1, Ordering::Relaxed);
        self.silent_frames.fetch_add(frames, Ordering::Relaxed);
        self.dirty.store(true, Ordering::Release);
    }
}
impl Shared {
    fn new(metrics: Arc<Telemetry>) -> Self {
        Self {
            gate: AtomicU8::new(CLOSED),
            fault: AtomicU8::new(0),
            metrics,
        }
    }
    /// One atomic decides whether this call entered before or after close.
    fn enter(&self) -> Option<CallGuard<'_>> {
        if self.metrics.notify_failed.load(Ordering::Acquire) {
            return None;
        }
        self.gate
            .compare_exchange(0, ACTIVE, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| CallGuard(self))
    }
    fn close_and_wait(&self) {
        self.gate.fetch_or(CLOSED, Ordering::AcqRel);
        // Control side only. Sleep makes the core available even to a lower-
        // priority callback; yielding cannot do that on fixed-priority schedulers.
        // The callback releases ACTIVE using one atomic and never waits for us.
        while self.gate.load(Ordering::Acquire) & ACTIVE != 0 {
            thread::sleep(Duration::from_millis(1));
        }
    }
    fn open(&self) {
        let _ = self
            .gate
            .compare_exchange(CLOSED, 0, Ordering::AcqRel, Ordering::Acquire);
    }
    /// No allocation, formatting, notification callback, or blocking on the PCM thread.
    pub fn fail(&self, kind: AudioErrorKind) {
        self.gate.fetch_or(CLOSED | FAULT, Ordering::AcqRel);
        let code = match kind {
            AudioErrorKind::ReconfigureRequired => 2,
            AudioErrorKind::DeviceContract => 3,
            _ => 1,
        };
        let _ = self
            .fault
            .compare_exchange(0, code, Ordering::AcqRel, Ordering::Acquire);
        self.metrics.dirty.store(true, Ordering::Release);
    }
    pub fn underrun(&self, frames: usize) {
        self.metrics.underrun(frames);
    }
    /// Native discontinuity, distinct from a bounded-queue shortage filled with
    /// silence. Unknown lost frames invalidate the whole presentation mapping.
    #[cfg(any(
        test,
        all(
            feature = "cpal-output",
            any(
                target_os = "linux",
                target_os = "windows",
                target_os = "macos",
                target_os = "android"
            )
        )
    ))]
    pub fn native_xrun(&self) {
        self.metrics.underrun(0);
        self.fail(AudioErrorKind::ReconfigureRequired);
    }
    #[cfg(any(
        test,
        all(feature = "vita-output", target_os = "vita"),
        all(
            feature = "cpal-output",
            any(
                target_os = "linux",
                target_os = "windows",
                target_os = "macos",
                target_os = "android"
            )
        )
    ))]
    pub fn realtime_denied(&self) {
        self.metrics.realtime_denied.fetch_add(1, Ordering::Relaxed);
        self.metrics.dirty.store(true, Ordering::Release);
    }
    fn error(&self) -> Option<AudioError> {
        if self.metrics.notify_failed.load(Ordering::Acquire) {
            return Some(AudioError::new(
                AudioErrorKind::DeviceFailure,
                "audio notification worker failed; rebuild output",
            ));
        }
        match self.fault.load(Ordering::Acquire) {
            1 => Some(AudioError::new(
                AudioErrorKind::DeviceFailure,
                "native output failed",
            )),
            2 => Some(AudioError::new(
                AudioErrorKind::ReconfigureRequired,
                "device route or format changed; stop and rebuild",
            )),
            3 => Some(AudioError::new(
                AudioErrorKind::DeviceContract,
                "device supplied invalid length or sample format",
            )),
            _ => None,
        }
    }
}
struct CallGuard<'a>(&'a Shared);
impl Drop for CallGuard<'_> {
    fn drop(&mut self) {
        self.0.gate.fetch_and(!ACTIVE, Ordering::Release);
    }
}

struct Notifier {
    armed: Arc<AtomicBool>,
    shutdown: Arc<AtomicBool>,
    available: Arc<crate::worker_event::WorkerEvent>,
    thread: Option<JoinHandle<()>>,
}
impl Notifier {
    fn new(metrics: Arc<Telemetry>, wake: WakeSignal) -> Result<Self, AudioError> {
        let shutdown = Arc::new(AtomicBool::new(false));
        let quitting = shutdown.clone();
        let armed = Arc::new(AtomicBool::new(false));
        let watching = armed.clone();
        let available = Arc::new(
            crate::worker_event::WorkerEvent::new()
                .map_err(|error| AudioError::new(AudioErrorKind::Unavailable, error))?,
        );
        let event = available.clone();
        let builder = thread::Builder::new().name("reel-audio-notify".into());
        #[cfg(target_os = "vita")]
        let builder = builder.stack_size(128 << 10);
        let thread = builder
            .spawn(move || {
                let mut wait = crate::idle::QuietWait::new();
                while !quitting.load(Ordering::Acquire) {
                    let dirty = metrics.dirty.swap(false, Ordering::AcqRel);
                    if dirty {
                        wake.wake();
                    }
                    let timeout = wait.timeout(dirty, !watching.load(Ordering::Acquire));
                    if event.wait(timeout).is_err() {
                        metrics.notify_failed.store(true, Ordering::Release);
                        wake.wake();
                        break;
                    }
                }
            })
            .map_err(|e| AudioError::new(AudioErrorKind::Unavailable, e.to_string()))?;
        Ok(Self {
            armed,
            shutdown,
            available,
            thread: Some(thread),
        })
    }
}
impl Notifier {
    fn arm(&self) -> Result<(), AudioError> {
        // Build may synchronously publish faults. Wake before allowing any native
        // producer; retain polling thereafter for callbacks surviving native stop.
        self.armed.store(true, Ordering::Release);
        self.available
            .signal()
            .map_err(|error| AudioError::new(AudioErrorKind::DeviceFailure, error))
    }
}
impl Drop for Notifier {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = self.available.signal();
            let _ = t.join();
        }
    }
}

// Mutable-only access preserves PcmFill: Send without adding a Sync bound.
// The realtime borrow attempts one CAS and never retries or waits.
struct FillSlot(AtomicRefCell<SyncWrapper<Option<PcmFill>>>);
impl FillSlot {
    fn new() -> Self {
        Self(AtomicRefCell::new(SyncWrapper::new(None)))
    }
    fn discard(&self) {
        // The caller has closed entry and fenced the callback borrow.
        let fill = self.0.borrow_mut().get_mut().take();
        drop(fill);
    }
}

struct Converter {
    format: AudioFormat,
    scratch: Vec<f32>,
}
impl Converter {
    fn new(format: AudioFormat) -> Self {
        Self {
            scratch: vec![0.0; format.max_pull_frames as usize * 2],
            format,
        }
    }
    fn render<T: DeviceSample>(&mut self, out: &mut [T], fill: &mut crate::PcmFill) {
        let channels = self.format.channel_map.len();
        let channel_map = self.format.channel_map.as_slice();
        for device_chunk in out.chunks_mut(self.format.max_pull_frames as usize * channels) {
            let frames = device_chunk.len() / channels;
            let stereo = &mut self.scratch[..frames * 2];
            stereo.fill(0.0);
            fill(stereo);
            match channel_map {
                [ChannelMap::Left, ChannelMap::Right] => {
                    for (input, output) in stereo
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .zip(device_chunk.as_chunks_mut::<2>().0)
                    {
                        output[0] = T::from_pcm(if input[0].is_finite() { input[0] } else { 0.0 });
                        output[1] = T::from_pcm(if input[1].is_finite() { input[1] } else { 0.0 });
                    }
                }
                [ChannelMap::MonoAverage] => {
                    for (input, output) in stereo.as_chunks::<2>().0.iter().zip(device_chunk) {
                        let left = if input[0].is_finite() { input[0] } else { 0.0 };
                        let right = if input[1].is_finite() { input[1] } else { 0.0 };
                        // Multiply before adding to avoid overflow of finite f32 samples.
                        *output = T::from_pcm(0.5 * left + 0.5 * right);
                    }
                }
                _ => {
                    for (input, output) in stereo
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .zip(device_chunk.chunks_exact_mut(channels))
                    {
                        let left = if input[0].is_finite() { input[0] } else { 0.0 };
                        let right = if input[1].is_finite() { input[1] } else { 0.0 };
                        for (sample, map) in output.iter_mut().zip(channel_map) {
                            *sample = T::from_pcm(match map {
                                // Multiply before adding to avoid overflow of finite f32 samples.
                                ChannelMap::MonoAverage => 0.5 * left + 0.5 * right,
                                ChannelMap::Left => left,
                                ChannelMap::Right => right,
                                ChannelMap::Silence => 0.0,
                            });
                        }
                    }
                }
            }
        }
    }
}

impl AudioClockObservation {
    pub(crate) fn unavailable(epoch: OutputEpoch, rate: u32) -> Self {
        Self {
            output_epoch: epoch,
            generated_frames: 0,
            submitted_frames: 0,
            estimated_presented_frames: 0,
            monotonic_time: MonoTime(0),
            sample_rate_hz: rate,
            latency_frames: None,
            uncertainty_frames: None,
            precision: ClockPrecision::Unavailable,
        }
    }
}

pub(crate) fn negotiate(
    caps: &AudioCaps,
    request: &AudioRequest,
) -> Result<AudioFormat, AudioError> {
    if request.preferred_sample_rate_hz == 0
        || !(caps.min_pull_frames..=caps.max_pull_frames).contains(&request.max_pull_frames)
    {
        return Err(AudioError::new(
            AudioErrorKind::InvalidRequest,
            "invalid rate or pull bound",
        ));
    }
    let mut candidates = caps
        .configurations
        .iter()
        .filter(|c| {
            request.allowed_layouts.contains(&c.layout)
                && request.allowed_sample_formats.contains(&c.sample_format)
        })
        .collect::<Vec<_>>();
    candidates.sort_by_key(|c| {
        let rate = request
            .preferred_sample_rate_hz
            .clamp(c.min_sample_rate_hz, c.max_sample_rate_hz);
        (
            rate.abs_diff(request.preferred_sample_rate_hz),
            request.allowed_layouts.iter().position(|l| *l == c.layout),
            request
                .allowed_sample_formats
                .iter()
                .position(|f| *f == c.sample_format),
        )
    });
    let c = candidates.first().ok_or_else(|| {
        AudioError::new(
            AudioErrorKind::Unsupported,
            "no known device format/layout matches request",
        )
    })?;
    AudioFormat::new(
        request
            .preferred_sample_rate_hz
            .clamp(c.min_sample_rate_hz, c.max_sample_rate_hz),
        c.sample_format,
        c.layout,
        request.max_pull_frames,
    )
}

pub(crate) struct Callback {
    converter: Converter,
    fill_slot: Arc<FillSlot>,
    pub shared: Arc<Shared>,
    clock: Input<AudioClockObservation>,
    epoch: OutputEpoch,
    generated: u64,
    presented: u64,
    clock_capability: AudioClockCapability,
}
impl Callback {
    fn new(
        format: AudioFormat,
        fill_slot: Arc<FillSlot>,
        shared: Arc<Shared>,
        epoch: OutputEpoch,
        clock: Input<AudioClockObservation>,
        clock_capability: AudioClockCapability,
    ) -> Self {
        Self {
            converter: Converter::new(format),
            fill_slot,
            shared,
            clock,
            epoch,
            generated: 0,
            presented: 0,
            clock_capability,
        }
    }
    pub fn render<T: DeviceSample>(&mut self, data: &mut [T], timing: CallbackTiming) {
        let _profile = reel_core::profile::Scope::new(reel_core::profile::Phase::AudioMix);
        let silence = |data: &mut [T]| data.fill(T::from_pcm(0.0));
        let Some(_entered) = self.shared.enter() else {
            silence(data);
            return;
        };
        let format = &self.converter.format;
        let channels = format.channel_map.len();
        if T::FORMAT != format.device_sample_format || !data.len().is_multiple_of(channels) {
            silence(data);
            self.shared.fail(AudioErrorKind::DeviceContract);
            return;
        }
        if data.is_empty() {
            return;
        }
        let frames = data.len() / channels;
        let Ok(mut slot) = self.fill_slot.0.try_borrow_mut() else {
            silence(data);
            self.shared.fail(AudioErrorKind::DeviceContract);
            return;
        };
        if let Some(fill) = slot.get_mut() {
            self.converter.render(data, fill);
        } else {
            silence(data);
            self.shared.underrun(frames);
        }
        // A concurrent native fault invalidates this epoch. Do not publish new
        // software counts after noticing it; late old-epoch writes are also
        // rejected by the control reader's epoch check.
        if self.shared.fault.load(Ordering::Acquire) != 0 {
            return;
        }
        let before = self.generated;
        self.generated = before.saturating_add(frames as u64);
        let submission_known = self.clock_capability == AudioClockCapability::Estimated;
        let precision = match (submission_known, timing.latency_frames) {
            (true, Some(latency)) => {
                // Only a driver that guarantees previous blocks reached its sink
                // may use generated history as submission history. CPAL never opts in.
                self.presented = self
                    .presented
                    .max(before.saturating_sub(u64::from(latency)));
                ClockPrecision::Estimated
            }
            _ => ClockPrecision::Unavailable,
        };
        self.clock.write(AudioClockObservation {
            output_epoch: self.epoch,
            generated_frames: self.generated,
            submitted_frames: if precision == ClockPrecision::Unavailable {
                0
            } else {
                self.generated
            },
            estimated_presented_frames: if precision == ClockPrecision::Unavailable {
                0
            } else {
                self.presented
            },
            monotonic_time: timing.now,
            sample_rate_hz: self.converter.format.sample_rate_hz,
            latency_frames: timing.latency_frames, // native latency may still be diagnostic
            uncertainty_frames: if precision == ClockPrecision::Unavailable {
                None
            } else {
                timing.uncertainty_frames
            },
            precision,
        });
    }
}

/// Native lifecycle boundary. The gate and control-owned slot supply fill
/// quiescence and disposal independently of native pause or callback lifetime.
#[cfg(any(test, all(feature = "vita-output", target_os = "vita")))]
pub(crate) mod port;

pub(crate) trait Driver {
    type Stream;
    /// Prepare a stopped native stream while the host configures its output.
    fn prepare_on_configure(&self) -> bool {
        false
    }
    fn capabilities(&self) -> AudioCaps;
    fn configure(&mut self, request: &AudioRequest) -> Result<AudioFormat, AudioError>;
    fn build(
        &mut self,
        format: &AudioFormat,
        callback: Callback,
    ) -> Result<Self::Stream, AudioError>;
    fn play(&mut self, stream: &Self::Stream) -> Result<(), AudioError>;
    fn pause(&mut self, stream: &Self::Stream) -> Result<(), AudioError>;
    /// Transfer native ownership to closing after fill entry has closed. A
    /// platform may retain a pending native owner until poll_close returns true.
    /// Failure still retains storage borrowed by the device.
    fn close(&mut self, stream: Self::Stream) -> Result<(), AudioError>;
    fn poll_close(&mut self) -> Result<bool, AudioError> {
        Ok(true)
    }
    fn verify(&self, format: &AudioFormat) -> Result<(), AudioError>;
}

// Configure, start, park and close transfer the same stream and callback state.
struct DeviceStream<S> {
    native: S,
    shared: Arc<Shared>,
    fill_slot: Arc<FillSlot>,
    clock: Mutex<SnapshotOutput<AudioClockObservation>>,
    epoch: OutputEpoch,
}

pub(crate) struct DrivenOutput<D: Driver> {
    pub driver: D,
    stream: Option<DeviceStream<D::Stream>>,
    pub shared: Arc<Shared>,
    format: Option<AudioFormat>,
    state: AudioState,
    control_error: Option<AudioError>,
    epoch: OutputEpoch,
    wake: WakeSignal,
    _notifier: Notifier,
}
impl<D: Driver> DrivenOutput<D> {
    pub fn new(driver: D, wake: WakeSignal) -> Result<Self, AudioError> {
        let metrics = Arc::new(Telemetry::new());
        let shared = Arc::new(Shared::new(metrics.clone()));
        let notifier = Notifier::new(metrics, wake.clone())?;
        Ok(Self {
            driver,
            stream: None,
            shared,
            format: None,
            state: AudioState::Stopped,
            control_error: None,
            epoch: OutputEpoch(0),
            wake,
            _notifier: notifier,
        })
    }
    fn current_epoch(&self) -> OutputEpoch {
        OutputEpoch(
            self.epoch.0
                + u64::from(
                    self.shared.fault.load(Ordering::Acquire) != 0
                        || self.shared.metrics.notify_failed.load(Ordering::Acquire),
                ),
        )
    }
    fn prepare_stream(
        &mut self,
        format: &AudioFormat,
    ) -> Result<DeviceStream<D::Stream>, AudioError> {
        let epoch = OutputEpoch(self.epoch.0.checked_add(2).ok_or_else(|| {
            AudioError::new(AudioErrorKind::Unavailable, "output epoch exhausted")
        })?);
        // Each stream owns its callback gate, clock and empty fill slot. Preparing
        // the native stream neither accepts a renderer nor advances its clock.
        let shared = Arc::new(Shared::new(self.shared.metrics.clone()));
        let fill_slot = Arc::new(FillSlot::new());
        let (clock_in, clock) = TripleBuffer::new(&AudioClockObservation::unavailable(
            epoch,
            format.sample_rate_hz,
        ))
        .split();
        let callback = Callback::new(
            format.clone(),
            fill_slot.clone(),
            shared.clone(),
            epoch,
            clock_in,
            self.driver.capabilities().clock,
        );
        self._notifier.arm()?;
        let stream = self.driver.build(format, callback)?;
        Ok(DeviceStream {
            native: stream,
            shared,
            fill_slot,
            clock: Mutex::new(clock),
            epoch,
        })
    }
    pub(crate) fn reject(fill: PcmFill, error: AudioError) -> Rejected<PcmFill> {
        let code = match error.kind {
            AudioErrorKind::Busy => RejectCode::Busy,
            AudioErrorKind::InvalidRequest => RejectCode::InvalidRequest,
            AudioErrorKind::Unsupported => RejectCode::Unsupported,
            AudioErrorKind::Unavailable => RejectCode::Unavailable,
            _ => RejectCode::ServiceFault,
        };
        Rejected {
            request: fill,
            reason: RejectReason::new(code, error.message),
        }
    }
    pub(crate) fn try_start(&mut self, fill: PcmFill) -> Result<(), (AudioError, PcmFill)> {
        if self.shared.metrics.notify_failed.load(Ordering::Acquire) {
            return Err((
                self.shared.error().expect("notification worker failed"),
                fill,
            ));
        }
        if self.state != AudioState::Stopped {
            return Err((
                AudioError::new(AudioErrorKind::Busy, "start requires stopped output"),
                fill,
            ));
        }
        let Some(format) = self.format.clone() else {
            return Err((
                AudioError::new(AudioErrorKind::InvalidRequest, "configure before start"),
                fill,
            ));
        };
        if let Err(error) = self.driver.verify(&format) {
            return Err((error, fill));
        }
        let stream = match self.stream.take() {
            Some(prepared) => prepared,
            None => match self.prepare_stream(&format) {
                Ok(prepared) => prepared,
                Err(error) => return Err((error, fill)),
            },
        };
        if let Err(e) = self.driver.play(&stream.native) {
            let _ = self.driver.close(stream.native);
            return Err((e, fill));
        }
        // Native play success is acceptance. A late native error is now status.
        // Entry is still closed; the callback cannot borrow while we insert fill.
        *stream.fill_slot.0.borrow_mut().get_mut() = Some(fill);
        self.shared = stream.shared.clone();
        self.epoch = stream.epoch;
        self.stream = Some(stream);
        self.state = AudioState::Running;
        self.control_error = None;
        self.shared.open(); // FAULT bit prevents a racing error from reopening entry.
        self.wake.wake();
        Ok(())
    }
    fn fault_control(&mut self, error: AudioError) -> AudioError {
        self.control_error = Some(error.clone());
        self.shared.fail(error.kind);
        self.shared.close_and_wait();
        self.wake.wake();
        error
    }
}
#[cfg(all(
    feature = "cpal-output",
    any(
        target_os = "linux",
        target_os = "windows",
        target_os = "macos",
        target_os = "android"
    )
))]
impl<D: Driver> DrivenOutput<D> {
    #[cfg(target_os = "windows")]
    pub(crate) fn replace_parked_stream(
        &mut self,
        format: Option<&AudioFormat>,
    ) -> Result<(), AudioError> {
        self.stop()?;
        if let Some(format) = format {
            self.stream = Some(self.prepare_stream(format)?);
        }
        Ok(())
    }

    pub(crate) fn park(&mut self) -> Result<(), AudioError> {
        if self.status().state == AudioState::Running {
            self.suspend()?;
        }
        if let Some(error) = self.status().latest_device_error {
            return Err(error);
        }
        self.stream
            .as_ref()
            .expect("suspended stream")
            .fill_slot
            .discard();
        Ok(())
    }

    pub(crate) fn start_parked(&mut self, fill: PcmFill) -> Result<(), (AudioError, PcmFill)> {
        let slot = self
            .stream
            .as_ref()
            .expect("parked stream")
            .fill_slot
            .clone();
        *slot.0.borrow_mut().get_mut() = Some(fill);
        self.resume().map_err(|error| {
            let fill = slot.0.borrow_mut().get_mut().take().unwrap();
            (error, fill)
        })
    }
}

impl<D: Driver> AudioOutput for DrivenOutput<D> {
    fn capabilities(&self) -> AudioCaps {
        self.driver.capabilities()
    }
    fn configure(&mut self, request: AudioRequest) -> Result<AudioFormat, AudioError> {
        if self.shared.metrics.notify_failed.load(Ordering::Acquire) {
            return Err(self.shared.error().expect("notification worker failed"));
        }
        if self.state != AudioState::Stopped {
            return Err(AudioError::new(
                AudioErrorKind::Busy,
                "configure requires stop",
            ));
        }
        // A failed negotiation leaves no accidentally reusable prior format.
        self.format = None;
        if let Some(stream) = self.stream.take() {
            self.driver.close(stream.native)?;
        }
        let format = self.driver.configure(&request)?;
        format.validate()?;
        self.epoch = OutputEpoch(self.epoch.0.checked_add(2).ok_or_else(|| {
            AudioError::new(AudioErrorKind::Unavailable, "output epoch exhausted")
        })?);
        self.shared.metrics.reset();
        self.shared = Arc::new(Shared::new(self.shared.metrics.clone()));
        self.control_error = None;
        if self.driver.prepare_on_configure() {
            self.stream = Some(self.prepare_stream(&format)?);
        }
        self.format = Some(format.clone());
        Ok(format)
    }
    fn start(&mut self, fill: PcmFill) -> Result<(), Rejected<PcmFill>> {
        self.try_start(fill)
            .map_err(|(error, fill)| Self::reject(fill, error))
    }
    fn suspend(&mut self) -> Result<(), AudioError> {
        if self.status().state != AudioState::Running {
            return Err(AudioError::new(
                AudioErrorKind::Busy,
                "suspend requires running output",
            ));
        }
        self.shared.close_and_wait();
        if let Err(e) = self
            .driver
            .pause(&self.stream.as_ref().expect("running stream").native)
        {
            return Err(self.fault_control(e));
        }
        if let Some(e) = self.shared.error() {
            return Err(self.fault_control(e));
        }
        self.state = AudioState::Suspended;
        self.wake.wake();
        Ok(())
    }
    fn resume(&mut self) -> Result<(), AudioError> {
        if self.status().state != AudioState::Suspended {
            return Err(AudioError::new(
                AudioErrorKind::Busy,
                "resume requires suspended output",
            ));
        }
        if let Err(e) = self
            .driver
            .verify(self.format.as_ref().expect("configured stream"))
        {
            return Err(self.fault_control(e));
        }
        if let Err(e) = self
            .driver
            .play(&self.stream.as_ref().expect("suspended stream").native)
        {
            return Err(self.fault_control(e));
        }
        if let Some(e) = self.shared.error() {
            return Err(self.fault_control(e));
        }
        self.state = AudioState::Running;
        self.shared.open();
        self.wake.wake();
        Ok(())
    }
    fn status(&self) -> AudioStatus {
        let error = self.shared.error();
        AudioStatus {
            state: if self.state != AudioState::Stopped && error.is_some() {
                AudioState::Failed
            } else {
                self.state
            },
            output_epoch: self.current_epoch(),
            underrun_count: self.shared.metrics.underruns.load(Ordering::Relaxed) as u64,
            silent_frames: self.shared.metrics.silent_frames.load(Ordering::Relaxed) as u64,
            realtime_denied_count: self.shared.metrics.realtime_denied.load(Ordering::Relaxed)
                as u64,
            latest_device_error: self.control_error.clone().or(error),
        }
    }
    fn clock_observation(&self) -> AudioClockObservation {
        let epoch = self.current_epoch();
        let rate = self.format.as_ref().map_or(0, |f| f.sample_rate_hz);
        // Only the control-side reader locks. The callback publishes through triple_buffer.
        let unavailable = AudioClockObservation::unavailable(epoch, rate);
        let Some(stream) = &self.stream else {
            return unavailable;
        };
        if self.state == AudioState::Stopped {
            return unavailable;
        }
        let observation = *stream.clock.lock().expect("control clock poisoned").read();
        if observation.output_epoch == epoch {
            observation
        } else {
            unavailable
        }
    }
    fn poll_close(&mut self) -> Result<bool, AudioError> {
        if self.stream.is_some() {
            return Ok(false);
        }
        self.driver.poll_close()
    }
    fn stop(&mut self) -> Result<(), AudioError> {
        let mut error = None;
        if let Some(stream) = self.stream.take() {
            if self.state != AudioState::Stopped {
                stream.shared.close_and_wait();
                stream.fill_slot.discard();
                error = self.control_error.clone().or_else(|| self.shared.error());
                error = error.or(self.driver.pause(&stream.native).err());
            }
            error = error.or(self.driver.close(stream.native).err());
        }
        self.state = AudioState::Stopped;
        self.wake.wake();
        if let Some(e) = error {
            self.control_error = Some(e.clone());
            Err(e)
        } else {
            Ok(())
        }
    }
}
impl<D: Driver> Drop for DrivenOutput<D> {
    fn drop(&mut self) {
        if let Some(stream) = self.stream.take() {
            stream.shared.close_and_wait();
            stream.fill_slot.discard();
            let _ = self.driver.close(stream.native);
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub(crate) struct OfflineDriver {
    pub device: AudioDeviceConfig,
}
#[cfg(any(test, feature = "test-support"))]
impl Driver for OfflineDriver {
    type Stream = Callback;
    fn close(&mut self, stream: Self::Stream) -> Result<(), AudioError> {
        drop(stream);
        Ok(())
    }
    fn capabilities(&self) -> AudioCaps {
        AudioCaps {
            clock: AudioClockCapability::Estimated,
            configurations: vec![AudioConfigRange {
                min_sample_rate_hz: self.device.sample_rate_hz,
                max_sample_rate_hz: self.device.sample_rate_hz,
                sample_format: self.device.sample_format,
                layout: self.device.layout,
            }],
            min_pull_frames: 1,
            max_pull_frames: MAX_PULL_FRAMES,
            suspend: true,
        }
    }
    fn configure(&mut self, request: &AudioRequest) -> Result<AudioFormat, AudioError> {
        negotiate(&self.capabilities(), request)
    }
    fn build(&mut self, _: &AudioFormat, callback: Callback) -> Result<Callback, AudioError> {
        Ok(callback)
    }
    fn play(&mut self, _: &Callback) -> Result<(), AudioError> {
        Ok(())
    }
    fn pause(&mut self, _: &Callback) -> Result<(), AudioError> {
        Ok(())
    }
    fn verify(&self, f: &AudioFormat) -> Result<(), AudioError> {
        if (
            f.sample_rate_hz,
            f.device_sample_format,
            f.device_channel_layout,
        ) != (
            self.device.sample_rate_hz,
            self.device.sample_format,
            self.device.layout,
        ) {
            Err(AudioError::new(
                AudioErrorKind::ReconfigureRequired,
                "offline device configuration changed",
            ))
        } else {
            Ok(())
        }
    }
}

/// Test output whose caller drives the same callback as the desktop backend.
/// Timing supplied by the caller is treated as an estimate.
#[cfg(any(test, feature = "test-support"))]
pub struct OfflineOutput {
    inner: DrivenOutput<OfflineDriver>,
}
#[cfg(any(test, feature = "test-support"))]
impl OfflineOutput {
    pub fn new(device: AudioDeviceConfig, wake: WakeSignal) -> Result<Self, AudioError> {
        if device.sample_rate_hz == 0 {
            return Err(AudioError::new(
                AudioErrorKind::InvalidRequest,
                "zero device rate",
            ));
        }
        Ok(Self {
            inner: DrivenOutput::new(OfflineDriver { device }, wake)?,
        })
    }
    pub fn render<T: DeviceSample>(&mut self, data: &mut [T], timing: CallbackTiming) {
        if let Some(stream) = self.inner.stream.as_mut() {
            stream.native.render(data, timing);
        } else {
            data.fill(T::from_pcm(0.0));
        }
    }
    /// Explicit test-device event, never an automatic format change in the mixer.
    pub fn change_device(&mut self, device: AudioDeviceConfig) {
        self.inner.driver.device = device;
        if self.inner.stream.is_some() {
            self.inner.shared.fail(AudioErrorKind::ReconfigureRequired);
        }
    }
    /// Inject a device fault from control, including before native start.
    pub fn fail_device(&mut self) {
        self.inner.shared.fail(AudioErrorKind::DeviceFailure);
        self.inner.wake.wake();
    }
    /// Register an external PCM metric producer from control before callback use.
    pub fn underrun_signal(&self) -> UnderrunSignal {
        if self.inner._notifier.arm().is_err() {
            self.inner
                .shared
                .metrics
                .notify_failed
                .store(true, Ordering::Release);
            self.inner.wake.wake();
        }
        UnderrunSignal::from_shared(self.inner.shared.clone())
    }
}
macro_rules! output_methods {
    () => {
        fn capabilities(&self) -> AudioCaps {
            self.inner.capabilities()
        }
        fn configure(&mut self, request: AudioRequest) -> Result<AudioFormat, AudioError> {
            self.inner.configure(request)
        }
        fn start(&mut self, fill: PcmFill) -> Result<(), Rejected<PcmFill>> {
            self.inner.start(fill)
        }
        fn suspend(&mut self) -> Result<(), AudioError> {
            self.inner.suspend()
        }
        fn resume(&mut self) -> Result<(), AudioError> {
            self.inner.resume()
        }
        fn status(&self) -> AudioStatus {
            self.inner.status()
        }
        fn clock_observation(&self) -> AudioClockObservation {
            self.inner.clock_observation()
        }
        fn poll_close(&mut self) -> Result<bool, AudioError> {
            self.inner.poll_close()
        }
        fn stop(&mut self) -> Result<(), AudioError> {
            self.inner.stop()
        }
    };
}
#[cfg(any(
    all(feature = "vita-output", target_os = "vita"),
    all(
        feature = "cpal-output",
        any(
            target_os = "linux",
            target_os = "windows",
            target_os = "macos",
            target_os = "android"
        )
    )
))]
pub(crate) use output_methods;
#[cfg(any(test, feature = "test-support"))]
impl AudioOutput for OfflineOutput {
    output_methods!();
}

/// Attach a bounded PCM queue's shortage accounting to one output.
#[derive(Clone)]
pub struct UnderrunSignal(Arc<Telemetry>);
#[cfg(any(
    test,
    feature = "test-support",
    all(
        feature = "cpal-output",
        any(
            target_os = "linux",
            target_os = "windows",
            target_os = "macos",
            target_os = "android"
        )
    )
))]
impl UnderrunSignal {
    pub(crate) fn from_shared(shared: Arc<Shared>) -> Self {
        Self(shared.metrics.clone())
    }
}
/// Preallocated stereo PCM bridge for worker-produced samples. No waiting at either end.
/// A queue shortage freezes content consumption while the output device clock advances.
pub fn bounded_pcm_queue(
    capacity_frames: usize,
    signal: UnderrunSignal,
) -> Result<(rtrb::Producer<[f32; 2]>, PcmFill), AudioError> {
    if capacity_frames == 0 || std::alloc::Layout::array::<[f32; 2]>(capacity_frames).is_err() {
        return Err(AudioError::new(
            AudioErrorKind::InvalidRequest,
            "PCM queue requires a nonzero, representable frame capacity",
        ));
    }
    let (producer, mut consumer) = RingBuffer::<[f32; 2]>::new(capacity_frames);
    let fill: PcmFill = Box::new(move |out| {
        let mut missing = 0;
        for frame in out.as_chunks_mut::<2>().0 {
            if let Ok([left, right]) = consumer.pop() {
                frame[0] = left;
                frame[1] = right;
            } else {
                frame.fill(0.0);
                missing += 1;
            }
        }
        if missing != 0 {
            signal.0.underrun(missing);
        }
    });
    Ok((producer, fill))
}

#[cfg(test)]
mod tests;
