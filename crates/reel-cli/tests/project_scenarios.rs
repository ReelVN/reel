//! Self-checking projects with CPU or opt-in GPU presentation, offline audio and isolated storage.
#[path = "support/audio.rs"]
mod audio;
#[path = "support/scenario_capture.rs"]
mod scenario_capture;
#[path = "support/author.rs"]
#[allow(dead_code)]
mod support;

use reel_core::{budget::QueueLimits, wake::WakeSignal};
use reel_engine::{
    Epoch, InteractionView, Reading, SessionId,
    aside::{SliceBudget, VmLimits},
};
use reel_package::resource_target::ResourceTarget;
use reel_player::{
    session::{Game, StoryState},
    assets::{ArchiveOverlay, AssetOptions, Assets},
    distribution::{FileSource, FileStory},
    player::PlayerOptions,
    saves::{DirectorySaves, SaveService, SaveStorage},
};
use std::{
    collections::VecDeque,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

fn scenario_project() -> tempfile::TempDir {
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir(project.path().join("src")).unwrap();
    std::fs::create_dir(project.path().join("resources")).unwrap();
    project
}

#[test]
fn project_scenario_accepts_explicit_exit_after_persistent_publication() {
    let project = scenario_project();
    std::fs::write(project.path().join("src/main.aside"), r#"
fn main() {
    await persistent.write("exit-published", true);
    if await persistent.read("exit-published") != true { throw "persistent publication was not visible"; }
    game.exit();
}
"#).unwrap();
    execute_project(project.path(), Duration::from_secs(5));
}

fn execute_project(path: &Path, timeout: Duration) -> Vec<audio::AudioStats> {
    let clicks = scenario_clicks();
    execute_project_with_capture(
        path,
        timeout,
        std::env::var("REEL_SCENARIO_GPU_CAPTURE").is_ok_and(|value| value == "1"),
        &clicks,
        false,
    )
    .0
}

// JSON file: [[capture_ordinal, [canvas_x, canvas_y]], ...]. Coordinates use the
// logical canvas; the optional physical viewport uses the production Canvas mapping.
fn scenario_clicks() -> Vec<(u64, [f64; 2])> {
    let Some(path) = std::env::var_os("REEL_SCENARIO_CLICKS") else {
        return Vec::new();
    };
    let bytes = std::fs::read(&path).expect("read REEL_SCENARIO_CLICKS JSON file");
    let clicks: Vec<(u64, [f64; 2])> =
        serde_json::from_slice(&bytes).expect("REEL_SCENARIO_CLICKS expects [[capture,[x,y]],...]");
    let mut previous = 0;
    for &(capture, point) in &clicks {
        assert!(
            capture > previous,
            "click capture ordinals must be positive and strictly increasing"
        );
        assert!(
            point
                .into_iter()
                .all(|value| value.is_finite() && value >= 0.),
            "click coordinates must be finite and nonnegative"
        );
        previous = capture;
    }
    clicks
}

// CPU-only interaction requests from self-checking author projects. A marker
// consumes one accepted manual Advance; unrelated titles never inject input.
fn scenario_advances() -> Vec<String> {
    let Some(value) = std::env::var_os("REEL_SCENARIO_ADVANCES") else {
        return Vec::new();
    };
    let titles: Vec<String> =
        serde_json::from_str(value.to_str().expect("advance titles must be UTF-8"))
            .expect("REEL_SCENARIO_ADVANCES expects a JSON array of title strings");
    assert!(
        titles.iter().all(|title| !title.is_empty()),
        "advance title markers must be nonempty"
    );
    titles
}

fn scenario_files(
    path: &Path,
    package_directory: &Path,
    package: Option<std::ffi::OsString>,
) -> (FileStory, FileStory) {
    let loaded =
        reel_cli::project::load(path).unwrap_or_else(|error| panic!("{:?}", error.failure));
    let checked = loaded.check().unwrap();
    let entry = reel_cli::project::ENTRY;
    if let Some(path) = package {
        let launch = |source: Option<reel_engine::aside::source::CompiledStory>| {
            let distribution = reel_player::distribution::load(Path::new(&path), None).unwrap();
            let loose = distribution.loose.clone();
            let mut game = distribution
                .into_file_story(ResourceTarget::default(), None)
                .unwrap();
            if let Some(story) = source {
                game.story = story;
            }
            let story = &game.story;
            let overlay = if let Some(resources) = &loose {
                let preview = reel_cli::playback::prepare_story_assets(
                    &loaded.project_root,
                    Some(resources.clone()),
                    &ResourceTarget::default(),
                    &story.effects,
                )
                .unwrap();
                let FileSource::Directory {
                    directory,
                    prepared,
                } = preview.source
                else {
                    panic!("expected a source preview");
                };
                if prepared.is_empty() {
                    ArchiveOverlay::Loose(directory)
                } else {
                    ArchiveOverlay::Prepared(prepared)
                }
            } else {
                let shaders = reel_cli::prepare_effects::prepare(
                    &loaded.project_root,
                    &story.effects,
                    reel_cli::prepare_effects::Target::Desktop,
                )
                .unwrap();
                ArchiveOverlay::Prepared(shaders.files)
            };
            let FileSource::Archives {
                overlay: target, ..
            } = &mut game.files.source
            else {
                unreachable!()
            };
            *target = overlay;
            game
        };
        (
            launch(Some(reel_cli::into_story(checked, entry).unwrap())),
            launch(None),
        )
    } else {
        let artifact =
            reel_cli::build_export(&checked, entry, reel_cli::BuildProfile::Release).unwrap();
        let output = package_directory.join("distribution");
        reel_cli::distribution::export(
            &loaded,
            &artifact,
            &reel_cli::distribution::ExportOptions {
                output: Some(output.clone()),
                overwrite: false,
                resources: if loaded.assets().is_dir() {
                    vec![reel_cli::distribution::Mount {
                        prefix: ".".into(),
                        directory: loaded.assets(),
                    }]
                } else {
                    Vec::new()
                },
                text: Vec::new(),
                resource_target: ResourceTarget::default(),
                pack_bytes: (64 << 20).try_into().unwrap(),
                runtime: None,
            },
        )
        .unwrap();
        let source = FileStory {
            files: reel_cli::playback::prepare_story_assets(
                &loaded.project_root,
                None,
                &ResourceTarget::default(),
                &checked.effects,
            )
            .unwrap(),
            story: reel_cli::into_story(checked, entry).unwrap(),
            options: PlayerOptions::default(),
        };
        let packaged =
            reel_cli::playback::load(&output.join("game.asb"), None, ResourceTarget::default())
                .unwrap();
        (source, packaged)
    }
}

fn launch(game: FileStory, saves: &Path) -> (Game, audio::AudioClock, Arc<DirectorySaves>) {
    let FileStory {
        story,
        files,
        options,
    } = game;
    let assets = files.open().unwrap();
    let audio = audio::AudioClock::default();
    let media = audio.factory(assets.clone());
    let driver = Game::from_compiled(
        Reading::new(SessionId(1), Epoch(1)).unwrap(),
        story,
        "en",
        VmLimits::default(),
        assets,
        options.catalogs,
    )
    .unwrap();
    let directory = Arc::new(DirectorySaves::new(saves, 256 << 20));
    let storage = SaveService::new(
        directory.clone(),
        QueueLimits {
            max_requests: 16,
            max_bytes: 256 << 20,
        },
        WakeSignal::new(|| {}),
    );
    let runtime = driver
        .with_storage(Some(storage))
        .with_media_for_all_sessions(media);
    (runtime, audio, directory)
}

fn execute_project_with_capture(
    path: &Path,
    timeout: Duration,
    gpu_capture: bool,
    clicks: &[(u64, [f64; 2])],
    first_capture_pressure: bool,
) -> (Vec<audio::AudioStats>, Vec<scenario_capture::CaptureStats>) {
    // Scale game time and offline PCM together; timeouts and CPU slices retain wall time.
    let time_scale: f64 = std::env::var("REEL_SCENARIO_TIME_SCALE")
        .map(|value| value.parse().expect("scenario time scale must be a number"))
        .unwrap_or(1.);
    assert!(
        time_scale.is_finite() && time_scale > 0.,
        "scenario time scale must be finite and positive"
    );
    assert!(
        gpu_capture || clicks.is_empty(),
        "scenario clicks require GPU captures"
    );
    let advance_titles = scenario_advances();
    let gpu = gpu_capture || std::env::var("REEL_SCENARIO_GPU").is_ok_and(|value| value == "1");
    assert!(
        !gpu_capture || advance_titles.is_empty(),
        "manual Advance markers use CPU presentation"
    );
    let package_directory = tempfile::tempdir().unwrap();
    let (source, packaged) = scenario_files(
        path,
        package_directory.path(),
        std::env::var_os("REEL_SCENARIO_PACKAGE"),
    );
    let mut audio_stats = Vec::new();
    let mut capture_stats = Vec::new();
    for (kind, game) in [("source", source), ("ASB", packaged)] {
        let saves = tempfile::tempdir().unwrap();
        let (mut runtime, mut audio, directory) = launch(game, saves.path());
        let mut captures = if gpu {
            scenario_capture::ScenarioCapture::new(kind, gpu_capture, first_capture_pressure)
        } else {
            scenario_capture::ScenarioCapture::cpu()
        };
        runtime.set_frame_capture_enabled(gpu_capture);
        let (mut bridge, mut root) = captures.bridge(&runtime);
        let mut identity = runtime.session.reader().identity();
        let mut replacements = 0;
        let mut clicks = clicks.iter().peekable();
        let mut advances = advance_titles.iter().peekable();
        let mut advance_phase = 0_u8;
        let mut pointer_events = VecDeque::new();
        let started = Instant::now();
        let logical_elapsed = || started.elapsed().mul_f64(time_scale);
        let slice_ns = Duration::from_millis(2).mul_f64(time_scale).as_nanos() as u64;
        let mut progress_at = Duration::from_secs(30);
        let mut frame = 0;
        loop {
            frame += 1;
            audio.advance(logical_elapsed());
            // Match the window host: native continuations share one frame's CPU
            // deadline. A budget slice must not advance game time by one frame.
            let deadline = logical_elapsed().as_nanos() as u64 + slice_ns;
            runtime
                .tick(
                    SliceBudget {
                        deadline_ns: Some(deadline),
                        ..Default::default()
                    },
                    || logical_elapsed().as_nanos() as u64,
                )
                .unwrap_or_else(|error| {
                    if let Some(fault) = runtime.session.fault().unwrap() {
                        let vm = runtime.session.vm();
                        let package = vm.program().package();
                        let mut stack = vm.heap().fault_stack(fault.id).unwrap();
                        while let Some(frame) = stack.next(vm.heap()).unwrap() {
                            let function = &package.functions[frame.location.code.function.index()];
                            let module = &package.modules[function.module.index()];
                            eprintln!(
                                "{kind}: fault frame {}::{} pc={} registers={} kind={:?}",
                                package.symbols[module.path.index()],
                                package.symbols[function.name.index()],
                                frame.location.pc.0,
                                function.register_count,
                                frame.kind,
                            );
                        }
                    }
                    panic!(
                        "{kind}: {error}; title={:?}; vm={:?}",
                        runtime.session.game_settings().title,
                        runtime.session.vm().stats(),
                    )
                });
            if started.elapsed() >= progress_at {
                eprintln!(
                    "{kind}: elapsed={:.1}s, logical={:.1}s, frame={frame}, title={:?}, state={:?}, activities={}, presentation={:?}",
                    started.elapsed().as_secs_f64(),
                    logical_elapsed().as_secs_f64(),
                    runtime.session.game_settings().title,
                    runtime.session.state(),
                    runtime.session.activities_pending(),
                    runtime.projection_stamp()
                );
                progress_at = started.elapsed() + Duration::from_secs(30);
            }
            assert!(
                started.elapsed() < timeout,
                "{kind} scenario did not finish within {timeout:?}: {}; title={:?}, frame={frame}, state={:?}, jump={}, tasks={}, activities={}, presentation={:?}",
                path.display(),
                runtime.session.game_settings().title,
                runtime.session.state(),
                runtime.session.jumping(),
                runtime.has_runnable_tasks(),
                runtime.session.activities_pending(),
                runtime.projection_stamp()
            );
            let requested_exit = runtime.session.state() == StoryState::Cancelled
                && runtime.session.exit_requested()
                && runtime.session.fault().unwrap().is_none();
            assert!(
                matches!(
                    runtime.session.state(),
                    StoryState::Running | StoryState::Finished
                ) || requested_exit
                    || runtime.session.start_requested().is_some(),
                "{kind}: {:?}; fault={:?}",
                runtime.session.state(),
                runtime.session.fault()
            );
            if requested_exit {
                captures.cancel_pending();
            }
            if (runtime.session.state() == StoryState::Finished || requested_exit)
                && !runtime.needs_tick()
            {
                captures.cancel_pending();
                break;
            }
            if !requested_exit && runtime.session.state() == StoryState::Running {
                let next = runtime.session.reader().identity();
                if next != identity {
                    identity = next;
                    replacements += 1;
                    captures.new_session();
                    (bridge, root) = captures.bridge(&runtime);
                }
                if captures.drive(&mut runtime) {
                    runtime.wake_input();
                }
                captures.present(
                    &mut runtime,
                    &mut bridge,
                    root,
                    frame,
                    logical_elapsed().as_nanos() as u64,
                );
                let driver = &mut runtime;
                let mut input = false;
                // Enter press/release each use a newly accepted CPU frame, just
                // like pointer input. Consume a marker only after the Session
                // reports the actual manual advance on its current dialogue.
                if advance_phase == 2 {
                    if matches!(driver.session.reader().view().interaction,
                        Some(InteractionView::Dialogue(dialogue)) if dialogue.advance_requested())
                    {
                        eprintln!(
                            "{kind}: manual Enter accepted {:?}",
                            advances.next().unwrap()
                        );
                        advance_phase = 0;
                    }
                } else if advance_phase == 1
                    || advances
                        .peek()
                        .is_some_and(|title| title.as_str() == driver.session.game_settings().title)
                {
                    use reel_ui::core::{TextEvent, keyboard};
                    let released = advance_phase == 1;
                    let outcome = driver
                        .handle_text(
                            &mut bridge,
                            TextEvent::Keyboard(keyboard::KeyboardEvent {
                                state: if released {
                                    keyboard::KeyState::Up
                                } else {
                                    keyboard::KeyState::Down
                                },
                                key: keyboard::Key::Named(keyboard::NamedKey::Enter),
                                code: keyboard::Code::Enter,
                                location: keyboard::Location::Standard,
                                modifiers: Default::default(),
                                repeat: false,
                                is_composing: false,
                            }),
                        )
                        .unwrap();
                    eprintln!("{kind}: manual Enter released={released}: {outcome:?}");
                    advance_phase = if released { 2 } else { 1 };
                    input = true;
                }

                if pointer_events.is_empty()
                    && let Some(&&(capture, [x, y])) = clicks.peek()
                    && captures.stats().count >= capture
                {
                    let size = driver
                        .session
                        .game_settings()
                        .canvas_size
                        .unwrap_or([640, 420]);
                    assert!(
                        x < f64::from(size[0]) && y < f64::from(size[1]),
                        "scenario click is outside the accepted canvas"
                    );
                    let [window_x, window_y] = captures.window_point(&bridge, root, [x, y]);
                    pointer_events.extend(support::click_events(
                        window_x,
                        window_y,
                        reel_ui::core::PointerType::Mouse,
                    ));
                    clicks.next();
                    eprintln!("{kind}: pointer click after capture {capture} at ({x}, {y})");
                }
                // Move, press and release each pass through a separate runtime
                // tick and the actual accepted frame's input routing.
                if let Some(event) = pointer_events.pop_front() {
                    driver.handle_pointer(&mut bridge, event).unwrap();
                    input = true;
                }
                if input {
                    runtime.wake_input();
                }
            }
            // Give filesystem/resource workers CPU time between presentation attempts.
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!runtime.session.cleanup_pending());
        if let Some(key) = std::env::var_os("REEL_SCENARIO_COMPLETED_KEY") {
            let key = key.to_str().expect("scenario completion key must be UTF-8");
            assert!(
                directory.read_data(key).unwrap().is_some(),
                "{kind}: missing persistent completion {key:?}"
            );
            eprintln!("{kind}: persistent completion {key:?} published");
        }
        assert!(
            clicks.next().is_none() && pointer_events.is_empty(),
            "scenario ended before its configured clicks"
        );
        assert!(
            advances.next().is_none() && advance_phase == 0,
            "scenario ended before all manual Advance markers were consumed"
        );
        audio_stats.push(audio.stats());
        if gpu_capture {
            eprintln!("{kind} GPU captures: {:?}", captures.stats());
            capture_stats.push(captures.stats());
        } else {
            assert_eq!(
                captures.stats().count,
                0,
                "presentation-only scenario captured pixels"
            );
        }
        eprintln!(
            "{kind}: {} completed; time_scale={time_scale}, frames={frame}, session_replacements={replacements}, audio={:?}",
            path.display(),
            audio.stats()
        );
        captures.finish();
    }
    (audio_stats, capture_stats)
}

#[test]
#[cfg(feature = "native-tests")]
fn project_scenario_pointer_clicks_reach_modal_buttons_after_accepted_frames() {
    let project = scenario_project();
    let source = project.path().join("src/main.aside");
    std::fs::write(
        &source,
        r##"
        fn main() {
            game.configure(width:64, height:64);
            let clicked=completion();
            let root=stack(width:64,height:64,background:"#ff0000") {
                button(width:64,height:64,on_click:|| clicked.reject("background click"));
            };
            stage.replace(root);
            scope(body:|s| {
                s.add(root,input(width:64,height:64,modal:true) {
                    button(x:16,y:16,width:32,height:32,decorated:false,background:"#0000ff",
                        on_click:|| clicked.resolve(true));
                });
                await stage.presented(); await stage.capture();
                if !(await clicked) {throw "modal click missing";}
                if clicked.resolve(true) {throw "modal click was not settled";}
            });
            await stage.presented();
            stage.replace(stack());
        }
    "##,
    )
    .unwrap();
    let (_, stats) = execute_project_with_capture(
        project.path(),
        Duration::from_secs(30),
        true,
        &[(1, [32., 32.])],
        false,
    );
    assert_eq!(stats.len(), 2);
    for capture in stats {
        assert_eq!(capture.count, 1);
        assert_eq!(capture.center, [0, 0, 255, 255]);
    }
}

#[test]
#[cfg(feature = "native-tests")]
fn project_scenario_gpu_capture_roundtrips_png_images_and_particles_at_canvas_size() {
    let project = scenario_project();
    image::RgbaImage::from_pixel(2, 2, image::Rgba([0, 0, 255, 255]))
        .save(project.path().join("resources/blue.png"))
        .unwrap();
    let source = project.path().join("src/main.aside");
    std::fs::write(
        &source,
        r##"
fn main() {
            game.configure(width: 960, height: 540);
            let ink = particles("blue.png", x: 480, y: 270, seed: 7);
            stage.replace(stack(width: 960, height: 540, background: "#ff0000") {
                image("blue.png", x: 800, width: 160, height: 540);
                ink;
            });
    emit(ink, burst:1, lifetime:60, size:32, velocity_y:0,
                spread_x:0, spread_y:0, opacity_end:1);
    await stage.presented();
    let png=await stage.capture();
    await persistent.write("capture",png);
    let stored=await persistent.read("capture");
    if png!=stored {throw "lost PNG";}
    stage.replace(image(stored,width:960,height:540));
            await stage.presented();
            await stage.capture();
        }
    "##,
    )
    .unwrap();
    let (_, stats) =
        execute_project_with_capture(project.path(), Duration::from_secs(90), true, &[], true);
    assert_eq!(stats.len(), 2, "source and actual ASB must both render");
    for captured in stats {
        assert_eq!(captured.count, 2);
        assert_eq!(
            captured.size,
            [960, 540],
            "capture used the helper's old viewport"
        );
        assert!(
            captured.center[0] <= 3
                && captured.center[1] <= 3
                && captured.center[2] >= 252
                && captured.center[3] == 255,
            "stored PNG lost its particle: {:?}",
            captured.center
        );
        assert_eq!(
            captured.right,
            [0, 0, 255, 255],
            "stored PNG lost its source image"
        );
    }
}

#[test]
fn project_scenario_copies_saved_state_without_capturing_current_state() {
    let project = scenario_project();
    std::fs::write(
        project.path().join("src/main.aside"),
        r#"
fn main() {story.play("copies",{value:1});}
fn copy_save(w) {
            await stage.presented();
            let saved = saves.save("source", title: "Original save");
            if await saved != null || saved.status != "succeeded" {
                throw "save operation result";
            }
            w.value = 9;
            let copied = saves.copy(source: "source", destination: "backup");
            if await copied != null || copied.status != "succeeded" {
                throw "copy operation result";
            }
            if w.value != 9 { throw "copy changed the current session"; }
            let slots = await saves.list();
            if slots.len() != 2 || slots[0].id != "backup" || slots[1].id != "source"
                || slots[0].title != "Original save"
                || slots[0].title != slots[1].title || slots[0].saved_at != slots[1].saved_at
                || slots[0].has_thumbnail != slots[1].has_thumbnail {
                throw "copy metadata changed";
            }
            await saves.copy("backup", "backup");
            let failed = saves.copy("missing", "backup");
            let mut rejected = false;
            try { await failed; } catch error { rejected = true; }
            if !rejected || failed.status != "failed" || failed.error == null {
                throw "missing source was accepted";
            }
            let mut invalid = 0;
            try { saves.copy("", "backup"); } catch error { invalid += 1; }
            try { saves.copy("source", ""); } catch error { invalid += 1; }
            if invalid != 2 { throw "empty slot identifier was accepted"; }
    let c=game.choice();
    c.select(c.options[0].id);
}
fn copies(w){
    stage.replace(stack(width:320,height:180));
    spawn(||copy_save(w));
    choose([{key:"done",label:"Done"}]);
}
    "#,
    )
    .unwrap();
    execute_project(project.path(), Duration::from_secs(90));
}

#[test]
fn edited_release_replays_the_saved_game_then_rebranches_through_accepted_buttons() {
    let project = scenario_project();
    let saves = tempfile::tempdir().unwrap();
    std::fs::write(
        project.path().join("resources/chime.wav"),
        include_bytes!("../../../tests/fixtures/assets/chime.wav"),
    )
    .unwrap();
    let chapter = r#"
fn main() {
    game.configure(width:640, height:420, text_speed:0);
    saves.track_history(true);
    story.play("trip",{score:0});
}
fn trip(data) {
    let bgm=audio.play("chime.wav", group:"music", looping:true, continuous:"trip");
    let token=stack(y:100,width:12,height:12);
    stage.replace(stack(width:640,height:420){
        token;
        button(x:0,width:90,height:48,on_click:||{let c=game.choice(); c.select(c.options[0].id);});
        button(x:100,width:90,height:48,on_click:||{let c=game.choice(); c.select(c.options[1].id);});
        button(x:200,width:90,height:48,on_click:||{await saves.save("crossing");});
        button(x:300,width:90,height:48,on_click:||{await saves.load("crossing"); throw "old load resumed";});
        button(x:400,width:90,height:48,on_click:||{await saves.jump(game.history()[0].group_id); throw "old jump resumed";});
    });
    await tween(token,x:24,duration:0.02).run();
    if token.x!=24 {throw "motion incomplete";}
    narrator("First");
    let road=choose([{key:"A",label:"East"},{key:"B",label:"West"}]);
    data.score+=story.record("round",||{
        let shot=choose([{key:"hit",label:"Hit"},{key:"miss",label:"Miss"}]);
        if shot=="hit" { return 7; }
        return 0;
    });
    narrator(f"COPY {road} {data.score}");
}"#;
    for (copy, original) in [("draft", true), ("修订", false)] {
        std::fs::write(
            project.path().join("src/main.aside"),
            chapter.replace("COPY", copy),
        )
        .unwrap();
        let output = tempfile::tempdir().unwrap();
        let (source, release) = scenario_files(project.path(), output.path(), None);
        let (mut game, mut audio, directory) =
            launch(if original { source } else { release }, saves.path());
        let mut display = scenario_capture::ScenarioCapture::cpu();
        let (mut bridge, root) = display.bridge(&game);
        let start = Instant::now();
        let mut frame = 0;
        let mut reach = |click: Option<f64>, expected: &str| {
            if let Some(x) = click {
                for event in support::click_events(x, 20., reel_ui::core::PointerType::Mouse) {
                    game.handle_pointer(&mut bridge, event).unwrap();
                }
                game.wake_input();
            }
            let mut presented = false;
            loop {
                let elapsed = start.elapsed();
                let ns = elapsed.as_nanos() as u64;
                let peak = audio.advance(elapsed);
                game.tick(SliceBudget::default(), || ns).unwrap();
                frame += 1;
                display.present(&mut game, &mut bridge, root, frame, ns);
                let reading = game.session.reader().view();
                let at = match reading.interaction {
                    Some(InteractionView::Dialogue(line))
                        if line.lines().iter().all(|l| l.playback_complete()) =>
                    {
                        line.text()
                    }
                    Some(InteractionView::Choice(c)) => c.options()[0].key(),
                    _ => "",
                };
                if bridge
                    .accepted_key()
                    .is_some_and(|k| k.frame_id().0 == frame)
                    && !game.session.jumping()
                    && (at == expected
                        || (expected == "saved" && !directory.list().unwrap().is_empty()))
                {
                    // Sample the offline mixer after this specific frame was accepted.
                    if presented && peak > 0.01 {
                        break;
                    }
                    presented = true;
                }
                assert!(
                    elapsed < Duration::from_secs(10),
                    "{copy}: expected {expected}, got {at}, {:?}",
                    game.session.state()
                );
                std::thread::sleep(Duration::from_millis(1));
            }
        };
        reach(None, "First");
        if original {
            reach(Some(550.), "A");
            reach(Some(40.), "hit");
            reach(Some(40.), "draft A 7");
            reach(Some(240.), "saved");
        } else {
            reach(Some(340.), "修订 A 7");
            reach(Some(440.), "First");
            reach(Some(550.), "A");
            reach(Some(140.), "hit");
            reach(Some(140.), "修订 B 0");
            let history: Vec<_> = game
                .session
                .reader()
                .view()
                .history
                .iter()
                .map(|g| g.text())
                .collect();
            assert_eq!(history, ["First", "修订 B 0"]);
        }
        game.close().unwrap();
        while !game.close_complete() {
            assert!(start.elapsed() < Duration::from_secs(15));
            audio.advance(start.elapsed());
            game.tick(SliceBudget::default(), || start.elapsed().as_nanos() as u64)
                .unwrap();
        }
        display.finish();
    }
}

#[test]
fn project_scenario_executes_assertions_across_save_and_new_session() {
    let project = scenario_project();
    let source = project.path().join("src/main.aside");
    std::fs::write(
        &source,
        r#"
fn main(){story.play("progress",{marker:17});}
fn progress(w) {
    stage.replace(stack(width:320,height:180));
            game.record("Chapter one\nAdditional detail");
            spawn(||{
                await stage.presented();
                await saves.save("checkpoint");
                let slots = await saves.list();
                if slots[0].title != "Chapter one" { throw "default save title lost the transcript"; }
                await persistent.write("progress", 42);
        let c=game.choice();
        c.select(c.options[0].id);
    });
    choose([{key:"done",label:"Done"}]);
            if w.marker != 17 || await persistent.read("progress") != 42 {
                throw "persistent rewind";
            }
            game.start(finish);
            throw "start returned to the old session";
        }
        fn finish() {
            if await persistent.read("progress") != 42 { throw "new session lost storage"; }
            await saves.delete("checkpoint");
            if (await saves.list()).len() != 0 { throw "slot not deleted"; }
            stage.replace(stack());
            await stage.presented();
        }
    "#,
    )
    .unwrap();
    execute_project(project.path(), Duration::from_secs(90));
}

#[test]
#[cfg(feature = "native-tests")]
fn project_scenario_blends_cropped_portrait_meshes_during_a_ui_transition() {
    let project = scenario_project();
    image::RgbaImage::from_pixel(16, 16, image::Rgba([0, 0, 255, 255]))
        .save(project.path().join("resources/cloth.png"))
        .unwrap();
    std::fs::write(
        project.path().join("src/main.aside"),
        r##"
        fn main() {
            game.configure(width: 960, height: 540);
            let base = model({turn: 0});
            let layer = model({turn: 1});
            let pose = model({turn: 0, hair: 0, mix: 0});
            let shapes = {turn: warp_field(8, 16, |u,v| (0.75, 0))};
            let actors = stack(width: 960, height: 540);
            for left in [90, 380, 670] {
                actors.add(image("cloth.png", fit: "stretch", width: 200, height: 850,
                    x: left, y: bind(pose.hair, scale: 10, offset: -155),
                    warp: (8, 16, shapes, pose)));
            }
            let panel = stack(width: 960, height: 72, y: 468, background: "#222222");
            stage.replace(stack(width: 960, height: 540, background: "#00ff00") {
                actors;
                panel;
            });
            blend_pose(pose, base, layer, bind(pose.mix)).run(owner: actors);
            spring(pose, {hair: bind(pose.turn)}).run(owner: actors);
            await stage.presented();
            await stage.capture();
            let change = keyframes(pose, [(0, {mix: 0}), (0.25, {mix: 1})]).run(owner: actors);
            stage.transition(target: panel, duration: 0.2, change: || {
                panel.add(text("A new pose", width: 500, height: 64));
            });
            await change;
            if pose.turn != 1 || pose.hair <= 0 { throw "pose driver stopped"; }
            await stage.presented();
            await stage.capture();
            actors.remove();
        }
        "##,
    )
    .unwrap();
    let (_, stats) =
        execute_project_with_capture(project.path(), Duration::from_secs(90), true, &[], false);
    assert_eq!(stats.len(), 2, "source and ASB should render");
    for capture in stats {
        assert_eq!(capture.count, 2);
        assert_eq!(capture.centers[0], [0, 0, 255, 255]);
        assert_eq!(capture.centers[1], [0, 255, 0, 255]);
    }
}

#[test]
fn project_scenario_mixes_audio_queue_across_pause_and_new_session() {
    let project = scenario_project();
    std::fs::write(
        project.path().join("resources/chime.wav"),
        include_bytes!("../../../tests/fixtures/assets/chime.wav"),
    )
    .unwrap();
    let source = project.path().join("src/main.aside");
    std::fs::write(
        &source,
        r#"
fn main(){stage.replace(stack(width:320,height:180));
            await stage.presented();
            let sound = audio.play("chime.wav", group: "music", volume: 0.5,
                looping: true, loop_start: 0.02, loop_end: 0.2);
            if !(await sound.at(0.03)) {throw "queue position not reached";}
            sound.pause();
            await delay(0.02).run();
            audio.queue(sound, "chime.wav", start: 0.1);
    let position=sound.position();
    if position<=0 {throw "no PCM";}
    await delay(0.02).run();
    if sound.position()!=position {throw "paused transport moved";}
            sound.resume();
            if await sound != "Completed" || await sound != "Completed" {
                throw "resumed queue did not complete";
            }
            if sound.position() < 0.19 { throw "queue tail did not play"; }
            game.start(finish);
        }
        fn finish() {
            let sound = audio.play("chime.wav");
            if await sound != "Completed" || sound.position() < 0.19 {
                throw "new session lost media backend";
            }
        }
    "#,
    )
    .unwrap();
    for mixed in execute_project(project.path(), Duration::from_secs(90)) {
        assert!(mixed.frames > 0, "offline device did not consume frames");
        assert!(
            mixed.peak > 0.01,
            "decoded fixture produced no audible PCM: {mixed:?}"
        );
    }
}

#[test]
fn project_scenario_loads_effects_catalogs_images_and_audio_from_release_archives() {
    let project = scenario_project();
    image::RgbaImage::from_pixel(2, 2, image::Rgba([0, 0, 255, 255]))
        .save(project.path().join("resources/tile.png"))
        .unwrap();
    std::fs::write(
        project.path().join("resources/chime.wav"),
        include_bytes!("../../../tests/fixtures/assets/chime.wav"),
    )
    .unwrap();
    std::fs::write(
        project.path().join("src/main.aside"),
        r#"
        fn tint(pixel, amount: float = 0.5) -> (float, float, float, float) {
            let (r, g, b, a) = pixel.sample(pixel.uv);
            (r, g, b * amount, a)
        }
fn main() {
            localization.set_locale("en");
            let caption = tr("原文", {en: "Prepared resources"});
            if caption != "Prepared resources" { throw "packaged translation missing"; }
            let page = stack(width: 64, height: 64, effect: effect(tint)) {
                image("tile.png", width: 64, height: 64);
            };
            stage.replace(page);
    await stage.presented(owner:page);
    if tr("再见",{en:"Packaged"})!="Packaged" {
                throw "packaged catalog missing";
            }
            if await audio.play("chime.wav", owner:page) != "Completed" {
                throw "packaged audio failed";
            }
            page.remove();
        }
    "#,
    )
    .unwrap();
    for mixed in execute_project(project.path(), Duration::from_secs(30)) {
        assert!(
            mixed.peak > 0.01,
            "packaged audio produced no PCM: {mixed:?}"
        );
    }
}

#[test]
fn project_scenario_media_position_cue_with_real_audio() {
    let project = scenario_project();
    std::fs::write(
        project.path().join("resources/chime.wav"),
        include_bytes!("../../../tests/fixtures/assets/chime.wav"),
    )
    .unwrap();
    let source = project.path().join("src/main.aside");
    std::fs::write(
        &source,
        r#"
fn main(){
    let sound=audio.play("chime.wav",paused:true);
    let cursor=derive(||sound.position());
            let marker=stack(width:20,height:20,x:derive(||cursor.value*100));
            stage.replace(stack(width:320,height:180){marker;});
            await stage.presented();
            if sound.position()!=0 || marker.x!=0 {throw "paused loading advanced";}
            let cue=sound.at(0.125);
            sound.seek(0.05);
            if sound.position()!=0.05 {throw "seek observation";}
            await stage.presented();
            if marker.x!=5 {throw "seek binding";}
            sound.resume();
            if !(await cue) || !(await cue) {throw "position wait";}
            if sound.position()<0.125 {throw "cue preceded observed position";}
            if await sound!="Completed" {throw "audio terminal";}
            await stage.presented();
            if marker.x<24 {throw "final reactive position";}
            if !(await sound.at(sound.position())) {throw "final threshold";}
            if await sound.at(1) {throw "early ending reported arrival";}
        }
    "#,
    )
    .unwrap();
    for mixed in execute_project(project.path(), Duration::from_secs(30)) {
        assert!(mixed.frames > 0);
        assert!(mixed.peak > 0.01, "real decoded PCM was not consumed");
    }
}

#[test]
fn segmented_dialogue_resumes_after_deferred_skip_and_auto_advance() {
    let project = scenario_project();
    let source = project.path().join("src/main.aside");
    std::fs::write(
        &source,
        r#"
        fn main() {
            game.configure(text_speed:0);
            let owner = stack(width:64, height:64);
            stage.replace(owner);
            for skipping in [true, false] {
                if skipping {game.reading().set_skip(true, unread:true);}
                else {game.reading().set_auto(true, delay:0.01);}
                let line = narrator("Deferred advance", wait:false);
                await stage.presented(owner:owner);
                await delay(0.02).run(owner:owner);
                if !game.dialogue().ready {throw "deferred line was not revealed";}
                line.wait();
                line.append(" and another segment", wait:false);
                await stage.presented(owner:owner);
                await delay(0.02).run(owner:owner);
                if !game.dialogue().ready {throw "appended line was not revealed";}
                line.wait();
                line.append(" and a waiting segment");
                if game.dialogue().text!="Deferred advance and another segment and a waiting segment" {
                    throw "waiting append did not retain its open speech";
                }
                if !game.dialogue().active {throw "open dialogue was retired";}
            }
            game.reading().set_auto(false);
            game.reading().set_skip(false);
            let timed=narrator(rich("Timed[next]"),wait:false,reveal_skippable:false);
            timed.wait();
            timed.append(rich(" continuation[pause=0.01][next]"));
            if game.dialogue().text.plain!="Timed continuation" {throw "waiting append did not honor next";}
        }
        "#,
    )
    .unwrap();
    execute_project(project.path(), Duration::from_secs(15));
}

#[test]
fn offline_audio_clock_preserves_fractional_time_and_releases_retired_outputs() {
    let mut audio = audio::AudioClock::default();
    let media = audio.factory(Assets::directory(
        AssetOptions::default(),
        reel_package::resource_target::ResourceTarget::default().directory(std::env::temp_dir()),
    ));
    let player = media();
    audio.advance(Duration::from_nanos(10_417));
    assert_eq!(audio.stats().frames, 0);
    audio.advance(Duration::from_nanos(20_834));
    assert_eq!(audio.stats().frames, 1);
    for _ in 0..100 {
        audio.advance(Duration::from_nanos(20_834));
    }
    assert_eq!(audio.stats().frames, 1, "VM slices must not add audio time");
    audio.advance(Duration::from_secs(1));
    assert_eq!(audio.stats().frames, 48_000);
    drop(player);
    audio.advance(Duration::from_secs(2));
    assert_eq!(
        audio.stats().frames,
        48_000,
        "clock retained a retired output"
    );
}
