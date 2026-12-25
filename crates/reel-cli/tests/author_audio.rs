//! Explicit native-device acceptance; ordinary CI uses the offline player contracts.
#![cfg(all(
    feature = "native-tests",
    any(target_os = "windows", target_os = "linux", target_os = "macos")
))]

use reel_engine::{
    Epoch, Reading, SessionId,
    aside::{SliceBudget, VmLimits},
};
use reel_media::DesktopAudio;
use reel_player::{
    session::{Game, StoryState},
    media::{MediaOptions, MediaPlayer},
};
use std::time::{Duration, Instant};

#[test]
fn author_audio_source_and_asb_complete_on_native_output() {
    // Silence preserves actual decoding, PCM consumption and device callbacks.
    let source = r#"fn main() {
        let sound = audio.play("assets/chime.wav", volume: 0);
        if await sound != "Completed" || await sound != "Completed" { throw "native completion"; }
        let music = audio.play("assets/chime.wav", looping: true, volume: 0);
        music.pause(); music.resume(); music.stop();
        if await music != "Stopped" { throw "native stop"; }
    }"#;
    let checked = reel_cli::check(source, "native_audio.aside").unwrap();
    let artifact = reel_cli::build(&checked, Some("main::main")).unwrap();
    let stories = [
        reel_cli::into_story(checked, "main::main").unwrap(),
        reel_player::distribution::decode_story(&artifact.bytes).unwrap(),
    ];
    // Both sessions use the same physical endpoint, just like new game and load.
    // The second renderer must reach its own completion after the first retires.
    let wake = reel_core::wake::WakeSignal::new(|| {});
    let endpoint = DesktopAudio::new(wake.clone());
    let temp = tempfile::tempdir().unwrap();
    let assets = reel_cli::playback::prepare_story_assets(
        temp.path(),
        Some(std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")),
        &Default::default(),
        &Default::default(),
    )
    .unwrap()
    .open()
    .unwrap();
    for story in stories {
        let output = endpoint.clone();
        let backend = MediaPlayer::new(
            assets.clone(),
            MediaOptions::default(),
            wake.clone(),
            move |_| {
                output
                    .session()
                    .map(|audio| Box::new(audio) as Box<dyn reel_media::AudioOutput>)
                    .map_err(|error| error.to_string())
            },
        );
        let driver = Game::from_compiled(
            Reading::new(SessionId(1), Epoch(1)).unwrap(),
            story,
            "en",
            VmLimits::default(),
            assets.clone(),
            Default::default(),
        )
        .unwrap()
        .with_media(Box::new(backend));
        let mut runtime = driver;
        let start = Instant::now();
        while runtime.needs_tick() {
            runtime
                .tick(SliceBudget::default(), || start.elapsed().as_nanos() as u64)
                .unwrap();
            assert!(
                matches!(
                    runtime.session.state(),
                    StoryState::Running | StoryState::Finished
                ),
                "native audio state: {:?}, fault: {:?}",
                runtime.session.state(),
                runtime.session.fault()
            );
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "native audio wait or physical retirement stalled"
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(runtime.session.state(), StoryState::Finished);
        assert!(!runtime.session.cleanup_pending());
    }
}
