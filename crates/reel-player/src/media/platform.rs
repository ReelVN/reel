//! Target media assembly; the shared coordinator consumes output/codec interfaces.
use super::*;

pub(crate) fn desktop_media(
    assets: Assets,
    options: MediaOptions,
    event_loop: WakeSignal,
) -> impl Fn() -> Box<dyn MediaBackend> {
    // The device outlives individual sessions. Its notifications belong to the
    // event loop, while each media queue acknowledges its own pending bit.
    let output = DesktopAudio::new(event_loop.clone());
    move || {
        let wake = event_loop.clone();
        Box::new(MediaPlayer::new(
            assets.clone(),
            options.clone(),
            WakeSignal::new(move || wake.wake()),
            |_| {
                output
                    .session()
                    .map(|output| Box::new(output) as Box<dyn AudioOutput>)
                    .map_err(|error| error.to_string())
            },
        ))
    }
}
