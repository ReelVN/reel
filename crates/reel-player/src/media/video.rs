//! Video transport on the session's existing IO and audio devices.
use super::*;
use crate::assets::StreamControl;
use reel_core::{identity::ContentVersion, image::Yuv420Image};
use reel_engine::video::VideoPlaybackState;
use reel_media::video::{VideoOptions, VideoPlayback, VideoTerminal};
use reel_ui::resources::{OwnedResource, ResourceLease};

/// Memory and buffering policy for video decode within one session.
#[derive(Clone, Debug)]
pub struct VideoLimits {
    /// Total budget for decoded pictures, frame queue slots, frame descriptors and soundtrack buffers.
    pub decoded_bytes: u64,
    /// Maximum buffered pictures per decoder.
    pub queued_pictures: usize,
    /// Maximum buffered audio frames per soundtrack.
    pub queued_audio_frames: usize,
}
impl Default for VideoLimits {
    fn default() -> Self {
        Self {
            decoded_bytes: 64 << 20,
            queued_pictures: 3,
            queued_audio_frames: 8192,
        }
    }
}
pub(super) struct Movies {
    entries: BTreeMap<MediaId, Movie>,
    retiring: Vec<VideoPlayback>,
    budget: BudgetPool,
}
impl Movies {
    #[cfg(feature = "profiling")]
    pub(super) fn profile(&self, phase: &str, report: &mut String) {
        use std::fmt::Write;
        writeln!(
            report,
            "[reel-media] {phase} video={} retiring={} decoded={:?}",
            self.entries.len(),
            self.retiring.len(),
            self.budget.usage()
        )
        .expect("formatting media diagnostics");
    }
    pub(super) fn new(limits: &VideoLimits) -> Self {
        Self {
            entries: BTreeMap::new(),
            retiring: Vec::new(),
            budget: BudgetPool::new(
                BudgetCategory::CpuOutput,
                QueueLimits {
                    // Every picture and PCM ring has nonzero bytes; the byte budget
                    // bounds residency independently of variable picture sizes.
                    max_requests: u32::MAX,
                    max_bytes: limits.decoded_bytes,
                },
            ),
        }
    }
    pub(super) fn occupied(&self) -> usize {
        self.entries.len() + self.retiring.len()
    }

    pub(super) fn next_frame_after(&self) -> Option<Duration> {
        self.entries
            .values()
            .filter_map(|movie| movie.decoder.playback()?.next_frame_after())
            .min()
    }

    pub(super) fn reserved_voices(&self) -> usize {
        self.entries
            .values()
            .filter(|movie| movie.has_voice)
            .count()
    }

    pub(super) fn add_output_demand(&self, demand: &mut OutputDemand) {
        for movie in self.entries.values() {
            if movie
                .decoder
                .playback()
                .is_some_and(VideoPlayback::audio_pending)
            {
                if !movie.state.paused {
                    demand.active = true;
                    break;
                }
                demand.dormant += 1;
            }
        }
    }

    pub(super) fn set_suspended(&self, suspended: bool) {
        for movie in self.entries.values() {
            if let Some(playback) = movie.decoder.playback() {
                playback.pause(movie.state.paused || suspended);
            }
        }
    }

    pub(super) fn position(&self, id: MediaId) -> Option<Duration> {
        Some(self.entries.get(&id)?.state.position)
    }

    pub(super) fn snapshot(&self, id: MediaId) -> Option<VideoPlaybackState> {
        let movie = self.entries.get(&id)?;
        let mut state = movie.state.clone();
        if state.result.is_none() {
            state.result.clone_from(&movie.poster_result);
        }
        Some(state)
    }

    pub(super) fn take_frame(&mut self, id: MediaId) -> Option<ResourceLease> {
        self.entries.get_mut(&id)?.frame.take()
    }

    pub(super) fn command(
        &mut self,
        id: MediaId,
        command: MediaCommand,
        suspended: bool,
    ) -> Option<Result<(), String>> {
        Some(self.entries.get_mut(&id)?.command(command, suspended))
    }

    pub(super) fn remove(&mut self, id: MediaId) -> Option<VideoPlaybackState> {
        let mut movie = self.entries.remove(&id)?;
        movie.decoder.retire();
        // Transfer the item's charge to the detached worker only when
        // the transport no longer owns the retiring generation.
        if let Decoder::Retiring(mut playback) = movie.decoder
            && !playback.worker_finished()
        {
            self.retiring.push(playback);
        }
        Some(movie.state)
    }

    pub(super) fn close(&mut self) {
        while let Some(&id) = self.entries.keys().next() {
            self.remove(id);
        }
    }

    pub(super) fn take_result(&mut self, id: MediaId) -> Option<MediaCompletion> {
        let result = self.entries.get_mut(&id)?.state.result.take()?;
        Some(self.remove(id)?.into_completion(result))
    }

    pub(super) fn reap(&mut self) -> bool {
        self.retiring
            .retain_mut(|playback| !playback.worker_finished());
        let mut can_open = self.retiring.is_empty();
        for movie in self.entries.values_mut() {
            if let Decoder::Retiring(playback) = &mut movie.decoder {
                if playback.worker_finished() {
                    movie.decoder = Decoder::Idle;
                } else {
                    can_open = false;
                }
            }
        }
        can_open
    }
}

/// A transport holds at most one generation. Seeking, looping and stopping
/// all cancel it in place. No decoder can open over a pending native release.
#[derive(Default)]
enum Decoder {
    #[default]
    Idle,
    Playing {
        source: StreamControl,
        playback: VideoPlayback,
    },
    Retiring(VideoPlayback),
}

impl Decoder {
    fn playback(&self) -> Option<&VideoPlayback> {
        match self {
            Self::Playing { playback, .. } => Some(playback),
            _ => None,
        }
    }

    fn retire(&mut self) {
        *self = match std::mem::take(self) {
            Self::Playing { mut playback, .. } => {
                playback.cancel();
                Self::Retiring(playback)
            }
            other => other,
        };
    }
}

struct Movie {
    state: VideoPlaybackState,
    decoder: Decoder,
    // A soundtrack keeps its reservation while a seek or loop replaces the decoder.
    has_voice: bool,
    frame: Option<ResourceLease>,
    poster_result: Option<MediaResult>,
}

impl Movie {
    fn settle(&mut self, result: MediaResult) {
        self.has_voice = false;
        self.state.result = Some(result);
        self.decoder.retire();
    }

    fn command(&mut self, command: MediaCommand, suspended: bool) -> Result<(), String> {
        if self.state.result.is_some() || self.poster_result.is_some() {
            return Ok(());
        }
        match command {
            MediaCommand::Pause | MediaCommand::Resume => {
                self.state.paused = matches!(command, MediaCommand::Pause);
                if let Some(playback) = self.decoder.playback() {
                    playback.pause(self.state.paused || suspended);
                }
            }
            MediaCommand::Stop => self.settle(MediaResult::Stopped),
            MediaCommand::Finish => {
                if self.state.request.looping {
                    return Err("finish is available for finite video playback".into());
                }
                self.settle(MediaResult::Completed);
            }
            MediaCommand::Seek(position) => {
                if self
                    .state
                    .request
                    .end_position
                    .is_some_and(|end| position >= end)
                {
                    return Err("video seek must precede the segment end".into());
                }
                // Coalesce scrubbing into the newest target. The stage retains
                // its previous picture until this producer publishes a new one.
                self.decoder.retire();
                self.state.position = position;
                self.frame = None;
            }
            MediaCommand::Volume { value, duration } => {
                if !duration.is_zero() {
                    return Err("video volume envelopes are not installed".into());
                }
                validate_volume(value)?;
                if let Some(playback) = self.decoder.playback() {
                    playback.set_volume(value)?;
                }
                self.state.request.volume = value;
            }
            MediaCommand::Pan { .. } | MediaCommand::FadeOut(_) => {
                return Err("video pan and fade-out envelopes are not installed".into());
            }
            MediaCommand::Rate { value, duration } => {
                self.state.request.set_rate(value, duration)?;
                if let Decoder::Playing { playback, .. } = &mut self.decoder {
                    playback.set_rate(value);
                }
            }
        }
        Ok(())
    }

    fn advance(
        &mut self,
        audio: &mut SessionOutput,
        voice_available: bool,
        budget: &BudgetPool,
        suspended: bool,
        elapsed: Duration,
    ) -> Result<(), String> {
        let Decoder::Playing { source, playback } = &mut self.decoder else {
            return Ok(());
        };
        if self.poster_result.is_none() {
            self.has_voice |= audio.soundtrack(
                playback,
                self.state.paused || suspended,
                self.has_voice || voice_available,
            )?;
        }
        playback.tick(if suspended { Duration::ZERO } else { elapsed });
        self.state.position = playback.position();
        if let Some(frame) = playback.take_frame() {
            let version = source
                .version()
                .expect("decoded picture has described source");
            self.frame = Some(register_frame(version, frame, budget)?);
        }
        match playback.terminal() {
            Some(VideoTerminal::Completed)
                if self.state.request.looping && self.poster_result.is_none() =>
            {
                self.decoder.retire();
                self.state.position = self.state.request.start_position;
            }
            Some(VideoTerminal::Completed) => {
                let result = self.poster_result.take().unwrap_or(MediaResult::Completed);
                self.settle(result);
            }
            Some(VideoTerminal::Stopped) => self.settle(MediaResult::Stopped),
            Some(VideoTerminal::Cancelled) => self.settle(MediaResult::Cancelled),
            Some(VideoTerminal::Failed(error)) => return Err(error),
            None => {}
        }
        Ok(())
    }
}

fn validate_volume(value: f64) -> Result<(), String> {
    if !value.is_finite() || value < 0. || value > f32::MAX as f64 {
        return Err("video volume must be finite and nonnegative".into());
    }
    Ok(())
}

struct MovieSource<'a> {
    assets: &'a Assets,
    wake: &'a WakeSignal,
    budget: &'a BudgetPool,
    limits: &'a VideoLimits,
    decoder: Option<&'a Arc<dyn reel_media::video::VideoDecoderFactory>>,
}

impl MovieSource<'_> {
    fn open(&self, movie: &Movie, suspended: bool) -> Result<Decoder, String> {
        let request = &movie.state.request;
        let decoder = self
            .decoder
            .ok_or("video decoder is unavailable on this platform")?;
        let (source, stream) = self.assets.stream(&request.source)?;
        let cancel = source.clone();
        let playback = VideoPlayback::start_with_decoder(
            Box::new(stream),
            move || cancel.cancel(),
            VideoOptions {
                io_deadline: Some(source.read_deadline()),
                queued_video_frames: self.limits.queued_pictures,
                queued_audio_frames: self.limits.queued_audio_frames,
                start: movie.state.position,
                rate: request.rate,
                poster: movie.poster_result.is_some(),
                end: request.end_position,
                paused: movie.state.paused || suspended,
            },
            self.budget.clone(),
            self.wake.clone(),
            decoder.clone(),
        )?;
        playback.set_volume(request.volume)?;
        Ok(Decoder::Playing { source, playback })
    }
}

impl MediaPlayer {
    #[cfg(test)]
    pub(super) fn decoder_generations(&self) -> usize {
        self.movies.retiring.len()
            + self
                .movies
                .entries
                .values()
                .filter(|movie| !matches!(movie.decoder, Decoder::Idle))
                .count()
    }

    pub(super) fn admit_movie(&mut self, mut state: VideoPlaybackState) -> Result<MediaId, String> {
        if self.closed {
            return Err("media session closed".into());
        }
        if !self.item_available(&self.audio_usage()) {
            return Err("media activity capacity exhausted".into());
        }
        validate_volume(state.request.volume)?;
        self.next = self.next.checked_add(1).ok_or("media identity exhausted")?;
        let id = MediaId(self.next);
        self.movies.entries.insert(
            id,
            Movie {
                poster_result: state.result.take(),
                state,
                decoder: Decoder::Idle,
                has_voice: false,
                frame: None,
            },
        );
        Ok(id)
    }

    pub(super) fn maintain_video(&mut self, elapsed: Duration) {
        let mut can_open = self.movies.reap();
        if self.movies.entries.is_empty() {
            return;
        }
        let mut free_voices = self.free_voices(&self.audio_usage());
        let source = MovieSource {
            assets: &self.assets,
            wake: &self.wake,
            budget: &self.movies.budget,
            limits: &self.options.video,
            decoder: self.options.video_decoder.as_ref(),
        };
        for movie in self.movies.entries.values_mut() {
            if movie.state.result.is_some() {
                continue;
            }
            let had_voice = movie.has_voice;
            let result = if can_open && matches!(movie.decoder, Decoder::Idle) {
                source
                    .open(movie, self.suspended)
                    .map(|decoder| movie.decoder = decoder)
            } else {
                Ok(())
            };
            if let Err(error) = result.and_then(|()| {
                movie.advance(
                    &mut self.audio,
                    free_voices > 0,
                    source.budget,
                    self.suspended,
                    elapsed,
                )
            }) {
                movie.settle(MediaResult::Failed(format!(
                    "{}: {error}",
                    movie.state.request.source
                )));
            }
            if matches!(movie.decoder, Decoder::Retiring(_)) {
                can_open = false;
            }
            match (had_voice, movie.has_voice) {
                (true, false) => free_voices += 1,
                (false, true) => free_voices -= 1,
                _ => {}
            }
        }
    }

    /// Resident decoded data, including pictures still retained by the stage.
    pub fn video_usage(&self) -> reel_core::budget::BudgetUsage {
        self.movies.budget.usage()
    }
}

fn register_frame(
    mut version: ResourceVersion,
    frame: reel_media::video::VideoFrameLease,
    budget: &BudgetPool,
) -> Result<ResourceLease, String> {
    // Immutable file digest plus presentation timestamp identifies the decoded
    // picture. No full-picture hashing or RGBA conversion on the control thread.
    let picture = &frame.frame;
    let mut digest = blake3::Hasher::new();
    digest.update(b"reel-yuv420-v1");
    digest.update(&version.version.0);
    digest.update(&picture.pts.to_bits().to_le_bytes());
    version.version = ContentVersion(*digest.finalize().as_bytes());
    version.key.0.push_str("#video-frame");
    let image = Yuv420Image::with_layout(
        [picture.width, picture.height],
        picture.color,
        picture.layout,
        picture.row_strides,
        frame,
    )
    .map_err(|e| format!("video picture: {e:?}"))?;
    ResourceLease::from_owned(version, OwnedResource::yuv420(budget, image))
        .map_err(|e| format!("video resource: {e:?}"))
}
