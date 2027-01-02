//! Host-owned audio and video transport. Native devices remain in adapters.
use crate::{
    audio::{AudioGroup, AudioQueueItem, AudioRequest},
    video::VideoRequest,
};
pub use reel_core::audio::ContentRate;
use reel_ui::resources::ResourceLease;
use std::time::Duration;

/// Physical audio and video service owned by the player and lent to a session for one turn.
pub type MediaOutput = Option<Box<dyn MediaBackend>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MediaId(pub u64);
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum MediaResult {
    Completed,
    Stopped,
    Cancelled,
    Failed(String),
}
/// Reason for immediately withdrawing a transport from the backend.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaRetirement {
    /// Another playback is taking ownership of the same video node.
    Replaced,
    /// The owner retired or its initial queue batch was abandoned.
    Cancelled,
}
impl From<MediaRetirement> for MediaResult {
    fn from(reason: MediaRetirement) -> Self {
        match reason {
            MediaRetirement::Replaced => Self::Stopped,
            MediaRetirement::Cancelled => Self::Cancelled,
        }
    }
}
/// Final transport handoff from the backend to the session.
#[derive(Clone, Debug, PartialEq)]
pub struct MediaCompletion {
    pub result: MediaResult,
    pub position: Duration,
}
impl MediaCompletion {
    /// Finish a transport at its last observed playhead.
    pub fn new(result: MediaResult, position: Duration) -> Self {
        Self { result, position }
    }
}
#[derive(Clone, Copy, Debug)]
pub enum MediaCommand {
    Seek(Duration),
    Stop,
    Pause,
    Resume,
    Finish,
    Volume {
        value: f64,
        duration: Duration,
    },
    Pan {
        value: f64,
        duration: Duration,
    },
    /// Set content speed. Only audio supports a nonzero ramp duration.
    Rate {
        value: ContentRate,
        duration: Duration,
    },
    FadeOut(Duration),
}
/// Nonblocking control-thread boundary. Results remain until taken; retired
/// readers, workers and device allocations remain owned until released.
pub trait MediaBackend {
    /// Prepare a held activity; commit_audio seals its finite initial queue batch.
    fn play_audio(&mut self, request: AudioRequest, paused: bool) -> Result<MediaId, String>;
    fn commit_audio(&mut self, id: MediaId);
    /// True when the held source and its initial queue can be handed off.
    /// Synchronous adapters finish preparation in play_audio and queue_audio.
    fn audio_prepared(&self, _id: MediaId) -> Result<bool, String> {
        Ok(true)
    }
    /// Compare immutable resource versions, regions, queue and transport policy.
    /// Without immutable resource identity, continue no previous music.
    fn same_music(&self, _playing: MediaId, _held: MediaId) -> bool {
        false
    }
    /// Check per-track capacity before appending to a held replay track.
    /// Hosts supporting audio queues use the same limit as their live transport.
    fn check_audio_queue(&self, _queued: usize) -> Result<(), String> {
        Err("audio queues are not installed".into())
    }
    fn queue_audio(&mut self, _id: MediaId, _item: AudioQueueItem) -> Result<(), String> {
        Err("audio queues are not installed".into())
    }
    fn play_video(&mut self, _request: VideoRequest, _paused: bool) -> Result<MediaId, String> {
        Err("video playback is not installed".into())
    }
    /// Defer decoding during replay. Release an uncovered movie for target
    /// preparation or a covered movie after the player accepts its cover.
    fn hold_video(&mut self, _id: MediaId, _held: bool) {}
    /// Whether the audio transport accepted its first sealed start command.
    /// Preparation while paused is not startup; this is not a device/PCM clock.
    /// The control thread queries this without allocating. Unsupported hosts
    /// report an error rather than guessing from position.
    fn started(&self, _id: MediaId) -> Result<bool, &'static str> {
        Err("audio startup observation is not installed")
    }
    /// Sample the audible source, playhead and queue segment in a single read.
    fn playhead(&self, _id: MediaId) -> Option<(&str, Duration, u64)> {
        None
    }
    /// Select a matching queued clip before a held track starts. Return false on a different source.
    fn select_segment(&mut self, id: MediaId, item: u64, source: &str) -> bool {
        self.playhead(id)
            .is_some_and(|(s, _, i)| i == item && s == source)
    }
    fn position(&self, id: MediaId) -> Option<Duration>;
    /// Latest audio block's absolute peak in 0..1, after per-playback processing
    /// and before bus gain. Return zero for inactive or unsupported transports.
    /// This read never advances playback, requests frames or allocates.
    fn level(&self, _id: MediaId) -> f32 {
        0.
    }
    fn command(&mut self, id: MediaId, command: MediaCommand) -> Result<(), String>;
    fn take_video_frame(&mut self, _id: MediaId) -> Option<ResourceLease> {
        None
    }
    /// None selects master; videos use the same music bus as other media.
    fn group_volume(
        &mut self,
        group: Option<AudioGroup>,
        value: f64,
        duration: Duration,
    ) -> Result<(), String>;
    /// The last accepted gain target for this bus. None selects master.
    fn group_volume_target(&self, _group: Option<AudioGroup>) -> Result<f64, &'static str> {
        Err("audio group volume observation is not installed")
    }
    /// Change the aggregate temporary gain independently of a playback's base volume.
    fn duck_audio(&mut self, _id: MediaId, _gain: f64, _duration: Duration) -> Result<(), String> {
        Err("temporary audio gain is not installed".into())
    }
    /// Remove a transport immediately and return the outcome for this reason once.
    /// Video transfers its final request. Physical retirement may finish later.
    /// Unknown or already collected IDs return None.
    fn retire(&mut self, id: MediaId, reason: MediaRetirement) -> Option<MediaCompletion>;
    /// Elapsed session time excludes host suspension. Audio uses the mixer clock.
    fn maintain(&mut self, elapsed: Duration);
    /// Remove a finished transport and transfer its final state once.
    /// Return None while active or after collection.
    fn take_result(&mut self, id: MediaId) -> Option<MediaCompletion>;
    fn poll_after(&self) -> Option<Duration>;
    /// Gate all output, including activities created or restored while suspended.
    /// Transport preparation and commands remain available behind this gate.
    fn suspend(&mut self);
    /// Release the output gate for the current activities after host adoption.
    fn resume(&mut self);
    /// End transport control once. Retain pending resources for poll_cleanup.
    fn close(&mut self);
    /// Perform one nonblocking cleanup turn after close. Return true when
    /// released, false while pending, or an error if cleanup cannot complete.
    /// On failure retain any resources still borrowed by the platform.
    fn poll_cleanup(&mut self) -> Result<bool, String>;
}
