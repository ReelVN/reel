//! Exercise the production tick -> redraw path with a ready derived transaction.
use super::*;
use crate::assets::{AssetOptions, Assets};
use std::time::Duration;

fn starting_player(code: &str) -> (Player<Backend>, Host) {
    let driver = Game::from_compiled(
        session(),
        reel_engine::aside::source::compile_story(code, "queued_redraw", 1, "main").unwrap(),
        "en",
        VmLimits::default(),
        Assets::directory(
            AssetOptions::default(),
            reel_package::resource_target::ResourceTarget::default().directory(
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../tests/fixtures/font-weight"),
            ),
        ),
        Default::default(),
    )
    .unwrap();
    let mut host = Host::default();
    let backend = Backend {
        inner: RecordingBackend::new(ConsumerLimits {
            max_frames: 2,
            max_events: 16,
        })
        .unwrap(),
        outcome: None,
        polls: 0,
        resources_available: false,
        configurations: Vec::new(),
        frames: Vec::new(),
        cancelled: Vec::new(),
    };
    let player = Player::new(
        driver,
        backend,
        &mut host,
        &PlayerOptions {
            logical_size: Some([640, 420]),
            canvas_size: Some([640, 420]),
            ..Default::default()
        },
    )
    .unwrap();
    (player, host)
}

fn ready_player(code: &str) -> (Player<Backend>, Host) {
    let (mut player, mut host) = starting_player(code);
    for _ in 0..1000 {
        player.tick(&mut host).unwrap();
        if !player.settings_pending() && player.content.as_ref().unwrap().frame_ready() {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(!player.settings_pending());
    assert!(player.content.as_ref().unwrap().frame_ready());
    (player, host)
}

#[test]
fn accepted_animation_frames_keep_the_sampling_deadline_while_script_waits() {
    let (mut player, mut host) = ready_player(
        r##"
        use std::math::sin;
        fn main() {
            game.configure(fonts:["400.ttf"]);
            let carrier=stack(mask_progress:0);
            stage.replace(stack(width:64,height:64,background:"#ff0000",
                x:derive(||100*carrier.mask_progress+sin(carrier.mask_progress))));
            await stage.presented();
            await tween(carrier,mask_progress:1,duration:1).run();
        }
    "##,
    );
    player.render(&mut host).unwrap();
    player
        .backend
        .inner
        .complete_render(player.backend.inner.last_submission().unwrap());
    player.poll_completions().unwrap();
    for _ in 0..100 {
        player.tick(&mut host).unwrap();
        let story = player.game_mut().unwrap();
        if !story.has_runnable_tasks() && !story.session.activities_pending() {
            break;
        }
    }
    assert!(!player.game_mut().unwrap().has_runnable_tasks());
    host.now = MonoTime(16_666_667);
    player.tick(&mut host).unwrap();
    let x = |player: &mut Player<Backend>| {
        player
            .game_mut()
            .unwrap()
            .session
            .stage()
            .nodes()
            .find(|node| node.props.width == Some(64.))
            .unwrap()
            .props
            .x
    };
    let sampled = x(&mut player);
    assert!(sampled > 0.);
    let native_entries = player
        .game_mut()
        .unwrap()
        .session
        .vm()
        .stats()
        .native_entries;
    player.render(&mut host).unwrap();
    player
        .backend
        .inner
        .complete_render(player.backend.inner.last_submission().unwrap());
    player.poll_completions().unwrap();
    for ms in 17..34 {
        host.now = MonoTime(ms * 1_000_000);
        player.tick(&mut host).unwrap();
        assert_eq!(
            x(&mut player),
            sampled,
            "sampling before deadline at {ms}ms"
        );
        assert_eq!(
            player
                .game_mut()
                .unwrap()
                .session
                .vm()
                .stats()
                .native_entries,
            native_entries
        );
    }
    host.now = MonoTime(33_333_334);
    player.tick(&mut host).unwrap();
    assert!(x(&mut player) > sampled);
}

fn accept_frame(player: &mut Player<Backend>, host: &mut Host) {
    player.render(host).unwrap();
    player
        .backend
        .inner
        .complete_render(player.backend.inner.last_submission().unwrap());
    player.poll_completions().unwrap();
}

fn settle_player(player: &mut Player<Backend>, host: &mut Host) {
    for _ in 0..1000 {
        player.tick(host).unwrap();
        let story = player.game_mut().unwrap();
        if !story.has_runnable_tasks()
            && !story.session.activities_pending()
            && story.session.stage_ready()
            && player
                .story_deadline(host.now)
                .is_none_or(|deadline| deadline > host.now)
        {
            return;
        }
    }
    panic!("player work did not settle");
}

fn animated_x(player: &mut Player<Backend>) -> f64 {
    player
        .game_mut()
        .unwrap()
        .session
        .stage()
        .nodes()
        .find(|node| node.props.width == Some(64.) && node.props.height == Some(64.))
        .unwrap()
        .props
        .x
}

#[test]
fn retained_candidate_keeps_finite_activity_deadlines_running() {
    let (mut player, mut host) = ready_player(
        r##"fn main() {
            game.configure(fonts:["400.ttf"]);
            let timer=clock(interval:1.0/60,paused:true);
            let node=stack(width:64,height:64,background:"#ff0000",
                x:derive(||timer.elapsed*1000));
            stage.replace(node); await stage.presented(); timer.resume();
            await delay(0.15).run(); timer.stop(); node.opacity=0.25;
            await stage.presented();
        }"##,
    );
    accept_frame(&mut player, &mut host);
    settle_player(&mut player, &mut host);
    host.now = MonoTime(20_000_000);
    settle_player(&mut player, &mut host);
    let sampled = animated_x(&mut player);
    player.backend.outcome = Some(Ok(PresentOutcome::Preparing));
    player.render(&mut host).unwrap();
    assert!(player.presentation.is_preparing());
    host.now = MonoTime(100_000_000);
    settle_player(&mut player, &mut host);
    assert_eq!(animated_x(&mut player), sampled);
    assert_eq!(player.story_deadline(host.now), Some(MonoTime(150_000_000)));
    host.now = MonoTime(150_000_001);
    settle_player(&mut player, &mut host);
    let story = player.game_mut().unwrap();
    assert_eq!(
        story.session.stage().nodes().next().unwrap().props.opacity,
        0.25
    );
    assert!(
        player.presentation.is_preparing(),
        "the recorded candidate retains its own lifetime"
    );
}

#[test]
fn queued_projection_preserves_clock_next_and_input_wakes() {
    let (mut player, mut host) = ready_player(
        r##"fn main() {
            game.configure(fonts:["400.ttf"]);
            let state=model({clicked:0.0});
            let timer=clock(interval:1.0/60,paused:true);
            let view=button(width:64,height:64,
                x:derive(||state.clicked*1000),
                on_click:|_|{state.clicked=timer.elapsed;});
            stage.replace(view); await stage.presented(); timer.resume();
            view.opacity=0.75;
            timer.next(); view.opacity=0.5;
            await delay(5).run(); timer.stop();
        }"##,
    );
    accept_frame(&mut player, &mut host);
    settle_player(&mut player, &mut host);
    assert_eq!(
        player.presentation.demand.model,
        crate::demand::Model::Pending
    );
    host.now = MonoTime(20_000_000);
    settle_player(&mut player, &mut host);
    assert_eq!(
        player
            .game_mut()
            .unwrap()
            .session
            .stage()
            .nodes()
            .next()
            .unwrap()
            .props
            .opacity,
        0.5
    );
    host.now = MonoTime(100_000_000);
    for kind in ["down", "up"] {
        player.dispatch_pointer(mouse(kind, (30., 30.))).unwrap();
    }
    settle_player(&mut player, &mut host);
    assert!(
        (animated_x(&mut player) - 100.).abs() < 0.001,
        "the callback reads a fresh settled clock despite the queued drawing"
    );
}
