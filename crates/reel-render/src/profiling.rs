//! Bounded observations of frame completion and isolated GXM passes.
use std::sync::atomic::{AtomicBool, Ordering};

mod frames;
mod passes;
#[cfg(all(feature = "gxm", target_os = "vita"))]
pub(crate) use frames::FrameCompletion;
pub use frames::{FrameCompletionTiming, drain_frame_completion, set_frame_completion};
#[cfg(all(feature = "gxm", target_os = "vita"))]
pub(crate) use passes::record_serial_pass;
pub use passes::{SerialPassTiming, drain_serial_passes};

static SERIAL_EFFECT_TIMING: AtomicBool = AtomicBool::new(false);
/// Enable diagnostic GXM drains around effects, clears and source-paint draws.
/// Drains change scene batching, overlap and intermediate attachment stores;
/// results attribute isolated work and cannot serve as production frame times
/// or a pixel-equivalence reference. Disabled by default; other backends ignore it.
pub fn set_serial_effect_timing(enabled: bool) {
    SERIAL_EFFECT_TIMING.store(enabled, Ordering::Relaxed);
}

/// Return whether GXM's diagnostic serial drains are enabled. These drains
/// change batching and overlap, so their timings are isolated observations.
pub fn serial_effect_timing() -> bool {
    SERIAL_EFFECT_TIMING.load(Ordering::Relaxed)
}
