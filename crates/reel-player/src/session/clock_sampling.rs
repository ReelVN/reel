//! Host continuation wakes preserve producer cadence; actual input samples time.
use super::*;
use reel_engine::{Epoch, Reading, SessionId, aside::VmLimits};

fn runtime(code: &str) -> Game {
    Game::from_source(
        Reading::new(SessionId(78), Epoch(1)).unwrap(),
        code,
        "clock_sampling",
        1,
        "main",
        "en",
        VmLimits::default(),
    )
    .unwrap()
}

fn settle(story: &mut Game, now: u64) {
    for _ in 0..10_000 {
        story.tick(SliceBudget::default(), || now).unwrap();
        if !story.needs_work() {
            return;
        }
    }
    panic!("host batch did not settle");
}

#[test]
fn particle_deadlines_do_not_accumulate_late_host_wakes_or_replay_missed_samples() {
    let mut story = runtime(
        r#"fn main() {
            let p=particles("spark.png"); stage.replace(p);
            emit(p,burst:1,rate:0,lifetime:10,duration:10);
            narrator("waiting");
        }"#,
    );
    settle(&mut story, 0);
    let mut now = 0;
    for frame in 1u64..=120 {
        let expected = (frame * 1_000_000_000).div_ceil(60);
        let deadline = story
            .wake_deadline(reel_core::clock::MonoTime(now))
            .unwrap()
            .0;
        assert!(
            deadline.abs_diff(expected) <= 1,
            "frame={frame}, deadline={deadline}, expected={expected}"
        );
        now = deadline + 400_000;
        settle(&mut story, now);
        assert_eq!(story.clock.sampled_ns(), now);
    }
    now += 125_000_000;
    settle(&mut story, now);
    assert_eq!(
        story.clock.sampled_ns(),
        now,
        "a late host samples actual time once"
    );
    let expected = ((now * 60 / 1_000_000_000 + 1) * 1_000_000_000).div_ceil(60);
    let deadline = story
        .wake_deadline(reel_core::clock::MonoTime(now))
        .unwrap()
        .0;
    assert!(deadline.abs_diff(expected) <= 1);
}

#[test]
fn animation_cadence_follows_high_refresh_displays_and_explicit_game_rates() {
    for (configured, display, rate) in [
        (0., 120_000, 120_000),
        (0., 144_000, 144_000),
        (0., 59_940, 59_940),
        (144., 60_000, 144_000),
    ] {
        for producer in [
            "let p=particles(\"spark.png\"); stage.replace(p); emit(p,burst:1,rate:0,lifetime:10,duration:10);",
            "let p=text(\"moving\"); stage.replace(p); tween(p,x:100,duration:10).run();",
        ] {
            let mut story = runtime(&format!(
                "fn main(){{ game.configure(frame_rate:{configured}); {producer} narrator(\"waiting\"); }}"
            ));
            story
                .session
                .set_window_info(std::sync::Arc::new(reel_core::window::WindowInfo {
                    refresh_rate_millihertz: Some(display),
                    ..Default::default()
                }));
            settle(&mut story, 0);
            let mut now = 0;
            for frame in 1u64..=300 {
                let expected = (frame * 1_000_000_000_000).div_ceil(rate);
                let deadline = story
                    .wake_deadline(reel_core::clock::MonoTime(now))
                    .unwrap()
                    .0;
                assert!(
                    deadline.abs_diff(expected) <= 1,
                    "rate={rate} frame={frame}: {deadline} != {expected}"
                );
                now = deadline + 400_000;
                settle(&mut story, now);
                assert_eq!(story.clock.sampled_ns(), now);
            }
        }
    }
}

#[test]
fn continuation_and_collection_wakes_do_not_oversample_a_running_clock() {
    let mut story = runtime(
        r#"fn main() {
            let timer=clock(interval:1.0/60);
            stage.replace(text("clock",x:derive(||timer.elapsed)));
            narrator("waiting");
        }"#,
    );
    settle(&mut story, 0);
    settle(&mut story, 16_666_667);
    let before = story.session.vm().stats();
    assert_eq!(story.clock.sampled_ns(), 16_666_667);
    for time in 17..33 {
        story
            .schedule_collection(CollectionTurn::Collector)
            .unwrap();
        settle(&mut story, time * 1_000_000);
        assert_eq!(story.clock.sampled_ns(), 16_666_667);
    }
    assert_eq!(
        story.session.vm().stats().native_entries,
        before.native_entries
    );
    settle(&mut story, 33_333_334);
    assert_eq!(story.clock.sampled_ns(), 33_333_334);
    let stage = story.session.stage();
    let x = stage.node(stage.root().unwrap()).unwrap().props.x;
    assert_eq!(x, 2. / 60.);
    // Compact derived reads need no native entry; the projected elapsed time
    // proves that the next producer deadline was actually sampled.
}

#[test]
fn budgeted_reactive_continuations_keep_one_sample_and_publish_the_whole_batch() {
    use std::cell::Cell;
    let mut story = runtime(
        r#"
        use std::math::curve;
        fn main() {
            let timer = clock(interval: 1.0 / 60);
            let motion = curve([{time: 0.0, value: 0.0}, {time: 10.0, value: 10.0}]);
            let root = stack();
            for i in 0..128 { root.add(stack(x: derive(|| motion.sample(timer.elapsed)))); }
            stage.replace(root);
            narrator("waiting");
        }
    "#,
    );
    settle(&mut story, 0);
    let before = story.session.vm().stats();
    // Charge deterministic CPU time to each budget check. The host still regains
    // control after each 2 ms slice and publishes only a complete reactive batch.
    let now = Cell::new(16_666_667u64);
    let mut sample = None;
    let mut delayed = 0;
    let mut wait_ns = 0;
    let mut turns = 0;
    loop {
        assert!(turns < 1000, "reactive clock batch failed to settle");
        turns += 1;
        story
            .tick(
                SliceBudget {
                    deadline_ns: Some(now.get() + 2_000_000),
                    ..Default::default()
                },
                || {
                    let value = now.get();
                    now.set(value + 10_000);
                    value
                },
            )
            .unwrap();
        assert_eq!(
            *sample.get_or_insert(story.clock.sampled_ns()),
            story.clock.sampled_ns()
        );
        if !story.needs_work() {
            break;
        }
        let deadline = story
            .wake_deadline(reel_core::clock::MonoTime(now.get()))
            .unwrap();
        let delay = deadline.0.saturating_sub(now.get());
        delayed += usize::from(delay != 0);
        wait_ns += delay;
        now.set(now.get() + delay);
        if story.session.stage_ready() {
            let stage = story.session.stage();
            for &child in &stage.node(stage.root().unwrap()).unwrap().children {
                assert!((stage.node(child).unwrap().props.x - 1.0 / 60.0).abs() < 1e-9);
            }
        }
    }
    assert!(turns > 1, "exercise multiple bounded host turns");
    assert_eq!(
        wait_ns, 0,
        "ready continuations do not sleep between host turns"
    );
    assert!(story.session.stage_ready());
    let stage = story.session.stage();
    let root = stage.node(stage.root().unwrap()).unwrap();
    assert_eq!(root.children.len(), 128);
    for &child in &root.children {
        assert!((stage.node(child).unwrap().props.x - 1.0 / 60.0).abs() < 1e-9);
    }
    let stats = story.session.vm().stats();
    println!(
        "reactive_schedule nodes=128 host_turns={turns} delayed_turns={delayed} wait_ns={wait_ns} vm_slices={} native_entries={} sample_ns={}",
        stats.slices - before.slices,
        stats.native_entries - before.native_entries,
        sample.unwrap()
    );
}
