//! Exercise the author button, storage lane, interpreter, frame, bridge and offline mixer together.
use super::*;
use crate::{
    player::{build_frame, session::PlayerSession},
    saves::{DirectorySaves, SaveStorage, SaveService},
};
use reel_engine::{InputAction, InputOutcome, aside::saves::SaveSlot};
use reel_core::{identity::SurfaceEpoch, wake::WakeSignal};
use std::{sync::Arc, time::Instant};

#[test]
fn chapter_jump_through_accepted_frame_and_audio() {
    let samples = std::env::var("REEL_JUMP_SAMPLES")
        .ok()
        .map(|v| v.parse::<usize>().unwrap())
        .unwrap_or(1);
    for (case, lines) in [
        ("hot", 8),
        ("long", if samples > 1 { 1000 } else { 20 }),
        ("cold", 64),
    ] {
        if std::env::var("REEL_JUMP_CASE").is_ok_and(|s| s != case) {
            continue;
        }
        measure(case, lines, samples);
    }
}

fn measure(case: &str, lines: usize, samples: usize) {
    let back = if case == "long" { 128 } else { 1 };
    let script = r#"
        fn main(){
            game.configure(width:640,height:420,text_speed:0);
            saves.track_history(true);
            story.play("chapter",{line:0});
        }
        fn chapter(data) {
            let music=audio.play("assets/chime.wav",group:"music",looping:true,continuous:"score");
            stage.replace(stack(width:640,height:420){
                button("Back",width:96,height:48,on_click:|event|{
                    REQUEST;
                    throw "a replaced callback resumed";
                });
                text(value:derive(||f"Page {data.line}"),y:80);
            });
            while data.line<COUNT { data.line+=1; narrator(f"Line {data.line}"); }
        }"#
    .replace("COUNT", &(lines + back).to_string())
    .replace(
        "REQUEST",
        if case == "cold" {
            r#"await saves.load("read")"#
        } else {
            "let h=game.history();await saves.jump(h[h.len()-OFFSET].group_id)"
        },
    )
    .replace("OFFSET", &(back + 1).to_string());
    let (media, pcm) = crate::media::tests::rig();
    let driver = AsideSessionUi::from_source(
        session(),
        &script,
        "jump",
        1,
        "main",
        "en",
        VmLimits::default(),
    )
    .unwrap()
    .with_media(Box::new(media))
    .unwrap();
    let folder = tempfile::tempdir().unwrap();
    let limits = QueueLimits {
        max_requests: 8,
        max_bytes: 16 << 20,
    };
    let saves = Arc::new(DirectorySaves::new(folder.path(), limits.max_bytes));
    let service = SaveService::new(saves.clone(), limits, WakeSignal::new(|| {}));
    let mut runtime = StoryRuntime::new(driver, Some(service));
    let start = Instant::now();
    let now = || start.elapsed().as_nanos() as u64;
    let tick = |story: &mut StoryRuntime| {
        story
            .tick(
                SliceBudget {
                    deadline_ns: Some(now() + 2_000_000),
                    ..Default::default()
                },
                now,
            )
            .unwrap();
        assert_eq!(
            story.driver().state(),
            crate::aside_session::StoryState::Running,
            "{:?}",
            story.driver().fault()
        );
    };
    let advance = |runtime: &mut StoryRuntime, steps: usize| {
        for _ in 0..steps {
            let s = runtime.host_driver().ui_mut().session_mut();
            let action = InputAction::Advance(s.view().interaction.unwrap().id());
            if s.handle_local_input(s.root_owner(), action.clone())
                .unwrap()
                == InputOutcome::Revealed
            {
                s.handle_local_input(s.root_owner(), action).unwrap();
            }
            runtime.wake_input();
            let until = now() + 5_000_000_000;
            loop {
                tick(runtime);
                let driver = runtime.driver();
                if driver.ui().session().view().interaction.is_some()
                    && driver.adapter().stage_ready()
                    && !driver.has_runnable_tasks()
                {
                    break;
                }
                assert!(now() < until, "dialogue did not settle");
            }
        }
    };
    let check = |driver: &AsideSessionUi, line: usize| {
        let Some(reel_engine::InteractionView::Dialogue(d)) =
            driver.ui().session().view().interaction
        else {
            panic!("expected dialogue")
        };
        assert_eq!(d.text(), format!("Line {line}"));
    };
    let until = now() + 5_000_000_000;
    while runtime.driver().ui().session().view().interaction.is_none() {
        tick(&mut runtime);
        assert!(now() < until);
    }
    advance(&mut runtime, lines - 1);
    check(runtime.driver(), lines);
    let until = now() + 5_000_000_000;
    while pcm.render() == 0. {
        tick(&mut runtime);
        assert!(now() < until, "music startup stalled");
    }
    if case == "cold" {
        let save = runtime.host_driver().story_save().unwrap();
        saves
            .write(
                SaveSlot {
                    id: "read".into(),
                    title: "Chapter".into(),
                    saved_at: 1,
                    has_thumbnail: false,
                },
                &save,
                None,
            )
            .unwrap();
    }
    let (bridge, root) = mount(runtime.driver().ui());
    let info = SurfaceInfo {
        physical_size: [640, 420],
        scale_factor: 1.,
        surface_epoch: SurfaceEpoch(1),
        color_encoding: ColorEncoding::Srgb,
        alpha_mode: AlphaMode::Opaque,
    };
    let mut presentation = Presentation::new(bridge, info);
    let mut backend = RecordingBackend::new(ConsumerLimits {
        max_frames: 1,
        max_events: 4,
        max_fixed_bytes: 16384,
    })
    .unwrap();
    backend.configure(info).unwrap();
    let pool = BudgetPool::new(
        BudgetCategory::CpuOutput,
        QueueLimits {
            max_requests: u32::MAX,
            max_bytes: 32 << 20,
        },
    );
    let mut host = Host::default();
    let mut player = PlayerSession::aside(runtime);
    for pass in 0..2 * samples {
        let story = player.story_mut().unwrap();
        let sample = pass / 2 + 1;
        let jump = pass % 2 != 0;
        if !jump {
            advance(story, back);
            check(story.driver(), lines + back);
        }
        let requested = now();
        if jump {
            for kind in ["move", "down", "up"] {
                story
                    .host_driver()
                    .handle_pointer(&mut presentation.bridge, mouse(kind, (30., 20.)))
                    .unwrap();
            }
            story.wake_input();
            while !story.driver().adapter().jump_ready() {
                tick(story);
                assert!(
                    now() - requested < 5_000_000_000,
                    "{case} jump {sample} stalled, seeking {}, tasks {}",
                    story.driver().adapter().jumping(),
                    story.driver().has_runnable_tasks()
                );
                std::thread::yield_now();
            }
        }
        player.sync(&mut presentation.bridge, root).unwrap();
        presentation.invalidate();
        let mut prepared = 0;
        let result = presentation
            .render(&mut backend, &mut host, |bridge, id, surface| {
                let frame = build_frame(bridge, root, id, surface, &pool, &[], &player)?;
                prepared = now() - requested;
                Ok(frame)
            })
            .unwrap();
        let accepted = now() - requested;
        let receipt = result.accepted.flatten().expect("bridge acceptance");
        player
            .presented(
                &presentation.bridge,
                &receipt,
                presentation.accepted_frame.as_ref().unwrap(),
                now(),
            )
            .unwrap();
        let peak = pcm.render();
        let audio = now() - requested;
        if jump {
            check(player.story().unwrap().driver(), lines);
        }
        assert!(peak > 0. && !player.story().unwrap().driver().adapter().jumping());
        assert!(backend.complete_render(backend.last_submission().unwrap()));
        presentation.poll(&mut backend, &mut Vec::new(), 4).unwrap();
        if jump {
            println!("jump {case} {lines} {sample} {prepared} {accepted} {audio}");
        }
    }
}
