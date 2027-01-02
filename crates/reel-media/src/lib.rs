//! Device audio output, media activities, decoding and background PCM retirement.
//!
//! Configure an output before constructing its mixer. The callback uses
//! preallocated buffers and bounded queues; [`AudioReclaimService`] retains
//! retired PCM until physical release. Desktop output uses the `cpal-output`
//! feature. Standalone Ogg Opus playback uses `opus`. The CLI imports other
//! audio formats with `encode`. `video` provides playback contracts and queues.
//! `video-software` adds MP4 H.264/AAC decoding.
//! Codec selection stays behind the shared [`decode`] interfaces.
#![allow(clippy::result_large_err)]

mod activity;
pub use activity::*;
mod contracts;
pub mod decode;
#[cfg(feature = "encode")]
pub mod encode;
mod idle;
mod maintenance;
mod mixer;
#[cfg(any(feature = "video-inspect", feature = "encode"))]
mod mp4_bounds;
#[cfg(any(
    test,
    feature = "test-support",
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
mod output;
mod pcm;
mod worker_event;
/// A decoded stereo PCM frame.
pub use reel_audio::Frame;
pub use contracts::*;
pub use maintenance::{AudioReclaimService, ReclaimLimits, ReclaimStatus};
pub use mixer::{
    DecodeLimits, DecodedSound, DecodedSoundRequest, KiraMixer, MixerLimits, Playback,
    ReclaimProgress,
};
#[cfg(any(test, feature = "test-support"))]
pub use output::OfflineOutput;
#[cfg(any(
    test,
    feature = "test-support",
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
pub use output::{UnderrunSignal, bounded_pcm_queue};
pub use pcm::DeviceSample;

#[cfg(all(feature = "vita-output", target_os = "vita"))]
mod vita;
#[cfg(all(feature = "vita-output", target_os = "vita"))]
pub use vita::VitaOutput;

#[cfg(feature = "video")]
pub mod video;

#[cfg(all(
    feature = "cpal-output",
    any(
        target_os = "linux",
        target_os = "windows",
        target_os = "macos",
        target_os = "android"
    )
))]
mod desktop;
#[cfg(all(
    feature = "cpal-output",
    any(
        target_os = "linux",
        target_os = "windows",
        target_os = "macos",
        target_os = "android"
    )
))]
pub use desktop::{CpalOutput, DesktopAudio};
