//! Worker-owned video decoding and bounded playback using portable frames.
#[cfg(any(test, all(feature = "vita", target_os = "vita")))]
mod active_decoder;
#[cfg(any(
    test,
    feature = "video-software",
    all(feature = "vita", target_os = "vita")
))]
mod pcm_pool;
mod playback;
pub use playback::*;
#[cfg(feature = "video-inspect")]
mod mp4_profile;
#[cfg(feature = "video-inspect")]
pub use mp4_profile::{
    DESKTOP_VIDEO_DIMENSIONS, VITA_VIDEO_DIMENSIONS, validate_desktop_mp4, validate_vita_mp4,
};
#[cfg(any(feature = "video-inspect", all(feature = "vita", target_os = "vita")))]
mod h264;
#[cfg(feature = "video-software")]
mod software;
pub use crate::decode::MediaRead;
use reel_core::budget::{BudgetPool, Domain};
#[cfg(feature = "video-software")]
pub use software::{MovieDecoder, SoftwareVideoDecoderFactory};
#[cfg(all(feature = "vita", target_os = "vita"))]
mod vita;
use std::{
    sync::{Arc, atomic::AtomicBool},
    task::Poll,
};
#[cfg(all(feature = "vita", target_os = "vita"))]
pub use vita::VitaVideoDecoderFactory;

pub use reel_core::image::{Yuv420Layout, YuvColor, YuvMatrix, YuvTransfer};

fn budget_failure(
    pool: &BudgetPool,
    source: &str,
    bytes: u64,
    mut error: reel_core::result::RejectReason,
) -> reel_core::result::RejectReason {
    error.message = format!(
        "{source}: {} (required={bytes}, used={}, limit={})",
        error.message,
        pool.usage().bytes,
        pool.limit()
    );
    error
}
/// Owned top-down 8-bit YUV 4:2:0; no decoder-owned pointers escape.
#[derive(Debug)]
pub struct VideoFrame {
    /// The producer owns the planes and accounts for their storage until the last reference drops.
    pub storage: Arc<dyn reel_core::image::Yuv420Storage>,
    pub pts: f64,
    pub duration: f64,
    pub width: u32,
    pub height: u32,
    /// Planar Y/U/V or two-plane NV12; unused plane storage is empty.
    pub layout: Yuv420Layout,
    /// Producer byte strides, with a zero third entry for NV12.
    pub row_strides: [u32; 3],
    pub color: YuvColor,
}
impl VideoFrame {
    /// Borrow a complete plane, including any padding implied by its stride.
    pub fn plane(&self, index: usize) -> &[u8] {
        self.storage.plane(index)
    }
}
/// One owned stereo PCM packet. Its capacity is returned when recycling ends.
#[derive(Debug)]
pub struct AudioFrames {
    pub pts: f64,
    pub sample_rate: u32,
    frames: Vec<[f32; 2]>,
    pool: BudgetPool,
}
impl AudioFrames {
    /// Adopt a complete packet without copying samples.
    pub fn new(
        pts: f64,
        sample_rate: u32,
        frames: Vec<[f32; 2]>,
        pool: &BudgetPool,
    ) -> Result<Self, String> {
        let bytes = (frames.capacity() * size_of::<[f32; 2]>()) as u64;
        pool.try_reserve(Domain::Media, bytes)
            .map_err(|e| budget_failure(pool, "PCM packet", bytes, e).message)?;
        Ok(Self {
            pts,
            sample_rate,
            frames,
            pool: pool.clone(),
        })
    }

    /// Borrow the published stereo frames.
    pub fn samples(&self) -> &[[f32; 2]] {
        &self.frames
    }
}
impl Drop for AudioFrames {
    fn drop(&mut self) {
        let bytes = (self.frames.capacity() * size_of::<[f32; 2]>()) as u64;
        drop(std::mem::take(&mut self.frames));
        self.pool.release(Domain::Media, bytes);
    }
}
#[derive(Debug)]
pub enum DecodedPacket {
    Video(VideoFrame),
    Audio(AudioFrames),
}
/// Tracks whose next owned packet fits the caller's bounded publication queues.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeDemand {
    pub video: bool,
    pub audio: bool,
}
impl DecodeDemand {
    /// Request either track, retaining the decoder's packet ordering policy.
    pub const ALL: Self = Self {
        video: true,
        audio: true,
    };
}
#[derive(Clone, Debug)]
pub struct VideoInfo {
    pub width: u32,
    pub height: u32,
    /// Exclusive endpoint in seconds on the source timeline, if known.
    /// Seeking keeps the same origin. A segment limit may shorten the endpoint.
    pub duration: Option<f64>,
    pub audio_sample_rate: Option<u32>,
}

/// A decoder created, used and dropped on one preparation worker. Implementations
/// may keep thread-affine native state; decoded packets own their CPU storage.
/// Their source timeline drives both picture presentation and PCM consumption.
pub trait VideoDecoder {
    /// Source picture dimensions, duration and optional PCM sample rate.
    fn info(&self) -> &VideoInfo;
    /// Whether no further audio packets remain, including delayed codec output.
    fn audio_finished(&self) -> bool;
    /// Limit decoded output to an exclusive source-time endpoint in seconds.
    fn set_end(&mut self, seconds: f64);
    /// Pause native transport while bounded publication queues are full.
    /// Software decoders advance only on demand and retain the default no-op.
    fn set_paused(&mut self, _paused: bool) -> Result<(), String> {
        Ok(())
    }
    /// Poll only the requested tracks, allowing one track to advance while the
    /// other publication queue is full. Pending means the requested tracks have
    /// no packet ready; Ready(None) means all tracks have ended. The worker owns
    /// readiness waits. Codec work observes the factory's shared stop flag.
    fn poll_packet(&mut self, demand: DecodeDemand) -> Result<Poll<Option<DecodedPacket>>, String>;
    /// Reuse consumed PCM on the decoder worker.
    fn recycle_audio(&mut self, _packet: AudioFrames) {}
    /// Seek on the source timeline, retaining picture preroll and trimming PCM
    /// before the requested position. No previous packet storage is mutated.
    fn seek(&mut self, seconds: f64) -> Result<(), String>;
}

/// Opens a decoder on the playback worker. The worker charges returned vector
/// picture storage and PCM queues; PCM packets, optional owned picture storage
/// and adapter buffers carry their own reservations from
/// the supplied pool. The shared stop flag covers initialization, decode and waits.
pub trait VideoDecoderFactory: std::fmt::Debug + Send + Sync {
    /// Own the seekable resource stream until the decoder has fenced its native
    /// callbacks and released it. This method never runs on the audio callback.
    fn open(
        &self,
        source: Box<dyn MediaRead>,
        budget: BudgetPool,
        stopped: Arc<AtomicBool>,
    ) -> Result<Box<dyn VideoDecoder>, String>;
}
