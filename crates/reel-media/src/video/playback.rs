//! Bounded worker playback and mixer-owned PCM consumption.
mod decode;
#[cfg(test)]
mod tests;
use super::{MediaRead, VideoDecoderFactory, VideoFrame, VideoInfo};
use crate::worker_event::WorkerEvent;
use decode::decode;
use reel_audio::{
    Frame,
    info::Info,
    sound::{Sound, SoundData},
};
use reel_core::{
    audio::ContentRate,
    budget::{BudgetPool, BudgetTicket},
    wake::WakeSignal,
};
use std::{
    collections::VecDeque,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

#[derive(Clone, Debug)]
pub struct VideoOptions {
    /// Optional stream deadline refreshed by the decoder from queued media.
    pub io_deadline: Option<reel_core::io::ReadDeadline>,
    /// Picture slots reserved at startup, charged separately from each retained frame.
    pub queued_video_frames: usize,
    /// PCM ring capacity in stereo samples. Only an audio track allocates the ring.
    pub queued_audio_frames: usize,
    pub start: Duration,
    /// Initial source speed for both pictures and PCM.
    pub rate: ContentRate,
    /// Exclusive source endpoint, independent of looping. Hosts can queue the
    /// next segment against the same audio consumption clock.
    pub end: Option<Duration>,
    /// Restore a terminal visual without publishing its audio track.
    pub poster: bool,
    /// Initial transport state; decoding can prepare the first picture while paused.
    pub paused: bool,
}
impl Default for VideoOptions {
    fn default() -> Self {
        Self {
            io_deadline: None,
            queued_video_frames: 3,
            queued_audio_frames: 8192,
            start: Duration::ZERO,
            rate: ContentRate::default(),
            end: None,
            poster: false,
            paused: false,
        }
    }
}
#[derive(Clone, Debug, PartialEq)]
pub enum VideoTerminal {
    Completed,
    Stopped,
    Cancelled,
    Failed(String),
}
#[derive(Debug)]
pub struct ResidentFrame {
    pub frame: VideoFrame,
    _ticket: Option<BudgetTicket>,
}
impl reel_core::image::Yuv420Storage for ResidentFrame {
    fn native_storage(&self) -> Option<&(dyn std::any::Any + Send + Sync)> {
        self.frame
            .storage
            .as_ref()
            .and_then(|storage| storage.native_storage())
    }
    fn plane(&self, index: usize) -> &[u8] {
        self.frame.plane(index)
    }
}
pub type VideoFrameLease = Arc<ResidentFrame>;

struct Transport {
    paused: AtomicBool,
    cancelled: Arc<AtomicBool>,
    audio_end: AtomicBool,
    audio_ready: AtomicBool,
    audio_drained: AtomicBool,
    // PCM publishes source position. The controller publishes speed. Each
    // direction reads one complete f64 without waiting on the other thread.
    position_bits: AtomicU64,
    rate_bits: AtomicU64,
    gain: AtomicU32,
}
struct State {
    position: f64,
    info: Option<VideoInfo>,
    audio: Option<StreamSoundData>,
    frames: VecDeque<VideoFrameLease>,
    _frame_slots: BudgetTicket,
    eof: bool,
    terminal: Option<VideoTerminal>,
}
struct Shared {
    state: Mutex<State>,
    available: WorkerEvent,
    transport: Arc<Transport>,
    wake: WakeSignal,
}
impl Shared {
    fn signal(&self) {
        if let Err(error) = self.available.signal() {
            self.transport.cancelled.store(true, Ordering::Release);
            self.state
                .lock()
                .unwrap()
                .terminal
                .get_or_insert(VideoTerminal::Failed(error));
            self.wake.wake();
        }
    }
}
#[derive(Clone, Copy)]
struct Sample {
    frame: Frame,
    end: f64,
}
struct PcmResidency {
    _ticket: BudgetTicket,
}

/// A one-shot stream admission into the existing mixer. Its ring buffer is
/// allocated on the decoder worker; the audio callback only reads Copy samples.
pub struct StreamSoundData {
    consumer: rtrb::Consumer<Sample>,
    transport: Arc<Transport>,
    sample_rate: u32,
    _residency: Arc<PcmResidency>,
}
struct StreamSound {
    data: StreamSoundData,
    current: Option<Sample>,
    phase: f64,
}
impl SoundData for StreamSoundData {
    type Error = std::convert::Infallible;
    type Handle = ();
    fn into_sound(self) -> Result<(Box<dyn Sound>, ()), Self::Error> {
        Ok((
            Box::new(StreamSound {
                data: self,
                current: None,
                phase: 0.,
            }),
            (),
        ))
    }
}
impl Sound for StreamSound {
    fn process(&mut self, out: &mut [Frame], dt: f64, _info: &Info) {
        out.fill(Frame::ZERO);
        let transport = &self.data.transport;
        if transport.paused.load(Ordering::Acquire) || transport.cancelled.load(Ordering::Acquire) {
            return;
        }
        let rate = f64::from_bits(transport.rate_bits.load(Ordering::Acquire));
        let sample_rate = f64::from(self.data.sample_rate);
        let step = dt * sample_rate * rate;
        let gain = f32::from_bits(transport.gain.load(Ordering::Relaxed));
        let mut position = None;
        for dest in out {
            let Some(mut current) = self
                .current
                .take()
                .or_else(|| self.data.consumer.pop().ok())
            else {
                break;
            };
            let next = self.data.consumer.peek().map_or(current.frame, |s| s.frame);
            *dest = (current.frame + (next - current.frame) * (self.phase as f32)) * gain;
            self.phase += step;
            // Consume skipped source samples in this output frame, including
            // the last frame in a block. Never publish time beyond queued PCM.
            while self.phase > 1. {
                let Ok(sample) = self.data.consumer.pop() else {
                    self.phase = 1.;
                    break;
                };
                self.phase -= 1.;
                current = sample;
            }
            position = Some(current.end - (1. - self.phase) / sample_rate);
            if self.phase < 1. {
                self.current = Some(current);
            } else {
                self.phase = 0.;
            }
        }
        if let Some(position) = position {
            transport
                .position_bits
                .store(position.to_bits(), Ordering::Release);
        }
        if self.current.is_none()
            && transport.audio_end.load(Ordering::Acquire)
            && self.data.consumer.is_empty()
        {
            transport.audio_drained.store(true, Ordering::Release);
        }
    }
    fn finished(&self) -> bool {
        self.data.transport.cancelled.load(Ordering::Acquire)
            || self.data.transport.audio_drained.load(Ordering::Acquire)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ClockSource {
    WaitingForAudio,
    Soundtrack,
    Session,
}

/// The host keeps this control handle while a stage node owns its frame lease.
/// `tick` receives session elapsed time and never does IO or waits for the worker.
pub struct VideoPlayback {
    shared: Arc<Shared>,
    worker: Option<JoinHandle<()>>,
    cancel_source: Option<Box<dyn FnOnce() + Send>>,
    position: f64,
    next_frame_pts: Option<f64>,
    clock_source: ClockSource,
    options: VideoOptions,
}
impl VideoPlayback {
    /// Start playback with the MP4 software decoder on a background worker.
    /// The first stop, cancellation or drop of the returned playback calls `cancel_source`.
    #[cfg(feature = "video-software")]
    pub fn start(
        source: Box<dyn MediaRead>,
        cancel_source: impl FnOnce() + Send + 'static,
        options: VideoOptions,
        budget: BudgetPool,
        wake: WakeSignal,
    ) -> Result<Self, String> {
        Self::start_with_decoder(
            source,
            cancel_source,
            options,
            budget,
            wake,
            Arc::new(super::SoftwareVideoDecoderFactory),
        )
    }
    /// Start the common picture/PCM transport with a host-selected decoder.
    /// Factory opening and every decoder operation run on the owned worker.
    /// The first stop, cancellation or drop of the returned playback calls
    /// `cancel_source` once to interrupt any pending read.
    pub fn start_with_decoder(
        source: Box<dyn MediaRead>,
        cancel_source: impl FnOnce() + Send + 'static,
        options: VideoOptions,
        budget: BudgetPool,
        wake: WakeSignal,
        decoder: Arc<dyn VideoDecoderFactory>,
    ) -> Result<Self, String> {
        if options.queued_video_frames == 0
            || options.queued_audio_frames == 0
            || (!options.poster && options.end.is_some_and(|end| end <= options.start))
        {
            return Err("video queues must be nonempty and end must follow start".into());
        }
        let bytes = std::alloc::Layout::array::<VideoFrameLease>(options.queued_video_frames)
            .map_err(|_| "video picture queue capacity overflow")?
            .size() as u64;
        let mut frame_slots = budget
            .reserve(bytes)
            .map_err(|e| super::budget_failure(&budget, "picture queue", bytes, e).message)?;
        let mut frames = VecDeque::new();
        frames
            .try_reserve_exact(options.queued_video_frames)
            .map_err(|e| e.to_string())?;
        let bytes = (frames.capacity() * size_of::<VideoFrameLease>()) as u64;
        frame_slots.resize(bytes).map_err(|e| {
            super::budget_failure(&budget, "picture queue resize", bytes, e).message
        })?;
        if let Some(deadline) = &options.io_deadline {
            deadline.pause(options.paused || options.poster);
            deadline.rate(options.rate.into());
        }
        let position = options.start.as_secs_f64();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                position,
                info: None,
                audio: None,
                frames,
                _frame_slots: frame_slots,
                eof: false,
                terminal: None,
            }),
            available: WorkerEvent::new()?,
            transport: Arc::new(Transport {
                paused: AtomicBool::new(options.paused),
                cancelled: Arc::new(AtomicBool::new(false)),
                audio_end: AtomicBool::new(false),
                audio_ready: AtomicBool::new(false),
                audio_drained: AtomicBool::new(false),
                position_bits: AtomicU64::new(position.to_bits()),
                rate_bits: AtomicU64::new(f64::from(options.rate).to_bits()),
                gain: AtomicU32::new(1.0_f32.to_bits()),
            }),
            wake,
        });
        let background = shared.clone();
        let builder = thread::Builder::new().name("reel-video-decode".into());
        #[cfg(target_os = "vita")]
        let builder = builder.stack_size(512 << 10);
        let worker_options = options.clone();
        let worker = builder
            .spawn(move || {
                let result = decode(
                    source,
                    worker_options.clone(),
                    budget,
                    &background,
                    decoder.as_ref(),
                );
                if let Some(deadline) = &worker_options.io_deadline {
                    deadline.clear();
                }
                let mut state = background.state.lock().unwrap();
                if let Err(error) = result
                    && !background.transport.cancelled.load(Ordering::Acquire)
                {
                    state.terminal = Some(VideoTerminal::Failed(error));
                    background
                        .transport
                        .cancelled
                        .store(true, Ordering::Release);
                }
                state.eof = true;
                background
                    .transport
                    .audio_end
                    .store(true, Ordering::Release);
                drop(state);
                background.wake.wake();
            })
            .map_err(|e| e.to_string())?;
        Ok(Self {
            shared,
            worker: Some(worker),
            cancel_source: Some(Box::new(cancel_source)),
            position,
            next_frame_pts: None,
            clock_source: ClockSource::WaitingForAudio,
            options,
        })
    }
    /// Track metadata after opening. The endpoint includes the requested
    /// segment limit. Without a source duration, EOF resolves it from the
    /// final picture and PCM sample on the same absolute timeline.
    pub fn info(&self) -> Option<VideoInfo> {
        self.shared.state.lock().unwrap().info.clone()
    }
    /// Admit this exactly once through MediaPlayer/KiraMixer. Until admission
    /// the bounded audio queue pauses PCM delivery while video decoding continues.
    /// Returns None until the first PCM prefix is published (or the track ends),
    /// so an audio device is opened only when the track is ready to consume.
    pub fn take_audio(&mut self) -> Option<StreamSoundData> {
        if !self.shared.transport.audio_ready.load(Ordering::Acquire)
            && !self.shared.transport.audio_end.load(Ordering::Acquire)
        {
            return None;
        }
        let data = self.shared.state.lock().unwrap().audio.take();
        if data.is_some() {
            self.clock_source = ClockSource::Soundtrack;
            self.shared.signal();
        }
        data
    }
    /// Whether an admitted audio consumer still needs PCM processing, including
    /// while paused. False after cancellation/drain; this is lifetime metadata,
    /// not a device-presentation or worker-retirement observation.
    pub fn audio_pending(&self) -> bool {
        self.clock_source == ClockSource::Soundtrack
            && !self.shared.transport.cancelled.load(Ordering::Acquire)
            && !self.shared.transport.audio_drained.load(Ordering::Acquire)
    }
    pub fn position(&self) -> Duration {
        Duration::from_secs_f64(self.position)
    }
    /// Change the source speed at the next PCM block or silent video tick.
    /// The current source position and any fractional sample phase are retained.
    pub fn set_rate(&mut self, rate: ContentRate) {
        self.options.rate = rate;
        if let Some(deadline) = &self.options.io_deadline {
            deadline.rate(rate.into());
        }
        self.shared
            .transport
            .rate_bits
            .store(f64::from(rate).to_bits(), Ordering::Release);
    }
    pub fn set_volume(&self, volume: f64) -> Result<(), String> {
        if !volume.is_finite() || volume < 0. || volume > f32::MAX as f64 {
            return Err("video volume must be finite and nonnegative".into());
        }
        self.shared
            .transport
            .gain
            .store((volume as f32).to_bits(), Ordering::Relaxed);
        Ok(())
    }
    pub fn pause(&self, paused: bool) {
        if let Some(deadline) = &self.options.io_deadline {
            deadline.pause(paused || self.options.poster);
        }
        self.shared
            .transport
            .paused
            .store(paused, Ordering::Release);
        self.shared.signal();
    }
    /// Advance time using the latest complete PCM position without waiting for the mixer.
    pub fn tick(&mut self, elapsed: Duration) {
        let transport = &self.shared.transport;
        let mut state = self.shared.state.lock().unwrap();
        if self.options.poster
            || state.terminal.is_some()
            || transport.paused.load(Ordering::Acquire)
        {
            return;
        }
        let Some(info) = &state.info else {
            return;
        };
        let end = info.duration;
        if info.audio_sample_rate.is_none() {
            self.clock_source = ClockSource::Session;
        }
        match self.clock_source {
            ClockSource::WaitingForAudio => {}
            ClockSource::Soundtrack => {
                // Drain publishes after the final PCM position. Start charging
                // session time on the next tick so this interval only counts once.
                let drained = transport.audio_drained.load(Ordering::Acquire);
                self.position = f64::from_bits(transport.position_bits.load(Ordering::Acquire));
                if drained {
                    self.clock_source = ClockSource::Session;
                }
            }
            ClockSource::Session => {
                self.position += elapsed.as_secs_f64() * f64::from(self.options.rate);
            }
        }
        if let Some(end) = end {
            self.position = self.position.min(end);
        }
        if state.eof
            && state.frames.is_empty()
            && end.is_some_and(|end| self.position >= end)
            && self.clock_source == ClockSource::Session
        {
            state.terminal = Some(VideoTerminal::Completed);
        }
        state.position = self.position;
        drop(state);
        self.shared.signal();
        self.reap();
    }
    pub fn take_frame(&mut self) -> Option<VideoFrameLease> {
        let mut state = self.shared.state.lock().unwrap();
        let mut frame = None;
        while state
            .frames
            .front()
            .is_some_and(|frame| self.options.poster || frame.frame.pts <= self.position)
        {
            if frame.is_some() {
                reel_core::profile::count(reel_core::profile::Phase::VideoDropped);
            }
            frame = state.frames.pop_front();
        }
        self.next_frame_pts = state
            .frames
            .front()
            .filter(|_| {
                self.clock_source != ClockSource::WaitingForAudio
                    || state
                        .info
                        .as_ref()
                        .is_some_and(|info| info.audio_sample_rate.is_none())
            })
            .map(|next| next.frame.pts);
        drop(state);
        if frame.is_some() {
            reel_core::profile::count(reel_core::profile::Phase::VideoSelected);
            self.shared.signal();
        }
        frame
    }
    /// Estimated host delay to the next queued picture, sampled by [`Self::take_frame`].
    /// PCM consumption remains authoritative when the host selects a picture.
    pub fn next_frame_after(&self) -> Option<Duration> {
        let pts = self.next_frame_pts?;
        let transport = &self.shared.transport;
        if self.options.poster
            || transport.paused.load(Ordering::Acquire)
            || transport.cancelled.load(Ordering::Acquire)
        {
            return None;
        }
        let delay = (pts - self.position) / f64::from(self.options.rate);
        let remaining = Duration::try_from_secs_f64(delay).ok()?;
        // PCM time advances in blocks. Recheck a near deadline without spinning
        // when the mixer has yet to consume the remaining samples.
        Some(remaining.max(Duration::from_millis(1)))
    }
    pub fn terminal(&self) -> Option<VideoTerminal> {
        self.shared.state.lock().unwrap().terminal.clone()
    }
    pub fn stop(&mut self) {
        self.finish(VideoTerminal::Stopped);
    }
    pub fn cancel(&mut self) {
        self.finish(VideoTerminal::Cancelled);
    }
    fn finish(&mut self, result: VideoTerminal) {
        let Some(cancel_source) = self.cancel_source.take() else {
            return;
        };
        // Close publication before interrupting a read that may unblock the worker.
        {
            let mut state = self.shared.state.lock().unwrap();
            self.shared
                .transport
                .cancelled
                .store(true, Ordering::Release);
            state.terminal.get_or_insert(result);
            state.frames.clear();
            state.audio = None;
        }
        if let Some(deadline) = &self.options.io_deadline {
            deadline.clear();
        }
        cancel_source();
        self.shared.signal();
        self.shared.wake.wake();
        self.reap();
    }
    fn reap(&mut self) {
        if self.worker.as_ref().is_some_and(|w| w.is_finished()) {
            let _ = self.worker.take().unwrap().join();
        }
    }
    pub fn worker_finished(&mut self) -> bool {
        self.reap();
        self.worker.is_none()
    }
}
impl Drop for VideoPlayback {
    fn drop(&mut self) {
        self.cancel(); /* detached worker owns cleanup until its cancelled read returns */
    }
}

#[cfg(test)]
mod readiness_tests;
