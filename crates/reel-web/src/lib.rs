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
mod media;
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

#[cfg(target_arch = "wasm32")]
fn browser_message(error: wasm_bindgen::JsValue) -> String {
    // Debug formatting of a JS Error includes the entire generated JS stack.
    js_sys::Reflect::get(&error, &"message".into())
        .ok()
        .and_then(|value| value.as_string())
        .or_else(|| error.as_string())
        .unwrap_or_else(|| format!("{error:?}"))
}
