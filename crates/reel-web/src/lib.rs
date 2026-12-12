//! Browser playback for exported games and source previews, plus source editing.

#[cfg(all(target_arch = "wasm32", feature = "authoring"))]
mod analysis;
#[cfg(target_arch = "wasm32")]
mod audio;
#[cfg(all(target_arch = "wasm32", feature = "authoring"))]
mod compile;
#[cfg(target_arch = "wasm32")]
mod game;
#[cfg(target_arch = "wasm32")]
mod host;
#[cfg(target_arch = "wasm32")]
mod preview;
#[cfg(target_arch = "wasm32")]
mod remote;
#[cfg(target_arch = "wasm32")]
mod saves;
#[cfg(target_arch = "wasm32")]
mod video;

#[cfg(all(target_arch = "wasm32", feature = "authoring"))]
pub use analysis::WebAnalysis;
#[cfg(target_arch = "wasm32")]
pub use game::WebGame;
#[cfg(target_arch = "wasm32")]
pub use preview::WebPreview;
