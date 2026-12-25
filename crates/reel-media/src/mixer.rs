use crate::maintenance::{
    AudioReclaimService, DeferredRenderer, Job, RetirementSignal, ServiceShared, SourceOwner,
};
use crate::{AudioError, AudioErrorKind, AudioFormat, AudioGroup, PcmFill};
use reel_audio::{
    AudioManager, AudioManagerSettings, Decibels, Frame, Tween,
    backend::{Backend, Renderer},
    info::Info,
    sound::{
        EndPosition, PlaybackPosition, PlaybackState, Region, Sound, SoundData,
        static_sound::{
            QueuedStaticSound, StaticSoundData, StaticSoundHandle, StaticSoundQueue,
            StaticSoundSettings,
        },
    },
    track::{MainTrackBuilder, TrackBuilder, TrackHandle},
};
use reel_core::{
    audio::{AudioLoopRegion, AudioRate, ContentRate},
    budget::{BudgetPool, Domain},
    result::{RejectCode, RejectReason, Rejected},
};
use std::{
    alloc::Layout,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
mod stream;
pub use stream::DecodeLimits;

// The output receives its fill once. A mixer closed before that point
// still owns the unused renderer and hands both to the reclaim worker.
pub(crate) struct Bridge(Option<Renderer>);
impl Backend for Bridge {
    type Settings = u32;
    type Error = AudioError;
    fn setup(sample_rate: u32, _: usize) -> Result<(Self, u32), AudioError> {
        Ok((Self(None), sample_rate))
    }
    fn start(&mut self, renderer: Renderer) -> Result<(), AudioError> {
        self.0 = Some(renderer);
        Ok(())
    }
}
/// Fixed capacities for one native mixer, established before output starts.
#[derive(Clone, Copy, Debug)]
pub struct MixerLimits {
    /// Concurrent voices across all buses, including video soundtracks.
    pub max_sounds: usize,
    /// Pending segments per voice, excluding the current one. Must be positive.
    pub max_queued_segments: usize,
    /// Frames in each internal processing buffer.
    pub internal_buffer_frames: usize,
}
impl Default for MixerLimits {
    fn default() -> Self {
        Self {
            max_sounds: 64,
            max_queued_segments: 64,
            internal_buffer_frames: 128,
        }
    }
}

/// Static PCM or a bounded stream window. Its storage stays live until
/// the last playback or decoding owner releases the frames.
#[derive(Debug)]
pub struct DecodedSound {
    data: StaticSoundData,
    budget: Arc<Residency>,
    control: Option<std::sync::Weak<stream::Control>>,
}
/// The final reference returns the PCM allocation to the shared pool.
#[derive(Debug)]
struct Residency {
    pool: BudgetPool,
    bytes: u64,
}
impl Residency {
    fn new(pool: BudgetPool, bytes: u64) -> Result<Self, RejectReason> {
        pool.try_reserve(Domain::Media, bytes)?;
        Ok(Self { pool, bytes })
    }
}
impl Drop for Residency {
    fn drop(&mut self) {
        self.pool.release(Domain::Media, self.bytes);
    }
}
/// The original sample rate and PCM allocation returned on rejection.
pub type DecodedSoundRequest = (u32, Vec<Frame>);
impl DecodedSound {
    fn prepare_for(&self, host: &Arc<crate::maintenance::ServiceShared>) -> bool {
        self.control
            .as_ref()
            .and_then(std::sync::Weak::upgrade)
            .is_none_or(|control| {
                control.bind_host(host);
                control.prepared()
            })
    }
    /// Adopt interleaved stereo frames without copying or converting their storage.
    pub fn new(
        sample_rate_hz: u32,
        frames: Vec<Frame>,
        pool: &BudgetPool,
    ) -> Result<Self, Rejected<DecodedSoundRequest>> {
        let storage = if sample_rate_hz == 0 || frames.is_empty() {
            Err(RejectReason::invalid("empty PCM or zero sample rate"))
        } else {
            Residency::new(
                pool.clone(),
                (frames.capacity() * size_of::<Frame>()) as u64,
            )
        };
        let budget = match storage {
            Ok(storage) => Arc::new(storage),
            Err(reason) => {
                return Err(Rejected {
                    request: (sample_rate_hz, frames),
                    reason,
                });
            }
        };
        Ok(Self {
            data: StaticSoundData {
                sample_rate: sample_rate_hz,
                frames: frames.into(),
                settings: StaticSoundSettings::default(),
                slice: None,
            },
            control: None,
            budget,
        })
    }
    /// Set initial gain before admission; no first-buffer volume race.
    pub fn with_volume_db(mut self, db: f32) -> Self {
        self.data.settings.volume = Decibels(db.max(Decibels::SILENCE.0)).into();
        self
    }
    pub fn with_pan(mut self, pan: f32) -> Self {
        self.data.settings.panning = reel_audio::Panning(pan).into();
        self
    }
    /// Set bounded content speed before admission without changing PCM ownership.
    pub fn with_playback_rate(mut self, rate: f64) -> Result<Self, AudioError> {
        validate_rate(rate)?;
        self.data.settings.playback_rate = rate.into();
        Ok(self)
    }
    pub fn with_fade_in(mut self, duration: Duration) -> Self {
        self.data.settings.fade_in_tween = (!duration.is_zero()).then(|| tween(duration));
        self
    }
    /// Resolve the initial position, exclusive endpoint and loop after decoding.
    /// The transport uses frame indices and retains the same PCM allocation.
    pub fn with_playback(
        mut self,
        start: Duration,
        end: Option<Duration>,
        loop_region: Option<AudioLoopRegion>,
    ) -> Result<Self, AudioError> {
        let frames = self.data.num_frames();
        let sample_rate = f64::from(self.data.sample_rate);
        let frame = |time: Duration| (time.as_secs_f64() * sample_rate).round() as usize;
        let frames = if let Some(end) = end {
            let end = frame(end);
            if end == 0 || end > frames {
                return Err(AudioError::new(
                    AudioErrorKind::InvalidRequest,
                    "audio end must fit within the source and include at least one frame",
                ));
            }
            // Keep absolute source positions and share the original PCM backing.
            self.data.slice = Some((0, end));
            end
        } else {
            frames
        };
        self.data.settings.loop_region = if let Some(region) = loop_region {
            let from = frame(region.start);
            let to = region.end.map_or(frames, frame);
            if from >= to || to > frames {
                return Err(AudioError::new(
                    AudioErrorKind::InvalidRequest,
                    "audio loop must fit within the playback end and contain at least one frame",
                ));
            }
            Some(Region {
                start: PlaybackPosition::Samples(from),
                end: if region.end.is_none() && end.is_none() {
                    EndPosition::EndOfAudio
                } else {
                    EndPosition::Custom(PlaybackPosition::Samples(to))
                },
            })
        } else {
            None
        };
        self.seek(start);
        Ok(self)
    }
    /// Update a decoded sound before admission without copying or decoding PCM.
    pub fn seek(&mut self, position: Duration) -> Duration {
        let bounds = PlaybackBounds::new(self);
        let frame = bounds.frame(position);
        self.data.settings.start_position = PlaybackPosition::Samples(frame);
        if let Some(control) = self.control.as_ref().and_then(std::sync::Weak::upgrade) {
            control.seek(frame);
        }
        bounds.time(frame)
    }
    /// The resolved content start, including frame quantization and loop wrapping.
    pub fn start_position(&self) -> Duration {
        let seconds = match self.data.settings.start_position {
            PlaybackPosition::Seconds(seconds) => seconds,
            PlaybackPosition::Samples(frame) => frame as f64 / f64::from(self.data.sample_rate),
        };
        Duration::from_secs_f64(seconds)
    }
    pub(crate) fn volume_db(&self) -> f32 {
        let reel_audio::Value::Fixed(value) = self.data.settings.volume;
        value.0
    }
    /// Loop the decoded region using Kira's transport, without duplicating PCM.
    pub fn looping(mut self) -> Self {
        self.data = self.data.loop_region(..);
        self
    }
    pub fn resident_bytes(&self) -> u64 {
        self.budget.bytes
    }
}
struct QueuedData {
    data: StaticSoundData,
    budget: Arc<Residency>,
    capacity: usize,
}
impl SoundData for QueuedData {
    type Error = ();
    type Handle = (StaticSoundHandle, StaticSoundQueue);
    fn into_sound(self) -> Result<(Box<dyn Sound>, Self::Handle), ()> {
        let (sound, handle, queue) = self.data.into_sound_with_queue(self.capacity, self.budget);
        Ok((sound, (handle, queue)))
    }
}

// Only control commands and worker teardown touch this endpoint. Kira's
// render callback owns the other halves of the two lock-free rings.
struct Voice {
    queue: StaticSoundQueue,
    reclaim: Arc<ServiceShared>,
}
impl Voice {
    fn reclaim_unused(&mut self, limit: usize) -> ReclaimProgress {
        let mut count = 0;
        while count < limit {
            match self
                .reclaim
                .transfer(|| self.queue.take_retired().map(Job::Segment))
            {
                Ok(true) => count += 1,
                Ok(false) => {
                    return ReclaimProgress {
                        transferred_sounds: count,
                        needs_maintenance: false,
                    };
                }
                Err(()) => break,
            }
        }
        ReclaimProgress {
            transferred_sounds: count,
            needs_maintenance: true,
        }
    }
}
type Endpoint = Arc<std::sync::Mutex<Option<Voice>>>;

struct ObservedData<D>(D, Arc<RetirementSignal>, Option<Endpoint>);
struct ObservedSound {
    // The Sound and its PCM must drop before the live source count decreases.
    sound: Box<dyn Sound>,
    signal: Arc<RetirementSignal>,
    endpoint: Option<Endpoint>,
    _source: SourceOwner,
}
impl<D: SoundData> SoundData for ObservedData<D> {
    type Error = D::Error;
    type Handle = D::Handle;
    fn into_sound(self) -> Result<(Box<dyn Sound>, D::Handle), D::Error> {
        let (sound, handle) = self.0.into_sound()?;
        Ok((
            Box::new(ObservedSound {
                sound,
                _source: SourceOwner::new(&self.1),
                signal: self.1,
                endpoint: self.2,
            }),
            handle,
        ))
    }
}
impl Drop for ObservedSound {
    fn drop(&mut self) {
        // The worker takes pending and unread segments even if the host still
        // holds a stopped playback handle. Release the lock before dropping PCM.
        if let Some(endpoint) = &self.endpoint {
            let voice = endpoint.lock().unwrap().take();
            drop(voice);
        }
    }
}
impl Sound for ObservedSound {
    fn on_start_processing(&mut self) {
        self.sound.on_start_processing();
    }
    fn process(&mut self, out: &mut [Frame], dt: f64, info: &Info) {
        self.sound.process(out, dt, info);
    }
    fn finished(&self) -> bool {
        let finished = self.sound.finished();
        if finished {
            self.signal.observed.store(true, Ordering::Release);
        }
        finished
    }
}

/// Segment slots per playback. Bounds cover both the current and incoming segments.
struct PlaybackSlots {
    incoming: usize,
    bounds: usize,
}
impl PlaybackSlots {
    fn new(incoming: usize) -> Option<Self> {
        let bounds = incoming.checked_add(1)?;
        // The retire ring and the cursor history both include the current item.
        Layout::array::<QueuedStaticSound>(bounds).ok()?;
        Layout::array::<(u64, PlaybackBounds)>(bounds).ok()?;
        Some(Self { incoming, bounds })
    }
}

/// Kira native handles stay private to this adapter. Capacity and all control
/// allocations are established before real-time consumption starts.
pub(crate) struct MixerControl {
    pub groups: Vec<TrackHandle>,
    pub manager: AudioManager<Bridge>,
}
/// One native output mixer. Playback handles own their individual queues.
pub struct KiraMixer {
    control: Option<MixerControl>,
    signal: Arc<RetirementSignal>,
    max_sounds: usize,
    playback_slots: PlaybackSlots,
    reclaim_cursor: usize,
}
/// A count of pure ownership transfers. Destruction/budget return is asynchronous.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReclaimProgress {
    /// Sounds and consumed queue segments sent to the worker.
    pub transferred_sounds: usize,
    /// More work may remain after reaching the transfer quota or queue capacity.
    pub needs_maintenance: bool,
}
impl Drop for KiraMixer {
    fn drop(&mut self) {
        self.signal.shared.close_control(Job::Manager(
            self.control.take().unwrap(),
            self.signal.clone(),
        ));
    }
}
impl KiraMixer {
    fn has_sound_capacity(&self) -> bool {
        self.signal.shared.accepting()
            && self.control.as_ref().is_some_and(|control| {
                control
                    .groups
                    .iter()
                    .map(TrackHandle::num_sounds)
                    .sum::<usize>()
                    < self.max_sounds
            })
    }
    /// Whether the mixer currently has room for a video audio stream.
    #[cfg(feature = "video")]
    pub fn can_play_video_audio(&self) -> bool {
        self.has_sound_capacity()
    }
    /// Stream PCM shares the same output, buses and off-callback reclamation as
    /// static sounds. The stream owner handles transport and terminal delivery.
    #[cfg(feature = "video")]
    pub fn play_video_audio(
        &mut self,
        group: AudioGroup,
        sound: crate::video::StreamSoundData,
    ) -> Result<(), AudioError> {
        if !self.has_sound_capacity() {
            return Err(AudioError::new(
                AudioErrorKind::InvalidRequest,
                "audio mixer capacity exhausted",
            ));
        }
        let control = self.control.as_mut().expect("owned manager");
        control.groups[group as usize]
            .play(ObservedData(sound, self.signal.clone(), None))
            .map_err(|_| {
                AudioError::new(
                    AudioErrorKind::InvalidRequest,
                    "audio mixer capacity exhausted",
                )
            })
    }
    /// Open a mixer if the output has room for its manager and renderer.
    pub fn new(
        format: &AudioFormat,
        limits: MixerLimits,
        service: &AudioReclaimService,
    ) -> Result<Self, AudioError> {
        format.validate()?;
        let invalid_limits = || {
            AudioError::new(
                AudioErrorKind::InvalidRequest,
                "invalid Kira resource/buffer limits",
            )
        };
        if limits.max_sounds == 0
            || limits.max_queued_segments == 0
            || limits.internal_buffer_frames == 0
            || Layout::array::<Frame>(limits.internal_buffer_frames).is_err()
            // Kira publishes a two-word arena key and the boxed sound in one slot.
            || Layout::array::<([usize;2],Box<dyn Sound>)>(limits.max_sounds).is_err()
        {
            return Err(invalid_limits());
        }
        let playback_slots =
            PlaybackSlots::new(limits.max_queued_segments).ok_or_else(invalid_limits)?;
        let signal = service.reserve_generation()?;
        let manager = AudioManager::<Bridge>::new(AudioManagerSettings {
            backend_settings: format.sample_rate_hz,
            capacities: reel_audio::Capacities {
                sub_track_capacity: AudioGroup::ALL.len(),
            },
            main_track_builder: MainTrackBuilder::new().sound_capacity(0),
            internal_buffer_size: limits.internal_buffer_frames,
        })?;
        let mut control = MixerControl {
            groups: Vec::with_capacity(AudioGroup::ALL.len()),
            manager,
        };
        for _ in AudioGroup::ALL {
            let track = control
                .manager
                .add_sub_track(
                    TrackBuilder::new()
                        .sound_capacity(limits.max_sounds)
                        .sub_track_capacity(0),
                )
                .map_err(|_| {
                    AudioError::new(AudioErrorKind::InvalidRequest, "group track capacity")
                })?;
            control.groups.push(track);
        }
        signal.shared.open_control();
        Ok(Self {
            control: Some(control),
            signal,
            max_sounds: limits.max_sounds,
            playback_slots,
            reclaim_cursor: 0,
        })
    }
    /// Transfer the renderer to the output exactly once.
    pub fn take_fill(&mut self) -> Option<PcmFill> {
        let renderer = self.control.as_mut()?.manager.backend_mut().0.take()?;
        Some(DeferredRenderer::into_fill(renderer, self.signal.clone()))
    }
    /// Transfer up to the requested number of completed sounds without blocking.
    pub fn reclaim_unused(&mut self, limit: usize) -> ReclaimProgress {
        let groups = &mut self.control.as_mut().unwrap().groups;
        let mut empty = 0;
        let mut count = 0;
        while count < limit.min(self.max_sounds) && empty < groups.len() {
            let slot = self.reclaim_cursor;
            self.reclaim_cursor = (slot + 1) % groups.len();
            match self
                .signal
                .shared
                .transfer(|| groups[slot].try_take_unused_sound().map(Job::Sound))
            {
                Ok(true) => {
                    count += 1;
                    empty = 0;
                }
                Ok(false) => empty += 1,
                Err(()) => break,
            }
        }
        ReclaimProgress {
            transferred_sounds: count,
            needs_maintenance: empty < groups.len(),
        }
    }
    /// Start an effect or return the unaccepted request intact.
    pub fn play(&mut self, sound: DecodedSound) -> Result<Playback, Rejected<DecodedSound>> {
        self.play_in(AudioGroup::Effects, sound)
    }
    pub fn set_group_volume_db(
        &mut self,
        group: Option<AudioGroup>,
        db: f32,
        duration: Duration,
    ) -> Result<(), AudioError> {
        let db = validate_db(db)?;
        let control = self.control.as_mut().expect("owned manager");
        match group {
            Some(group) => control.groups[group as usize].set_volume(db, tween(duration)),
            None => control.manager.main_track().set_volume(db, tween(duration)),
        }
        Ok(())
    }
    pub fn play_in(
        &mut self,
        group: AudioGroup,
        sound: DecodedSound,
    ) -> Result<Playback, Rejected<DecodedSound>> {
        self.play_in_mode(group, sound, false)
    }
    pub(crate) fn play_in_mode(
        &mut self,
        group: AudioGroup,
        sound: DecodedSound,
        held: bool,
    ) -> Result<Playback, Rejected<DecodedSound>> {
        let signal = self.signal.clone();
        let reject = |request| Rejected {
            request,
            reason: RejectReason::new(RejectCode::Busy, "audio mixer capacity exhausted"),
        };
        if !sound.prepare_for(&signal.shared) {
            return Err(reject(sound));
        }
        if !self.has_sound_capacity() {
            return Err(reject(sound));
        }
        let bounds = PlaybackBounds::new(&sound);
        let control = self.control.as_mut().expect("owned manager");
        let endpoint = Arc::new(std::sync::Mutex::new(None));
        let data = QueuedData {
            data: sound.data.clone(),
            budget: sound.budget.clone(),
            capacity: self.playback_slots.incoming,
        };
        match control.groups[group as usize].play(ObservedData(
            data,
            signal.clone(),
            Some(endpoint.clone()),
        )) {
            Ok((handle, queue)) => {
                if !held {
                    queue.start();
                }
                *endpoint.lock().unwrap() = Some(Voice {
                    queue,
                    reclaim: signal.shared.clone(),
                });
                let mut history =
                    std::collections::VecDeque::with_capacity(self.playback_slots.bounds);
                history.push_back((0, bounds));
                let playback = Playback {
                    handle,
                    bounds: history,
                    endpoint,
                    stop_request: None,
                    paused: false,
                    output_suspended: false,
                };
                playback.sync_decode();
                Ok(playback)
            }
            Err(_) => Err(reject(sound)),
        }
    }
}
/// Small transport metadata; never retains a second PCM allocation.
struct PlaybackBounds {
    sample_rate: u32,
    frames: usize,
    loop_region: Option<(usize, usize)>,
    source: Option<Arc<reel_audio::sound::static_sound::StreamStatus>>,
    source_loop_end: bool,
    explicit_end: bool,
    control: Option<std::sync::Weak<stream::Control>>,
}
impl PlaybackBounds {
    fn new(sound: &DecodedSound) -> Self {
        let data = &sound.data;
        Self {
            control: sound.control.clone(),
            sample_rate: data.sample_rate,
            frames: data.num_frames(),
            source: match &data.frames {
                reel_audio::sound::static_sound::FrameStorage::Stream(source) => source.status(),
                _ => None,
            },
            source_loop_end: data
                .settings
                .loop_region
                .is_some_and(|r| matches!(r.end, EndPosition::EndOfAudio)),
            explicit_end: data.slice.is_some(),
            loop_region: data.settings.loop_region.map(|region| {
                let from = region.start.into_samples(data.sample_rate);
                let to = match region.end {
                    EndPosition::EndOfAudio => data.num_frames(),
                    EndPosition::Custom(end) => end.into_samples(data.sample_rate),
                };
                (from, to)
            }),
        }
    }
    fn frame(&self, position: Duration) -> usize {
        let frame = (position.as_secs_f64() * f64::from(self.sample_rate)).round() as usize;
        let frames = self.frames.min(
            self.source
                .as_ref()
                .cloned()
                .map_or(self.frames, |s| s.len()),
        );
        let region = self
            .loop_region
            .map(|(from, to)| (from, if self.source_loop_end { frames } else { to }));
        match region {
            Some((from, to)) if from >= to => frames,
            Some((from, to)) if frame >= to => from + (frame - from) % (to - from),
            Some(_) => frame,
            None => frame.min(frames),
        }
    }
    fn time(&self, frame: usize) -> Duration {
        Duration::from_secs_f64(frame as f64 / f64::from(self.sample_rate))
    }
    fn error(&self) -> Option<String> {
        let source = self.source.as_ref()?;
        if let Some(error) = source.error() {
            return Some(error);
        }
        let length = source.len();
        if length != usize::MAX
            && (self.explicit_end && self.frames > length
                || self.loop_region.is_some_and(|(from, to)| {
                    from >= length || !self.source_loop_end && to > length
                }))
        {
            return Some("audio interval exceeds the actual source end".into());
        }
        None
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum StopRequest {
    Fade,
    Immediate,
}

/// Control wrapper; state/position describe content consumption, not device presentation.
pub struct Playback {
    handle: StaticSoundHandle,
    bounds: std::collections::VecDeque<(u64, PlaybackBounds)>,
    endpoint: Endpoint,
    stop_request: Option<StopRequest>,
    paused: bool,
    output_suspended: bool,
}
impl Playback {
    /// Release the prepared initial batch.
    pub fn start(&self) -> bool {
        if self.is_stopping() || self.is_stopped() {
            return false;
        }
        let guard = self.endpoint.lock().unwrap();
        let Some(voice) = guard.as_ref() else {
            return false;
        };
        voice.queue.start();
        self.sync_decode();
        true
    }
    /// Reserve the next logical segment before its decode completes.
    pub fn announce(&self, index: u64) -> Result<(), AudioError> {
        let ended = || AudioError::new(AudioErrorKind::InvalidRequest, "audio has ended");
        if self.is_stopping() || self.is_stopped() {
            return Err(ended());
        }
        self.endpoint
            .lock()
            .unwrap()
            .as_ref()
            .ok_or_else(ended)?
            .queue
            .announce(index)
            .map_err(|_| ended())
    }
    /// Transfer a prepared segment or return its PCM unchanged under backpressure.
    pub fn queue(&mut self, index: u64, sound: DecodedSound) -> Result<(), Rejected<DecodedSound>> {
        let mut endpoint = self.endpoint.lock().unwrap();
        let Some(voice) = endpoint
            .as_mut()
            .filter(|_| !self.is_stopping() && !self.is_stopped())
        else {
            return Err(Rejected {
                request: sound,
                reason: RejectReason::new(RejectCode::InvalidRequest, "audio has ended"),
            });
        };
        let reject = |request| Rejected {
            request,
            reason: RejectReason::new(RejectCode::Busy, "audio queue capacity exhausted"),
        };
        let current = self.handle.queue_cursor().0;
        if current != 0
            && voice
                .reclaim_unused(self.bounds.capacity())
                .needs_maintenance
        {
            return Err(reject(sound));
        }
        while self.bounds.front().is_some_and(|(item, _)| *item < current) {
            self.bounds.pop_front();
        }
        if self.bounds.len() == self.bounds.capacity() || !sound.prepare_for(&voice.reclaim) {
            return Err(reject(sound));
        }
        let bounds = PlaybackBounds::new(&sound);
        let item = QueuedStaticSound {
            index,
            data: sound.data,
            retention: Some(sound.budget.clone()),
        };
        if let Err(item) = voice.queue.push(item) {
            return Err(reject(DecodedSound {
                data: item.data,
                ..sound
            }));
        }
        self.bounds.push_back((index, bounds));
        self.sync_decode();
        Ok(())
    }

    /// Move consumed segments to the reclaim worker while a later segment plays.
    /// The activity service calls this during maintenance. Direct mixer hosts
    /// can also call it between appends to release old segments promptly.
    pub fn reclaim_unused(&self, limit: usize) -> ReclaimProgress {
        if self.bounds.len() > 1 || self.bounds.front().is_some_and(|(index, _)| *index != 0) {
            if let Some(voice) = self.endpoint.lock().unwrap().as_mut() {
                return voice.reclaim_unused(limit);
            }
        }
        ReclaimProgress {
            transferred_sounds: 0,
            needs_maintenance: false,
        }
    }

    pub(crate) fn is_stopping(&self) -> bool {
        self.stop_request.is_some()
    }
    pub(crate) fn suspend_decode(&mut self, suspended: bool) {
        self.output_suspended = suspended;
        self.sync_decode();
    }
    fn output_enabled(&self) -> bool {
        !self.paused
            && !self.output_suspended
            && self.stop_request != Some(StopRequest::Immediate)
            && self.handle.queue_started()
    }
    fn sync_decode(&self) -> (u64, f64) {
        let cursor = self.handle.queue_cursor();
        let active = self.output_enabled() && !self.is_stopped();
        for (index, bounds) in &self.bounds {
            if let Some(control) = bounds.control.as_ref().and_then(std::sync::Weak::upgrade) {
                control.mode(active && *index == cursor.0, active && *index > cursor.0);
            }
        }
        cursor
    }
    /// A worker error or interval invalidated when an unknown source reaches EOF.
    pub fn error(&self) -> Option<String> {
        let current = self.queue_cursor().0;
        self.bounds
            .iter()
            .find(|(item, _)| *item == current)?
            .1
            .error()
    }
    pub(crate) fn prepared(&self) -> Result<bool, String> {
        let mut ready = true;
        for (_, bounds) in &self.bounds {
            if let Some(control) = bounds.control.as_ref().and_then(std::sync::Weak::upgrade) {
                ready &= control.prepared();
            }
            if let Some(error) = bounds.error() {
                return Err(error);
            }
        }
        Ok(ready)
    }
    /// Synchronize streaming decoders and return their segment and source position.
    pub fn queue_cursor(&self) -> (u64, f64) {
        self.sync_decode()
    }
    /// Coherent source cursor and rate ramp, including unapplied control commands.
    pub fn snapshot(&self) -> (u64, f64, AudioRate) {
        let state = self.handle.playback();
        (
            state.item,
            state.position,
            AudioRate {
                value: state.rate.0,
                target: state.rate_target.0,
                remaining: state.rate_remaining,
            },
        )
    }
    pub fn position_seconds(&self) -> f64 {
        self.handle.position()
    }
    /// Sample this transport's latest peak before bus mixing. Held, paused,
    /// suspended and stopped playbacks report silence immediately.
    pub fn level(&self) -> f32 {
        if !self.output_enabled() {
            return 0.;
        }
        self.handle.level()
    }
    /// Seek the existing transport through a coalesced command slot.
    pub fn seek(&mut self, position: Duration) -> Duration {
        if self.is_stopped() {
            return Duration::from_secs_f64(self.position_seconds());
        }
        let current = self.queue_cursor().0;
        let bounds = &self
            .bounds
            .iter()
            .find(|(item, _)| *item == current)
            .expect("current transport metadata")
            .1;
        let position = bounds.time(bounds.frame(position));
        if let Some(control) = bounds.control.as_ref().and_then(std::sync::Weak::upgrade) {
            control.seek(bounds.frame(position));
        }
        self.handle.seek_to(position.as_secs_f64());
        position
    }
    pub fn is_stopped(&self) -> bool {
        self.handle.state() == PlaybackState::Stopped
    }
    /// Coalesced Kira command slots; never competes for the bounded play queue.
    pub fn set_volume_db(&mut self, db: f32, duration: Duration) -> Result<(), AudioError> {
        let db = validate_db(db)?;
        self.handle.set_volume(db, tween(duration));
        Ok(())
    }
    pub(crate) fn set_ducking_db(&mut self, db: f32, duration: Duration) -> Result<(), AudioError> {
        let db = validate_db(db)?;
        self.handle.set_ducking(Decibels(db), tween(duration));
        Ok(())
    }
    pub fn set_pan(&mut self, pan: f32, duration: Duration) -> Result<(), AudioError> {
        if !(-1.0..=1.0).contains(&pan) {
            return Err(AudioError::new(
                AudioErrorKind::InvalidRequest,
                "pan must be between -1 and 1",
            ));
        }
        self.handle.set_panning(pan, tween(duration));
        Ok(())
    }
    /// Change speed and pitch through the existing coalesced transport command.
    pub fn set_playback_rate(&mut self, rate: f64, duration: Duration) -> Result<(), AudioError> {
        validate_rate(rate)?;
        self.handle.set_playback_rate(rate, tween(duration));
        Ok(())
    }
    /// Reject further segments while allowing accepted PCM to play through the fade.
    pub fn fade_out(&mut self, duration: Duration) {
        if !self.is_stopping() {
            self.stop_request = Some(StopRequest::Fade);
            self.handle.stop(tween(duration));
        }
    }
    pub fn pause(&mut self) {
        if self.is_stopping() {
            self.stop();
            return;
        }
        self.paused = true;
        self.handle.pause(immediate());
        self.sync_decode();
    }
    pub fn resume(&mut self) {
        if self.is_stopping() {
            return;
        }
        self.paused = false;
        self.handle.resume(immediate());
        self.sync_decode();
    }
    /// Stop decoding immediately and override any pending fade on the renderer.
    pub fn stop(&mut self) {
        if self.stop_request == Some(StopRequest::Immediate) {
            return;
        }
        self.stop_request = Some(StopRequest::Immediate);
        self.handle.stop(immediate());
        self.sync_decode();
    }
}
fn validate_db(db: f32) -> Result<f32, AudioError> {
    if db.is_nan() || db == f32::INFINITY {
        return Err(AudioError::new(
            AudioErrorKind::InvalidRequest,
            "volume must not be NaN or positive infinity",
        ));
    }
    Ok(db.max(Decibels::SILENCE.0))
}
fn validate_rate(rate: f64) -> Result<(), AudioError> {
    ContentRate::try_from(rate)
        .map(|_| ())
        .map_err(|error| AudioError::new(AudioErrorKind::InvalidRequest, error))
}
fn immediate() -> Tween {
    tween(Duration::ZERO)
}
fn tween(duration: Duration) -> Tween {
    Tween {
        duration,
        ..Tween::default()
    }
}
