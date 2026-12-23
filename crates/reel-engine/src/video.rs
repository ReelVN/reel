//! Portable video state, independent of container codecs and native output.
use crate::media::{ContentRate, MediaCompletion, MediaResult};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct VideoRequest {
    pub source: String,
    pub volume: f64,
    /// Source seconds per output second. Pitch follows speed.
    pub rate: ContentRate,
    pub looping: bool,
    pub start_position: Duration,
    pub end_position: Option<Duration>,
}

impl VideoRequest {
    /// Apply an immediate rate command, including between decoder generations.
    /// Video cannot interpolate rate over a nonzero duration.
    pub fn set_rate(&mut self, value: ContentRate, duration: Duration) -> Result<(), &'static str> {
        if !duration.is_zero() {
            return Err("video rate changes require a zero duration");
        }
        self.rate = value;
        Ok(())
    }
}

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct VideoPlaybackState {
    pub request: VideoRequest,
    pub position: Duration,
    pub paused: bool,
    pub result: Option<MediaResult>,
}
impl VideoPlaybackState {
    /// Transfer the final request without cloning the source or retaining a decoder.
    pub fn into_completion(self, result: MediaResult) -> MediaCompletion {
        MediaCompletion {
            result,
            position: self.position,
            video: Some(Box::new(self.request)),
        }
    }
}
