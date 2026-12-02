//! Host-driven mixing for sounds and tracks.
//!
//! Create an [`AudioManager`] with a [`backend::Backend`]. The default backend is
//! manually driven; Reel's media adapter supplies native output and background
//! PCM retirement. Mixing uses preallocated storage, and control transfers
//! retired sounds before their physical destruction.
//!
//! Enable the required Symphonia format features when loading encoded sounds.
#![allow(clippy::collapsible_if)]
#![allow(clippy::collapsible_else_if)]
#![allow(clippy::doc_lazy_continuation)]
#![allow(clippy::large_enum_variant)]
#![allow(clippy::enum_variant_names)]
#![warn(clippy::todo)]
#![warn(missing_docs)]
#![allow(clippy::tabs_in_doc_comments)]

pub mod backend;
pub mod command;
mod decibels;
pub mod effect;
mod error;
mod frame;
pub mod info;
mod manager;
mod panning;
mod parameter;
mod playback_rate;
mod playback_state_manager;
pub mod sound;
mod start_time;
#[cfg(test)]
mod test_helpers;
pub mod track;
mod tween;
mod value;

pub use backend::DefaultBackend;
pub use decibels::*;
pub use error::*;
pub use frame::*;
pub use manager::*;
pub use panning::*;
pub use parameter::*;
pub use pastey;
pub use playback_rate::*;
pub use start_time::*;
pub use tween::*;
pub use value::*;
