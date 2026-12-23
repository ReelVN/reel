//! Session, UI, assets, media and renderer assembly.
//!
//! [`aside_session::AsideSessionUi`] drives compiled stories through the shared
//! stage. [`presentation`] coordinates candidate acceptance and input geometry;
//! [`story_runtime`] schedules VM, GC and retirement work. The `winit` feature
//! enables platform event conversion; `window` includes Winit and WGPU adapters.
//! Desktop demonstration programs additionally require `diagnostics`.
//! The `vita` feature assembles the fixed-display GXM host, Opus/AudioOut and
//! AvPlayer adapters for `armv7-sony-vita-newlibeabihf`.
mod demand;
pub mod distribution;
pub mod hal;
#[cfg(feature = "profiling")]
pub mod performance;
pub mod platform;
pub mod player;
pub mod presentation;
#[cfg(feature = "profiling")]
pub use performance::set_vm_profiling_enabled;
pub mod story_runtime;
#[cfg(test)]
mod test_image;

pub mod artwork;
pub mod aside_session;
pub mod assets;
pub mod capture;
mod images;
pub mod localization;
pub mod media;
pub mod saves;
pub mod session;
mod stage_widget;
mod transitions;
mod worker;

#[cfg(test)]
pub(crate) const TEST_LATIN_FONT: &[u8] = include_bytes!(
    "../../../tests/fixtures/fonts/atkinson-hyperlegible/AtkinsonHyperlegible-Regular.ttf"
);
#[cfg(test)]
pub(crate) const TEST_SHAPING_FONT: &[u8] =
    include_bytes!("../../../tests/fixtures/fonts/reel-shaping/ReelShaping-Regular.ttf");
