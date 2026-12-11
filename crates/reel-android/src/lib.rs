//! Android NativeActivity entry for a packaged Reel game.

#[cfg(any(target_os = "android", test))]
mod install;

#[cfg(target_os = "android")]
mod activity;

/// Called by android-activity on the native application's event thread.
#[cfg(target_os = "android")]
// SAFETY: This cdylib is the sole provider of android-activity's Rust entry symbol.
#[allow(unsafe_code)]
#[unsafe(no_mangle)]
pub fn android_main(app: winit::platform::android::activity::AndroidApp) {
    if let Err(error) = activity::run(app) {
        eprintln!("Reel Android: {error}");
    }
}
