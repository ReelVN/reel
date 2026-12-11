//! Browser playback for exported games and source previews, plus source editing.

#[cfg(target_arch = "wasm32")]
mod analysis;
#[cfg(target_arch = "wasm32")]
mod audio;
#[cfg(target_arch = "wasm32")]
mod compile;
#[cfg(target_arch = "wasm32")]
mod game;
#[cfg(target_arch = "wasm32")]
mod host;
#[cfg(target_arch = "wasm32")]
mod preview;
#[cfg(target_arch = "wasm32")]
mod saves;

#[cfg(target_arch = "wasm32")]
pub use analysis::WebAnalysis;
#[cfg(target_arch = "wasm32")]
pub use game::WebGame;
#[cfg(target_arch = "wasm32")]
pub use preview::WebPreview;
