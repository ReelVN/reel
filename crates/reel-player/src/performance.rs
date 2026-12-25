//! Opt-in developer measurements through the ordinary player and package path.
//! Request JSON and terminal status use schema 1; frame TSV tokens remain stable.
pub mod capture;
pub use capture::{CachePolicy, FrameCaptureOptions};
#[cfg(feature = "performance")]
pub mod frame_archive;
#[cfg(any(target_os = "vita", feature = "window", test))]
pub(crate) mod recording;

#[cfg(feature = "performance")]
mod request;
#[cfg(feature = "performance")]
pub use request::{Capabilities, Request, StatusState};
