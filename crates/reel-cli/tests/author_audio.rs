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
    media::{MediaOptions, MediaPlayer},
    session::{Game, StoryState},
};
use std::time::{Duration, Instant};

#[test]
fn successive_packed_sessions_complete_on_native_output() {
    // Silence preserves actual decoding, PCM consumption and device callbacks.
    let source = r#"fn main() {
        let sound = audio.play("assets/chime.wav", volume: 0);
        if await sound != "Completed" || await sound != "Completed" { throw "native completion"; }
        let music = audio.play("assets/chime.wav", looping: true, volume: 0);
        music.pause(); music.resume(); music.stop();
        if await music != "Stopped" { throw "native stop"; }
    }"#;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::create_dir_all(root.join("resources/assets")).unwrap();
    std::fs::write(root.join("src/main.aside"), source).unwrap();
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures/assets/chime.wav"),
        root.join("resources/assets/chime.wav"),
    )
    .unwrap();
    let project = reel_cli::project::load(root).unwrap_or_else(|e| panic!("{:?}", e.failure));
    let checked = project.check().unwrap();
    let target = reel_package::resource_target::ResourceTarget::default();
    let profile = reel_cli::BuildProfile::Debug;
    let code = reel_cli::prepare_build(&checked, Some(&project.entry), profile).unwrap();
    reel_cli::distribution::pack_build(&project, code, &target, &|_, _| {}).unwrap();
    let path = reel_cli::project::build_path(root, &target, profile);
    let wake = reel_core::wake::WakeSignal::new(|| {});
    let endpoint = DesktopAudio::new(wake.clone());
    for _ in 0..2 {
        let game = reel_player::distribution::load(&path, None)
            .unwrap()
            .into_file_story(target.clone())
            .unwrap();
        let assets = game.files.open().unwrap();
        let story = game.story;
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
