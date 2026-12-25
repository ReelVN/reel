//! Session media assembly. Audio and video share one output and resource service.
use crate::assets::{AssetStream, Assets, StreamControl};
use crate::worker::Worker;
use reel_core::{
    audio::AudioRate,
    budget::{BudgetCategory, BudgetPool, BudgetTicket, QueueLimits},
    identity::{Priority, ResourceVersion, Scope},
    result::RejectCode,
    wake::WakeSignal,
};
use reel_engine::{
    audio::{AudioQueueItem, AudioRequest},
    media::{MediaBackend, MediaCommand, MediaCompletion, MediaId, MediaResult, MediaRetirement},
};
use reel_media::*;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::Arc,
    time::Duration,
};

// Keep only the latest periodic state. The diagnostic thread owns transport IO;
// a slow reader cannot queue reports or make media maintenance wait for it.
#[cfg(feature = "profiling")]
static MEDIA_REPORT: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

#[cfg(all(
    feature = "profiling",
    any(feature = "window", target_os = "vita", test)
))]
pub(crate) fn take_profile_report() -> Option<String> {
    MEDIA_REPORT.try_lock().ok()?.take()
}

#[cfg(all(
    feature = "audio-output",
    any(
        target_os = "windows",
        target_os = "linux",
        target_os = "macos",
        target_os = "android"
    )
))]
mod platform;
#[cfg(all(
    feature = "audio-output",
    any(
        target_os = "windows",
        target_os = "linux",
        target_os = "macos",
        target_os = "android"
    )
))]
pub(crate) use platform::desktop_media;

/// Native media policy for one session, shared by audio and video.
#[derive(Clone, Debug)]
pub struct MediaOptions {
    /// Background codec selection; playback and content positions stay shared.
    pub decoder: Arc<dyn decode::AudioDecoderFactory>,
    /// Maximum total of audio entries, queued segments, movies and detached
    /// decoders awaiting retirement. A pending result still occupies its entry.
    pub max_items: u32,
    /// Concurrent mixer voices and the pending segment depth of each voice.
    pub mixer: MixerLimits,
    /// Total decoded PCM and decoder scratch held by this session.
    pub pcm_bytes: u64,
    /// Maximum decoded size eligible for static playback.
    pub static_pcm_threshold_bytes: u64,
    /// Target number of frames buffered per streaming decoder.
    pub stream_window_frames: usize,
    /// Byte limit per queue for player descriptors and output activity metadata.
    pub queue_bytes: u64,
    #[cfg(feature = "video")]
    pub video: video::VideoLimits,
    /// Worker-owned video decoding selected by the platform assembly.
    #[cfg(feature = "video")]
    pub video_decoder: Option<Arc<dyn reel_media::video::VideoDecoderFactory>>,
}
impl Default for MediaOptions {
    fn default() -> Self {
        Self {
            decoder: Arc::new(decode::SoftwareAudioDecoderFactory),
            max_items: 64,
            mixer: MixerLimits::default(),
            pcm_bytes: 256 << 20,
            static_pcm_threshold_bytes: 8 << 20,
            stream_window_frames: 16_384,
            queue_bytes: 64 << 20,
            #[cfg(feature = "video")]
            video: video::VideoLimits::default(),
            #[cfg(feature = "video")]
            video_decoder: {
                #[cfg(feature = "video-software")]
                {
                    Some(Arc::new(reel_media::video::SoftwareVideoDecoderFactory))
                }
                #[cfg(not(feature = "video-software"))]
                {
                    None
                }
            },
        }
    }
}

/// Work performed in one maintenance turn, independent of session capacity.
const MAINTENANCE_BATCH: usize = 64;

struct AudioUsage {
    items: usize,
    voices: usize,
}

struct Decode {
    id: MediaId,
    item: u64,
    reader: AssetStream,
    control: StreamControl,
    pool: BudgetPool,
    threshold: u64,
    window: usize,
}
struct Decoded {
    id: MediaId,
    item: u64,
    version: Option<ResourceVersion>,
    sound: Result<DecodedSound, String>,
}
mod track;
use track::{Entry, Phase};

mod output;
use output::{OutputDemand, SessionOutput};

/// A session-local backend. A custom host supplies AssetIo through Assets and
/// any AudioOutput; neither the engine nor this coordinator requires a window.
pub struct MediaPlayer {
    assets: Assets,
    options: MediaOptions,
    wake: WakeSignal,
    audio: SessionOutput,
    pcm: BudgetPool,
    descriptors: BudgetPool,
    #[cfg(feature = "video")]
    movies: video::Movies,
    worker: Worker<Decode, Decoded>,
    decoded: Vec<Decoded>,
    events: Vec<AudioActivityEvent>,
    entries: BTreeMap<MediaId, Entry>,
    playing: BTreeMap<u64, MediaId>,
    group_volume_targets: [f64; AudioGroup::ALL.len() + 1],
    cursor: Option<MediaId>,
    next: u64,
    closed: bool,
    suspended: bool,
    #[cfg(feature = "profiling")]
    profile_at: std::time::Instant,
}
impl MediaPlayer {
    /// Prepare a session and its output once. If the device is unavailable,
    /// silent content remains usable and audio requests report the error.
    pub fn new(
        assets: Assets,
        options: MediaOptions,
        wake: WakeSignal,
        create_output: impl FnOnce(WakeSignal) -> Result<Box<dyn AudioOutput>, String>,
    ) -> Self {
        let queue = QueueLimits {
            max_requests: options.max_items,
            max_bytes: options.queue_bytes,
        };
        let batch = MAINTENANCE_BATCH.min(options.max_items as usize);
        // Each decode may hold codec scratch and a PCM reservation at once.
        let pcm = BudgetPool::new(
            BudgetCategory::CpuOutput,
            QueueLimits {
                max_requests: options.max_items.saturating_mul(2),
                max_bytes: options.pcm_bytes,
            },
        );
        let decoder = options.decoder.clone();
        Self {
            audio: SessionOutput::new(&options, &wake, create_output),
            #[cfg(feature = "video")]
            movies: video::Movies::new(&options.video),
            assets,
            options,
            wake: wake.clone(),
            pcm,
            // Each item holds one source ticket. Each entry holds one more
            // for its body, and each nonempty queue one for all its slots.
            // A growing queue uses the incoming item's second ticket.
            descriptors: BudgetPool::new(
                BudgetCategory::CpuInput,
                QueueLimits {
                    max_requests: queue.max_requests.saturating_mul(2),
                    ..queue
                },
            ),
            worker: Worker::new(
                queue,
                wake,
                move |mut request: Decode, cancelled| {
                    let control = request.control.clone();
                    let cancel_control = control.clone();
                    let sound =
                        request
                            .reader
                            .open()
                            .map_err(|e| e.to_string())
                            .and_then(|length| {
                                DecodedSound::prepare(
                                    request.reader,
                                    length,
                                    request.pool,
                                    reel_media::DecodeLimits {
                                        io_deadline: Some(control.read_deadline()),
                                        static_threshold: request.threshold,
                                        window_frames: request.window,
                                    },
                                    Arc::new(move || cancel_control.cancel()),
                                    cancelled,
                                    decoder.as_ref(),
                                )
                            });
                    if sound.is_err() {
                        control.cancel();
                    }
                    Decoded {
                        id: request.id,
                        item: request.item,
                        version: control.version(),
                        sound,
                    }
                },
                |event| event.sound = Err("audio decode cancelled".into()),
            ),
            decoded: Vec::with_capacity(batch),
            events: Vec::with_capacity(batch),
            entries: BTreeMap::new(),
            playing: BTreeMap::new(),
            group_volume_targets: [1.; AudioGroup::ALL.len() + 1],
            cursor: None,
            next: 0,
            closed: false,
            suspended: false,
            #[cfg(feature = "profiling")]
            profile_at: std::time::Instant::now(),
        }
    }

    fn maintain_output(&mut self) {
        if !self.closed && !self.suspended {
            let mut demand = OutputDemand::default();
            for entry in self.entries.values() {
                let Some(media) = entry.voice() else {
                    continue;
                };
                if entry.started() && !entry.paused {
                    demand.active = true;
                    break;
                }
                if self
                    .audio
                    .service()
                    .and_then(|service| service.snapshot(media))
                    .is_some_and(|snapshot| snapshot.terminal.is_none())
                {
                    demand.dormant += 1;
                }
            }
            #[cfg(feature = "video")]
            if !demand.active {
                self.movies.add_output_demand(&mut demand);
            }
            self.audio.update(demand);
        }
        self.output_failure();
    }
    fn audio_usage(&self) -> AudioUsage {
        let mut items = self.entries.len();
        let mut voices = 0;
        for entry in self.entries.values() {
            items += entry.queue.len();
            voices += usize::from(!matches!(entry.phase, Phase::Done(_)));
        }
        AudioUsage { items, voices }
    }
    fn item_available(&self, audio: &AudioUsage) -> bool {
        let items = audio.items;
        #[cfg(feature = "video")]
        let items = items + self.movies.occupied();
        items < self.options.max_items as usize
    }
    fn free_voices(&self, audio: &AudioUsage) -> usize {
        let voices = audio.voices;
        #[cfg(feature = "video")]
        let voices = voices + self.movies.reserved_voices();
        self.options.mixer.max_sounds.saturating_sub(voices)
    }
    fn video_pending(&self) -> bool {
        #[cfg(feature = "video")]
        {
            self.movies.occupied() != 0
        }
        #[cfg(not(feature = "video"))]
        {
            false
        }
    }
    /// Decoded audio and codec scratch still charged to this session.
    pub fn pcm_usage(&self) -> reel_core::budget::BudgetUsage {
        self.pcm.usage()
    }
    #[cfg(feature = "profiling")]
    fn profile(&self, phase: &str) -> String {
        let report = self
            .audio
            .profile(phase, self.pcm.usage(), self.entries.len());
        #[cfg(feature = "video")]
        let report = {
            let mut report = report;
            self.movies.profile(phase, &mut report);
            report
        };
        report
    }
}
fn db(volume: f64) -> f32 {
    if volume == 0. {
        -60.0
    } else {
        (20. * volume.log10()) as f32
    }
}
fn media_result(terminal: AudioActivityTerminal) -> MediaResult {
    match terminal {
        AudioActivityTerminal::Completed { .. } => MediaResult::Completed,
        AudioActivityTerminal::Stopped { .. } => MediaResult::Stopped,
        AudioActivityTerminal::Cancelled => MediaResult::Cancelled,
        AudioActivityTerminal::Failed(error) => {
            MediaResult::Failed(format!("audio output: {error:?}"))
        }
    }
}
impl MediaBackend for MediaPlayer {
    #[cfg(feature = "video")]
    fn play_video(
        &mut self,
        request: reel_engine::video::VideoRequest,
        paused: bool,
    ) -> Result<MediaId, String> {
        self.admit_movie(reel_engine::video::VideoPlaybackState {
            position: request.start_position,
            request,
            paused,
            result: None,
        })
    }
    #[cfg(feature = "video")]
    fn hold_video(&mut self, id: MediaId, held: bool) {
        self.movies.hold(id, held);
    }
    #[cfg(feature = "video")]
    fn take_video_frame(&mut self, id: MediaId) -> Option<reel_ui::resources::ResourceLease> {
        self.movies.take_frame(id)
    }
    fn position(&self, id: MediaId) -> Option<Duration> {
        #[cfg(feature = "video")]
        if let Some(position) = self.movies.position(id) {
            return Some(position);
        }
        let entry = self.entries.get(&id)?;
        if let Some(media) = entry.voice() {
            let state = self.audio.service()?.snapshot(media)?;
            Some(Duration::from_secs_f64(state.position_seconds))
        } else {
            Some(entry.position())
        }
    }
    fn level(&self, id: MediaId) -> f32 {
        if let Some(media) = self.entries.get(&id).and_then(Entry::voice)
            && let Some(service) = self.audio.service()
        {
            return service.level(media);
        }
        0.
    }
    fn started(&self, id: MediaId) -> Result<bool, &'static str> {
        self.entries
            .get(&id)
            .map(Entry::started)
            .ok_or("audio startup requires a live audio transport")
    }
    fn playhead(&self, id: MediaId) -> Option<(&str, Duration, u64)> {
        #[cfg(feature = "video")]
        if let Some(source) = self.movies.source(id) {
            return Some((source, self.movies.position(id)?, 0));
        }
        self.entries.get(&id)?.playhead(&self.audio)
    }
    fn select_segment(&mut self, id: MediaId, item: u64, source: &str) -> bool {
        if item == 0 {
            return self.playhead(id).is_some_and(|(s, _, _)| s == source);
        }
        self.entries
            .get_mut(&id)
            .is_some_and(|entry| entry.select_segment(item, source, &mut self.worker))
    }
    fn play_audio(&mut self, request: AudioRequest, paused: bool) -> Result<MediaId, String> {
        if self.closed {
            return Err("audio session closed".into());
        }
        if !request.volume.is_finite() || request.volume < 0. {
            return Err("audio volume must be finite and nonnegative".into());
        }
        if !(-1.0..=1.0).contains(&request.pan) {
            return Err("audio pan must be between -1 and 1".into());
        }
        if !request.rate.is_valid() {
            return Err("audio rate and target must be finite and between 0.25 and 4".into());
        }
        let usage = self.audio_usage();
        if !self.item_available(&usage) || self.free_voices(&usage) == 0 {
            return Err("audio activity capacity exhausted".into());
        }
        self.audio.ready()?;
        let id = MediaId(self.next.checked_add(1).ok_or("audio identity exhausted")?);
        let entry = Entry::new(id, request, paused, &self.descriptors)?;
        self.next = id.0;
        self.entries.insert(id, entry);
        Ok(id)
    }
    fn audio_prepared(&self, id: MediaId) -> Result<bool, String> {
        self.entries
            .get(&id)
            .ok_or("audio preparation was cancelled")?
            .prepared()
    }
    fn same_music(&self, playing: MediaId, held: MediaId) -> bool {
        matches!((self.entries.get(&playing),self.entries.get(&held)),(Some(a),Some(b)) if a.same_music(b))
    }
    fn commit_audio(&mut self, id: MediaId) {
        if let Some(entry) = self.entries.get_mut(&id) {
            entry.commit();
        }
    }
    fn queue_audio(&mut self, id: MediaId, request: AudioQueueItem) -> Result<(), String> {
        if !self.item_available(&self.audio_usage()) {
            return Err("audio segment capacity exhausted".into());
        }
        let entry = self
            .entries
            .get_mut(&id)
            .ok_or("audio activity is no longer retained")?;
        // A held voice cannot consume anything until its entire initial
        // batch has entered the mixer. Never promise more than the ring fits.
        let limit = self
            .options
            .mixer
            .max_queued_segments
            .min(self.options.max_items.saturating_sub(1) as usize);
        let key = self.next.checked_add(1).ok_or("audio identity exhausted")?;
        entry.enqueue(request, key, limit, &self.descriptors, &mut self.audio)?;
        self.next = key;
        Ok(())
    }
    fn command(&mut self, id: MediaId, command: MediaCommand) -> Result<(), String> {
        #[cfg(feature = "video")]
        if let Some(result) = self.movies.command(id, command, self.suspended) {
            return result;
        }
        let Some(entry) = self.entries.get_mut(&id) else {
            return Ok(());
        };
        entry.command(command, &mut self.audio, &mut self.worker, self.suspended)?;
        self.maintain_output();
        Ok(())
    }
    fn duck_audio(&mut self, id: MediaId, gain: f64, duration: Duration) -> Result<(), String> {
        let entry = self
            .entries
            .get_mut(&id)
            .ok_or("audio duck target has ended")?;
        entry.duck(&mut self.audio, gain, duration)
    }
    fn group_volume(
        &mut self,
        group: Option<AudioGroup>,
        value: f64,
        duration: Duration,
    ) -> Result<(), String> {
        if self.closed {
            return Err("audio session closed".into());
        }
        if !value.is_finite() || value < 0. {
            return Err("audio volume must be finite and nonnegative".into());
        }
        self.audio.ready()?;
        self.audio
            .controls()
            .set_group_volume_db(group, db(value), duration)
            .map_err(|e| e.to_string())?;
        let index = group.map_or(AudioGroup::ALL.len(), |group| group as usize);
        self.group_volume_targets[index] = value;
        Ok(())
    }
    fn group_volume_target(&self, group: Option<AudioGroup>) -> Result<f64, &'static str> {
        if self.closed {
            return Err("audio session closed");
        }
        let index = group.map_or(AudioGroup::ALL.len(), |group| group as usize);
        Ok(self.group_volume_targets[index])
    }
    fn retire(&mut self, id: MediaId, reason: MediaRetirement) -> Option<MediaCompletion> {
        #[cfg(feature = "video")]
        if let Some(video) = self.movies.remove(id) {
            return Some(video.into_completion(reason.into()));
        }
        let position = self.retire_audio(id)?;
        Some(MediaCompletion::new(reason.into(), position))
    }
    fn maintain(&mut self, elapsed: Duration) {
        if self.closed {
            return;
        }
        #[cfg(feature = "profiling")]
        if self.profile_at.elapsed() >= Duration::from_secs(1) {
            self.profile_at = std::time::Instant::now();
            let _observer = reel_core::profile::Scope::new(reel_core::profile::Phase::Observer);
            let report = self.profile("playing");
            if let Ok(mut pending) = MEDIA_REPORT.try_lock() {
                *pending = Some(report);
            }
        }
        self.wake.acknowledge();
        self.output_failure();
        #[cfg(feature = "video")]
        self.maintain_video(elapsed);
        #[cfg(not(feature = "video"))]
        let _ = elapsed;
        self.maintain_tracks();
        self.maintain_output();
        self.audio.advance_close();
    }
    fn take_result(&mut self, id: MediaId) -> Option<MediaCompletion> {
        #[cfg(feature = "video")]
        if let Some(result) = self.movies.take_result(id) {
            return Some(result);
        }
        let std::collections::btree_map::Entry::Occupied(slot) = self.entries.entry(id) else {
            return None;
        };
        if !matches!(slot.get().phase, Phase::Done(_)) {
            return None;
        }
        let entry = slot.remove();
        let position = entry.position();
        let Phase::Done(result) = entry.phase else {
            unreachable!()
        };
        Some(MediaCompletion::new(result, position))
    }
    fn poll_after(&self) -> Option<Duration> {
        let active = self.audio.needs_poll()
            || self.video_pending()
            || !self.entries.is_empty()
            || (self.closed && !self.worker.is_idle())
            || self.pcm.usage().bytes != 0;
        if !active {
            return None;
        }
        if self.wake.is_pending() {
            return Some(Duration::ZERO);
        }
        let interval = Duration::from_millis(10);
        #[cfg(feature = "video")]
        let interval = self
            .movies
            .next_frame_after()
            .map_or(interval, |frame| frame.min(interval));
        Some(interval)
    }
    fn suspend(&mut self) {
        self.suspended = true;
        for entry in self.entries.values_mut() {
            entry.refresh_deadline(true);
        }
        #[cfg(feature = "video")]
        self.movies.set_suspended(true);
        self.audio.suspend();
        self.output_failure();
    }
    fn resume(&mut self) {
        self.suspended = false;
        for entry in self.entries.values_mut() {
            entry.refresh_deadline(false);
        }
        #[cfg(feature = "video")]
        self.movies.set_suspended(false);
        self.maintain_output();
    }
    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        #[cfg(feature = "video")]
        self.movies.close();
        while let Some(&id) = self.entries.keys().next() {
            self.retire_audio(id);
        }
        self.audio.close();
        #[cfg(feature = "profiling")]
        {
            if let Ok(mut pending) = MEDIA_REPORT.try_lock() {
                *pending = None;
            }
            let report = self.profile("stopped");
            let _ = std::io::Write::write_all(&mut std::io::stderr().lock(), report.as_bytes());
        }
    }
    fn poll_cleanup(&mut self) -> Result<bool, String> {
        if !self.closed {
            return Err("media cleanup requires close".into());
        }
        self.wake.acknowledge();
        self.resolve_decodes();
        #[cfg(feature = "video")]
        self.movies.reap();
        // Cancelled asset reads belong to the shared service. Waiting for its
        // global input pool would also wait for the replacement session's work.
        Ok(self.audio.poll_cleanup()?
            && self.pcm.usage().bytes == 0
            && !self.video_pending()
            && self.worker.is_idle())
    }
}
impl Drop for MediaPlayer {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
pub(crate) mod tests;

#[cfg(feature = "video")]
pub mod video;

#[cfg(all(test, feature = "video-software"))]
mod video_tests;
