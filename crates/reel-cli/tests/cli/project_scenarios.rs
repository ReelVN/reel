//! Self-checking projects with CPU or opt-in GPU presentation, offline audio and isolated storage.
use crate::support::{audio, author as support, scenario_capture};

use reel_core::{budget::QueueLimits, wake::WakeSignal};
use reel_engine::{
    Epoch, InteractionView, Reading, SessionId,
    aside::{SliceBudget, VmLimits},
};
use reel_package::resource_target::ResourceTarget;
use reel_player::{
    assets::{AssetOptions, Assets},
    distribution::FileStory,
    saves::{DirectorySaves, SaveService, SaveStorage},
    session::{Game, StoryState},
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
    execute_project_with_capture(path, timeout, false, &[], false).0
}

fn scenario_files(path: &Path, package_directory: &Path) -> (FileStory, FileStory) {
    let loaded =
        reel_cli::project::load(path).unwrap_or_else(|error| panic!("{:?}", error.failure));
    let checked = loaded.check().unwrap();
    let entry = reel_cli::project::ENTRY;
    let artifact =
        reel_cli::build_export(&checked, entry, reel_cli::BuildProfile::Release).unwrap();
    let output = package_directory.join("distribution");
    reel_cli::distribution::export(
        &loaded,
        &artifact,
        &reel_cli::distribution::ExportOptions {
            progress: &|_, _| {},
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
            runtime: None,
        },
    )
    .unwrap();
    let target = ResourceTarget::default();
    let debug =
        reel_cli::prepare_build(&checked, Some(entry), reel_cli::BuildProfile::Debug).unwrap();
    reel_cli::distribution::pack_build(&loaded, debug, &target, &|_, _| {}).unwrap();
    let open = |path: &Path| {
        reel_player::distribution::load(path, None)
            .unwrap()
            .into_file_story(target.clone())
            .unwrap()
    };
    (
        open(&reel_cli::project::build_path(
            &loaded.project_root,
            &target,
            reel_cli::BuildProfile::Debug,
        )),
        open(&output.join("game.asb")),
    )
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
        options.translations,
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
    let package_directory = tempfile::tempdir().unwrap();
    let (debug, packaged) = scenario_files(path, package_directory.path());
    let mut audio_stats = Vec::new();
    let mut capture_stats = Vec::new();
    for (kind, game) in [("packed build", debug), ("release", packaged)] {
        let saves = tempfile::tempdir().unwrap();
        let (mut runtime, mut audio, _) = launch(game, saves.path());
        let mut captures = if gpu_capture {
            scenario_capture::ScenarioCapture::new(first_capture_pressure)
        } else {
            scenario_capture::ScenarioCapture::cpu()
        };
        runtime.set_frame_capture_enabled(gpu_capture);
        let (mut bridge, mut root) = support::bridge(&runtime);
        let mut identity = runtime.session.reader().identity();
        let mut clicks = clicks.iter().peekable();
        let mut pointer_events = VecDeque::new();
        let started = Instant::now();
        let slice_ns = Duration::from_millis(2).as_nanos() as u64;
        let mut frame = 0;
        loop {
            frame += 1;
            audio.advance(started.elapsed());
            // Match the window host: native continuations share one frame's CPU
            // deadline. A budget slice must not advance game time by one frame.
            let deadline = started.elapsed().as_nanos() as u64 + slice_ns;
            runtime
                .tick(
                    SliceBudget {
                        deadline_ns: Some(deadline),
                        ..Default::default()
                    },
                    || started.elapsed().as_nanos() as u64,
                )
                .unwrap_or_else(|error| {
                    panic!(
                        "{kind} frame {frame}: {error}, fault={:?}",
                        runtime.session.fault()
                    )
                });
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
                    captures.new_session();
                    (bridge, root) = support::bridge(&runtime);
                }
                if captures.drive(&mut runtime) {
                    runtime.wake_input();
                }
                captures.present(
                    &mut runtime,
                    &mut bridge,
                    root,
                    frame,
                    started.elapsed().as_nanos() as u64,
                );
                let driver = &mut runtime;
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
                    runtime.wake_input();
                }
            }
            // Give filesystem/resource workers CPU time between presentation attempts.
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!runtime.session.cleanup_pending());
        assert!(
            clicks.next().is_none() && pointer_events.is_empty(),
            "scenario ended before its configured clicks"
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
    assert_eq!(
        stats.len(),
        2,
        "packed and exported builds must both render"
    );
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
        include_bytes!("../../../../tests/fixtures/assets/chime.wav"),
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
        let (debug, release) = scenario_files(project.path(), output.path());
        let (mut game, mut audio, directory) =
            launch(if original { debug } else { release }, saves.path());
        let mut display = scenario_capture::ScenarioCapture::cpu();
        let (mut bridge, root) = support::bridge(&game);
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
    assert_eq!(stats.len(), 2, "packed and exported builds should render");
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
        include_bytes!("../../../../tests/fixtures/assets/chime.wav"),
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
fn project_scenario_loads_effects_translations_images_and_audio_from_release_archives() {
    let project = scenario_project();
    let resources = project.path().join("resources");
    std::fs::create_dir(resources.join("tl")).unwrap();
    std::fs::write(resources.join("tl/en.jsonl"), r#"["原文","base"]"#).unwrap();
    let overlay = resources.join(format!("@{}/tl", ResourceTarget::default().as_str()));
    std::fs::create_dir_all(&overlay).unwrap();
    std::fs::write(
        overlay.join("en.jsonl"),
        r#"["原文","Prepared resources"]
["旁注",null]
["再见","Packaged"]"#,
    )
    .unwrap();
    image::RgbaImage::from_pixel(2, 2, image::Rgba([0, 0, 255, 255]))
        .save(project.path().join("resources/tile.png"))
        .unwrap();
    std::fs::write(
        project.path().join("resources/chime.wav"),
        include_bytes!("../../../../tests/fixtures/assets/chime.wav"),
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
            let caption = tr("原文");
            if caption != "Prepared resources" || tr("旁注") != "" { throw "translation missing"; }
            let page = stack(width: 64, height: 64, effect: effect(tint)) {
                image("tile.png", width: 64, height: 64);
            };
            stage.replace(page);
    await stage.presented(owner:page);
    if tr("再见")!="Packaged" {
                throw "packaged translation missing";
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
        include_bytes!("../../../../tests/fixtures/assets/chime.wav"),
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

#[test]
fn title_screen_loads_typed_story_state_with_live_context_and_resumes() {
    let project = scenario_project();
    let saves = tempfile::tempdir().unwrap();
    let chapters = r#"
pub class StoryState {
    let mut step: string = "ch1";
    let mut score: int = 10;
}

pub fn chapter(state: StoryState, ctx: {root: Node, pref: string}) -> StoryState | null {
    if !(state is StoryState) { throw "expected StoryState instance"; }
    ctx.root.add(button(x: 0, width: 90, height: 48, on_click: || {
        await saves.save("slot1");
    }));
    narrator(f"first:{state.step}:{ctx.pref}");
    state.score += 5;
    narrator(f"second:{state.score}:{ctx.pref}");
    state.step = "done";
    state
}
"#;
    let script = r#"
use chapters::StoryState;

let GAME_ID = "demo";

fn setup_scene(state: StoryState) -> {root: Node, pref: string} {
    let root = stack(width: 640, height: 420);
    stage.replace(root);
    let pref = await persistent.read("pref", default: "v1");
    { root, pref }
}

fn after_load(next: StoryState | null) {
    if next == null || !(next is StoryState) { throw "resume lost StoryState"; }
    if next.step != "done" || next.score != 15 { throw "resume state mismatch"; }
    await persistent.write("resumed", true);
    game.exit();
}

fn main() {
    game.configure(width: 640, height: 420, text_speed: 0);
    story.configure(game_id: GAME_ID, context: setup_scene, resume: after_load);
    let mode = await persistent.read("mode", default: "record");
    if mode == "record" {
        story.play("chapters::chapter", StoryState());
        await persistent.write("pref", "v2");
        await persistent.write("mode", "load");
        game.exit();
        return;
    }
    let root = stack(width: 640, height: 420);
    stage.replace(root);
    root.add(button(x: 200, width: 90, height: 48, on_click: || {
        await saves.load("slot1");
        throw "title load should not resume old button";
    }));
    stage.show(root, |_page| stack(width: 1, height: 1));
}
"#;
    std::fs::write(project.path().join("src/chapters.aside"), chapters).unwrap();
    std::fs::write(project.path().join("src/main.aside"), script).unwrap();
    let output = tempfile::tempdir().unwrap();
    let (debug, release) = scenario_files(project.path(), output.path());

    // Run 1 (packed debug build): record save in chapter, update persistent "pref" to "v2", exit.
    {
        let (mut game, mut audio, directory) = launch(debug, saves.path());
        let mut display = scenario_capture::ScenarioCapture::cpu();
        let (mut bridge, root) = support::bridge(&game);
        let start = Instant::now();
        let mut frame = 0u64;
        let mut reach = |click: Option<f64>, target: Option<&str>| {
            if let Some(x) = click {
                for event in support::click_events(x, 20., reel_ui::core::PointerType::Mouse) {
                    game.handle_pointer(&mut bridge, event).unwrap();
                }
                game.wake_input();
            }
            loop {
                let elapsed = start.elapsed();
                let ns = elapsed.as_nanos() as u64;
                audio.advance(elapsed);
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
                    _ => "",
                };
                if let Some(expected) = target {
                    if bridge
                        .accepted_key()
                        .is_some_and(|k| k.frame_id().0 == frame)
                        && !game.session.jumping()
                        && (at == expected
                            || (expected == "saved" && !directory.list().unwrap().is_empty()))
                    {
                        return;
                    }
                } else if game.session.state() != StoryState::Running {
                    assert!(
                        matches!(
                            game.session.state(),
                            StoryState::Finished | StoryState::Cancelled
                        ),
                        "run1 faulted: {:?}",
                        game.session.state()
                    );
                    return;
                }
                assert!(
                    elapsed < Duration::from_secs(15),
                    "run1 expected {target:?}, got {at:?}, state={:?}",
                    game.session.state()
                );
                std::thread::sleep(Duration::from_millis(2));
            }
        };
        reach(None, Some("first:ch1:v1"));
        reach(Some(40.0), Some("saved"));
        reach(Some(550.0), Some("second:15:v1"));
        reach(Some(550.0), None);
    }

    // Run 2 (release): boot to title screen, click Load (x=240), verify live pref="v2", advance -> after_load -> exit.
    {
        let (mut game, mut audio, _dir) = launch(release, saves.path());
        let mut display = scenario_capture::ScenarioCapture::cpu();
        let (mut bridge, root) = support::bridge(&game);
        let start = Instant::now();
        let mut frame = 0u64;
        let mut clicked_load = false;
        let mut clicked_first = false;
        let mut saw_second_v2 = false;
        loop {
            let elapsed = start.elapsed();
            let ns = elapsed.as_nanos() as u64;
            audio.advance(elapsed);
            game.tick(SliceBudget::default(), || ns).unwrap();
            frame += 1;
            display.present(&mut game, &mut bridge, root, frame, ns);
            let accepted = bridge
                .accepted_key()
                .is_some_and(|k| k.frame_id().0 == frame);
            if accepted
                && !clicked_load
                && !game.session.has_save_requests()
                && !game.session.save_results_pending()
                // A frame can be accepted before the asynchronous mode read
                // creates the title button. Wait for the actual input target.
                && let Some(view) = bridge.accepted_key().and_then(|key| bridge.accepted_geometry(key))
                && let Some(hit) = view.hit_test(reel_ui::kurbo::Point::new(240., 20.))
                && view.get(hit).is_some_and(|node| node.size == reel_ui::kurbo::Size::new(90., 48.))
            {
                clicked_load = true;
                for event in support::click_events(240.0, 20., reel_ui::core::PointerType::Mouse) {
                    game.handle_pointer(&mut bridge, event).unwrap();
                }
                game.wake_input();
            }
            if accepted
                && !game.session.jumping()
                && let Some(InteractionView::Dialogue(line)) =
                    game.session.reader().view().interaction
                && line.lines().iter().all(|l| l.playback_complete())
            {
                if line.text() == "first:ch1:v2" && !clicked_first {
                    clicked_first = true;
                    for event in
                        support::click_events(550.0, 20., reel_ui::core::PointerType::Mouse)
                    {
                        game.handle_pointer(&mut bridge, event).unwrap();
                    }
                    game.wake_input();
                } else if line.text() == "second:15:v2" && !saw_second_v2 {
                    saw_second_v2 = true;
                    for event in
                        support::click_events(550.0, 20., reel_ui::core::PointerType::Mouse)
                    {
                        game.handle_pointer(&mut bridge, event).unwrap();
                    }
                    game.wake_input();
                }
            }
            if game.session.state() != StoryState::Running {
                assert!(
                    matches!(
                        game.session.state(),
                        StoryState::Finished | StoryState::Cancelled
                    ),
                    "run2 faulted: {:?}",
                    game.session.state()
                );
                break;
            }
            assert!(
                elapsed < Duration::from_secs(10),
                "run2 timed out: clicked_load={clicked_load} clicked_first={clicked_first} saw_second_v2={saw_second_v2} jumping={} jump_ready={} needs_storage={} state={:?} interaction={:?}",
                game.session.jumping(),
                game.session.jump_ready(),
                game.session.jump_needs_storage(),
                game.session.state(),
                game.session.reader().view().interaction.map(|i| match i {
                    InteractionView::Dialogue(d) => d.text().to_owned(),
                    InteractionView::Choice(_) => "<choice>".to_owned(),
                }),
            );
            std::thread::sleep(Duration::from_millis(2));
        }
        assert!(
            saw_second_v2,
            "loaded chapter did not see live updated pref=v2"
        );
    }
}
