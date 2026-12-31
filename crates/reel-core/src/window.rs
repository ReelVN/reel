//! Portable window presentation state. Dimensions use physical client pixels.
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WindowSize {
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WindowCapabilities {
    pub resize: bool,
    pub fullscreen: bool,
    pub vsync: bool,
    pub pointer_move: bool,
    /// The client cursor can be hidden explicitly or after an idle interval.
    pub cursor: bool,
    /// The host can request the always-on-top window level.
    pub always_on_top: bool,
    /// The host can request minimization.
    pub minimize: bool,
    /// The host can suspend the session on focus loss.
    pub pause_on_blur: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct WindowInfo {
    pub platform: WindowPlatform,
    pub size: WindowSize,
    pub windowed_size: WindowSize,
    pub scale_factor: f64,
    pub fullscreen: bool,
    pub vsync: bool,
    /// Requested visibility before UI and idle suppression.
    pub cursor_visible: bool,
    /// Seconds of mouse inactivity before hiding. Zero disables the timer.
    pub cursor_hide_after: f64,
    /// Requested always-on-top level, subject to window manager policy.
    pub always_on_top: bool,
    /// Whether losing focus suspends the session and its media.
    pub pause_on_blur: bool,
    pub capabilities: WindowCapabilities,
    /// Current display refresh rate in millihertz, or None when unavailable.
    pub refresh_rate_millihertz: Option<u32>,
    pub resolutions: Arc<[WindowSize]>,
}

/// Declared by the window host; separate from available window capabilities.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowPlatform {
    Windows,
    Macos,
    Linux,
    Android,
    Ios,
    Web,
    /// PlayStation Vita's fixed native display and device controls.
    Vita,
    #[default]
    Unknown,
}

impl WindowPlatform {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Windows => "windows",
            Self::Macos => "macos",
            Self::Linux => "linux",
            Self::Android => "android",
            Self::Ios => "ios",
            Self::Web => "web",
            Self::Vita => "vita",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WindowConfiguration {
    pub width: Option<f64>,
    pub height: Option<f64>,
    pub fullscreen: Option<bool>,
    pub vsync: Option<bool>,
    /// Explicit client cursor visibility before temporary suppression.
    pub cursor_visible: Option<bool>,
    /// Idle timeout in seconds. Zero disables automatic hiding.
    pub cursor_hide_after: Option<f64>,
    /// Request or release the always-on-top window level.
    pub always_on_top: Option<bool>,
    /// Ask the window manager to minimize once.
    pub minimize: bool,
    /// Freeze the session and media while the desktop window lacks focus.
    pub pause_on_blur: Option<bool>,
}
