//! Host-owned audio and video transport. Native devices remain in adapters.
use crate::{
    audio::{AudioGroup, AudioPlayback, AudioQueueItem, AudioRequest},
    video::{VideoPlaybackState, VideoRequest},
};
use reel_ui::resources::ResourceLease;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct MediaId(pub u64);
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum MediaResult {
    Completed,
    Stopped,
    Cancelled,
    Failed(String),
}
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MediaCompletion {
    pub result: MediaResult,
    pub position: Duration,
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum MediaPlayback {
    Audio(AudioPlayback),
    Video(VideoPlaybackState),
}
#[derive(Clone, Copy, Debug)]
pub enum MediaCommand {
    Seek(Duration),
    Stop,
    Pause,
    Resume,
    Finish,
    Volume { value: f64, duration: Duration },
    Pan { value: f64, duration: Duration },
    Rate { value: f64, duration: Duration },
    FadeOut(Duration),
}
/// Nonblocking control-thread boundary. Results remain until taken; retired
/// readers, workers and device allocations remain owned until released.
pub trait MediaBackend {
    /// Prepare a held activity; commit_audio seals its finite initial queue batch.
    fn play_audio(&mut self, request: AudioRequest, paused: bool) -> Result<MediaId, String>;
    fn commit_audio(&mut self, id: MediaId);
    fn queue_audio(&mut self, _id: MediaId, _item: AudioQueueItem) -> Result<(), String> {
        Err("audio queues are not installed".into())
    }
    fn play_video(&mut self, _request: VideoRequest, _paused: bool) -> Result<MediaId, String> {
        Err("video playback is not installed".into())
    }
    fn restore_video(&mut self, state: VideoPlaybackState) -> Result<MediaId, String> {
        let _ = state;
        Err("video restoration is not installed".into())
    }
    /// Whether the audio transport accepted its first sealed start command.
    /// Preparation while paused is not startup; this is not a device/PCM clock.
    /// The control thread queries this without allocating. Unsupported hosts
    /// report an error rather than guessing from position.
    fn started(&self, _id: MediaId) -> Result<bool, &'static str> {
        Err("audio startup observation is not installed")
    }
    fn snapshot(&self, id: MediaId) -> Result<MediaPlayback, String>;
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
    fn cancel(&mut self, id: MediaId);
    /// Elapsed session time excludes host suspension. Audio uses the mixer clock.
    fn maintain(&mut self, elapsed: Duration);
    fn take_result(&mut self, id: MediaId) -> Option<MediaCompletion>;
    fn poll_after(&self) -> Option<Duration>;
    /// Gate all output, including activities created or restored while suspended.
    /// Transport preparation and commands remain available behind this gate.
    fn suspend(&mut self);
    /// Release the output gate for the current activities after host adoption.
    fn resume(&mut self);
    fn close(&mut self);
    fn cleanup_pending(&self) -> bool;
}
