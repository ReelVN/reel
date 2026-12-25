use super::*;
mod motion;

#[test]
fn repeating_tracks_keep_their_phase_without_extra_frame_requests() {
    let code = r#"fn opening() {
        game.configure(frame_rate: 60);
        let actor = stack();
        stage.replace(actor);
        repeat(sequence(
            tween(actor, x: 5, duration: 0.005),
            tween(actor, x: 0, duration: 0.005)
        )).run();
        repeat(keyframes(actor, [(0, {y: 0}), (0.008, {y: 8})])).run();
        narrator("waiting");
    }"#;
    let mut vm = models::prepared(code);
    models::drive(&mut vm, false);
    assert_eq!(
        vm.activities_poll_after(),
        Some(std::time::Duration::from_nanos(16_666_667))
    );
    assert_eq!(vm.activities_deadline_after(), None);
    advance_clock(&mut vm, 0.017, 1);
    vm.sync_stage().unwrap();
    let actor = vm.stage().node(vm.stage().root().unwrap()).unwrap();
    assert!((actor.props.x - 3.).abs() < 1e-6, "x = {}", actor.props.x);
    assert!((actor.props.y - 1.).abs() < 1e-6, "y = {}", actor.props.y);
}

#[test]
fn observable_clock_coalesces_deadlines_and_keeps_activity_ownership() {
    use std::time::Duration;
    let source = r#"fn dynamic(value) {value} fn opening() {
        let owner = stack(); stage.replace(owner);
        let timer = clock(interval: 60, owner: owner);
        let output = text("clock", x: bind(timer.ticks), y: bind(timer.elapsed));
        owner.add(output);
        let mut rejected = 0;
        try { clock(interval: 0); } catch e { rejected += 1; }
        try { dynamic(timer).ticks = 5; } catch e { rejected += 1; }
        try { timer.finish(); } catch e { rejected += 1; }
        if rejected != 3 { throw "clock contract"; }
        narrator("running");
        timer.pause();
        narrator("paused");
        timer.resume();
        narrator("resumed");
        timer.stop();
        if await timer != "Stopped" { throw "stop"; }
        let retired = clock(owner: owner);
        owner.remove();
        let mut cancelled = false;
        try { await retired; } catch e { cancelled = true; }
        if !cancelled { throw "owner cancellation"; }
    }"#;

    let mut vm = models::prepared(source);
    models::drive(&mut vm, false);
    let position = |vm: &Session| {
        let node = vm
            .stage()
            .nodes()
            .find(|n| n.kind == reel_ui::stage::NodeKind::Text("clock".into()))
            .unwrap();
        (node.props.x, node.props.y)
    };
    assert_eq!(position(&vm), (0., 0.));
    assert_eq!(vm.activities_poll_after(), Some(Duration::from_secs(60)));
    assert!(vm.continuous_time_pending());
    let allocations = vm.vm.heap().stats().chunk_allocations;
    advance_clock(&mut vm, 59., 1);
    assert_eq!(vm.vm.heap().stats().chunk_allocations, allocations);
    assert_eq!(vm.activities_poll_after(), Some(Duration::from_secs(1)));
    let work = advance_clock(&mut vm, 60_000_000., 1);
    assert!(
        work.work < 40,
        "a million missed ticks must be coalesced: {work:?}"
    );
    assert_eq!(vm.vm.heap().stats().chunk_allocations, allocations);
    models::drive(&mut vm, false);
    assert_eq!(position(&vm), (1_000_000., 60_000_000.));
    advance_dialogue(&mut vm);
    assert_eq!(vm.activities_poll_after(), None);
    assert!(
        !vm.continuous_time_pending(),
        "paused clocks have no sampling event"
    );
    advance_clock(&mut vm, 60_000_030., 1);
    advance_dialogue(&mut vm);
    assert_eq!(vm.activities_poll_after(), Some(Duration::from_secs(60)));
    assert!(vm.continuous_time_pending());
    advance_clock(&mut vm, 60_000_090., 1);
    models::drive(&mut vm, false);
    assert_eq!(position(&vm), (1_000_001., 60_000_060.));
    let id = vm.reading.view().interaction.unwrap().id();
    for _ in 0..2 {
        vm.reading
            .handle_local_input(vm.reading.root_owner(), InputAction::Advance(id))
            .unwrap();
    }
    models::drive(&mut vm, false);
    assert!(!vm.activities_need_time());
    assert!(!vm.activities.has_active());
    assert!(!vm.continuous_time_pending());
}

fn drive(vm: &mut Session) -> RunOutcome {
    loop {
        match next(vm) {
            RunOutcome::HostCall(ticket) => {
                dispatch_or_reject(vm, ticket, 256);
            }
            RunOutcome::Fault(id) => {
                let fault = vm.vm.delivery_fault(id).unwrap().unwrap();
                panic!(
                    "activity script: {} at {:?}",
                    vm.format_fault_value(fault).unwrap(),
                    fault.location
                );
            }
            other => {
                while vm.activities_pending() {
                    assert!(matches!(
                        vm.run_slice(
                            &mut None,
                            SessionBudget::Exact(SliceBudget::default()),
                            || 0
                        )
                        .unwrap(),
                        SessionStep::Progress
                    ));
                }
                return other;
            }
        }
    }
}
pub(super) fn advance_dialogue(vm: &mut Session) {
    reveal_and_advance(&mut vm.reading);
    assert!(matches!(drive(vm), RunOutcome::Waiting(_)));
}

pub(super) fn advance_clock(vm: &mut Session, seconds: f64, budget: u32) -> ActivityProgress {
    let mut total = ActivityProgress::default();
    for _ in 0..100_000 {
        let progress = vm.advance_time(seconds, budget).unwrap();
        assert!(progress.work <= budget);
        total.work += progress.work;
        total.woke |= progress.woke;
        if !progress.pending {
            return total;
        }
    }
    panic!("activity round did not finish");
}

#[test]
fn many_activities_use_bounded_time_slices_and_release_terminal_graphs() {
    let code = r#"fn opening() {
        let mut nodes = [];
        let mut last = null;
        for i in 0..160 {
            let node = text("particle", x: i);
            nodes.append(node);
            last = tween(node, y: 100, duration: 2).run();
        }
        stage.replace(stack(children: nodes));
        if await last != "Completed" { throw "completion"; }
        for node in nodes { if node.y != 100 { throw "partial frame"; } }
        true
    }"#;
    let mut vm = setup(code, Context::Ordinary);
    assert!(matches!(drive(&mut vm), RunOutcome::Waiting(_)));
    collect(&mut vm);
    let roots = vm.vm.heap().stats().roots;
    let chunks = vm.vm.heap().stats().chunk_allocations;
    let first = vm.advance_time(1., 1).unwrap();
    assert_eq!(first.work, 1);
    assert!(first.pending);
    // A time pass is sampled once, even when the host clock advances between slices.
    let mut work = first.work;
    loop {
        let step = vm.advance_time(1.5, 7).unwrap();
        assert!(step.work <= 7);
        work += step.work;
        if !step.pending {
            break;
        }
    }
    assert!(
        (160..=168).contains(&work),
        "one sample per graph node when hosts haven't changed: {work}"
    );
    vm.sync_stage().unwrap();
    for node in vm
        .stage()
        .nodes()
        .filter(|n| matches!(n.kind, reel_ui::stage::NodeKind::Text(_)))
    {
        assert_eq!(node.props.y, 50.);
    }
    assert_eq!(vm.vm.heap().stats().chunk_allocations, chunks);
    assert!(vm.advance_time(1.4, 1).is_err());
    let mut woke = false;
    loop {
        let step = vm.advance_time(2., 7).unwrap();
        woke |= step.woke;
        if !step.pending {
            break;
        }
    }
    assert!(woke);
    assert!(!vm.activities_need_time());
    assert!(vm.vm.heap().stats().roots < roots);
    assert!(matches!(drive(&mut vm), RunOutcome::Returned(_)));
    assert_eq!(returned(&mut vm).as_bool(), Some(true));
}

#[test]
fn composition_large_and_small_clock_steps_agree_on_delayed_takeover() {
    let source = r#"fn opening() {
        let node = text("moving");
        stage.replace(node);
        let old = tween(node, x: 100, duration: 2).run();
        let motion = sequence(tween(node, y: 10, duration: 1), tween(node, x: 200, duration: 1));
        let current = motion.run();
        if await current != "Completed" || node.x != 200 || node.y != 10 { throw "composed end"; }
        if await old != "Stopped" { throw "delayed takeover"; }
        node.x = 0;
        node.y = 0;
        motion.run().finish();
        if node.x != 200 || node.y != 10 { throw "description reuse"; }
        true
    }"#;
    for times in [&[1.5][..], &[0.25, 0.5, 1., 1.25, 1.5][..]] {
        let mut vm = setup(source, Context::Ordinary);
        assert!(matches!(drive(&mut vm), RunOutcome::Waiting(_)));
        for &time in times {
            advance_clock(&mut vm, time, 1);
            collect(&mut vm);
        }
        vm.sync_stage().unwrap();
        let props = &vm.stage().node(vm.stage().root().unwrap()).unwrap().props;
        assert_eq!((props.x, props.y), (125., 10.));
        assert!(advance_clock(&mut vm, 2., 1).woke);
        let outcome = drive(&mut vm);
        assert!(matches!(outcome, RunOutcome::Returned(_)), "{outcome:?}");
        assert_eq!(returned(&mut vm).as_bool(), Some(true));
    }
}

#[test]
fn nested_loops_reuse_the_graph_and_pause_the_whole_timeline() {
    let source = r#"fn opening() {
        let node = text("moving");
        stage.replace(node);
        let cycle = sequence(parallel(tween(node, x: 10, duration: 0.5), tween(node, y: 20, duration: 0.25)), tween(node, x: 0, y: 0, duration: 0.5));
        let activity = repeat(cycle).run();
        narrator("looping");
        activity.pause();
        narrator("paused");
        activity.resume();
        narrator("resumed");
        activity.stop();
        if await activity != "Stopped" { throw "stop loop"; }
        true
    }"#;
    let mut vm = setup(source, Context::Ordinary);
    assert!(matches!(drive(&mut vm), RunOutcome::Waiting(_)));
    collect(&mut vm);
    let before = vm.vm.heap().stats();
    for step in 1..=128 {
        advance_clock(&mut vm, step as f64 / 8., 3);
        if step % 8 == 0 {
            collect(&mut vm);
        }
    }
    let after = vm.vm.heap().stats();
    assert_eq!(
        after.chunk_allocations, before.chunk_allocations,
        "loops allocate no VM payload chunks"
    );
    assert_eq!(after.live_objects, before.live_objects);
    advance_clock(&mut vm, 16.25, 1);
    advance_dialogue(&mut vm);
    assert!(!vm.activities_need_time());
    advance_clock(&mut vm, 30., 1);
    vm.sync_stage().unwrap();
    assert_eq!(
        vm.stage().node(vm.stage().root().unwrap()).unwrap().props.x,
        5.
    );
    advance_dialogue(&mut vm);
    advance_clock(&mut vm, 30.25, 1);
    vm.sync_stage().unwrap();
    assert_eq!(
        vm.stage().node(vm.stage().root().unwrap()).unwrap().props.x,
        10.
    );
    reveal_and_advance(&mut vm.reading);
    assert!(matches!(drive(&mut vm), RunOutcome::Returned(_)));
    assert_eq!(returned(&mut vm).as_bool(), Some(true));
}

#[test]
fn deep_graph_admission_and_execution_survive_gc_between_every_work_slice() {
    let source = r#"fn opening() {
        let node = text("deep");
        stage.replace(node);
        let mut action = tween(node, x: 10, duration: 1);
        for i in 0..256 { action = sequence(action); }
        if await action.run() != "Completed" || node.x != 10 { throw "deep graph"; }
        true
    }"#;
    let mut vm = setup(source, Context::Ordinary);
    let mut slices = 0;
    loop {
        match next(&mut vm) {
            RunOutcome::HostCall(ticket) => {
                let dispatch = vm
                    .dispatch(&mut None, ticket, "en", NativeBudget::RetryMinimum(1))
                    .unwrap();
                if matches!(dispatch, NativeDispatch::Decoding { .. }) {
                    slices += 1;
                    collect(&mut vm);
                }
            }
            RunOutcome::Waiting(_) => break,
            other => panic!("deep admission: {other:?}"),
        }
    }
    assert!(slices >= 256);
    while vm.activities_pending() {
        vm.activities.drain(&mut vm.vm, 1).unwrap();
        collect(&mut vm);
    }
    let mut woke = false;
    for _ in 0..10_000 {
        let progress = vm.advance_time(1., 1).unwrap();
        collect(&mut vm);
        woke |= progress.woke;
        if !progress.pending {
            break;
        }
    }
    assert!(woke);
    assert!(matches!(drive(&mut vm), RunOutcome::Returned(_)));
    assert_eq!(returned(&mut vm).as_bool(), Some(true));
}

#[test]
fn skip_finishes_effects_only_in_the_selected_reading() {
    let code = r#"fn opening() {
        let outside = text("outside");
        let inside = text("inside");
        stage.replace(stack { outside; inside; });
        let parked = tween(outside, x: 10, duration: 100).run(skip: "finish");
        reading(body: |page: Scope| {
            let active = tween(inside, x: 10, duration: 100).run(owner: page, skip: "finish");
            game.reading().set_skip(true, unread: true);
            if await active != "Completed" || inside.x != 10 || outside.x != 0 {
                throw "crossed reading boundary";
            }
        });
        game.reading().set_skip(true, unread: true);
        if await parked != "Completed" || outside.x != 10 { throw "parent never finished"; }
        stage.replace(text("done"));
    }"#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, false);
    assert!(
        vm.stage()
            .nodes()
            .any(|node| node.kind == reel_ui::stage::NodeKind::Text("done".into()))
    );
}

#[test]
fn camera_source_asb_binding_animation_takeover_and_retirement() {
    let code = r#"fn opening() {
        let data = model({focus: 200});
        let view = camera(camera_x: bind(data.focus), camera_y: 100,
                          width: 400, height: 200) { text("world"); };
        let readout = text("focus", x: derive(|| view.camera_x + view.zoom));
        stage.replace(stack { view; readout; });
        if !view.clip || view.zoom != 1 { throw "camera defaults"; }
        let mut rejected = 0;
        try { view.zoom = 0; } catch e { rejected += 1; }
        try { let _ = camera(zoom: -1); } catch e { rejected += 1; }
        try { tween(view, zoom: 0); } catch e { rejected += 1; }
        try { tween(readout, camera_x: 10); } catch e { rejected += 1; }
        if rejected != 4 || view.zoom != 1 { throw "camera validation"; }
        let first = tween(view, camera_x: 400, camera_y: 200,
                              zoom: 2, camera_rotation: 90, duration: 2).run();
        narrator("moving");
        let second = tween(view, camera_x: 500, duration: 1).run();
        if await first != "Stopped" { throw "takeover"; }
        data.focus = 333;
        if await second != "Stopped" { throw "bound assignment takeover"; }
        if view.camera_x != 333 { throw "binding"; }
        let third = tween(view, camera_x: 350, duration: 1).run();
        third.finish();
        if await third != "Completed" || data.focus != 350 { throw "released model claim"; }
        let pending = tween(view, zoom: 3, duration: 10).run(owner: view);
        view.remove();
        let mut cancelled = false;
        try { await pending; } catch e { cancelled = true; }
        if !cancelled { throw "camera owner cancellation"; }
        narrator("done");
    }"#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, false);
    collect(&mut vm);
    let started = std::time::Instant::now();
    for step in 1..=256 {
        let chunks = vm.vm.heap().stats().chunk_allocations;
        advance_clock(&mut vm, step as f64 / 256., 64);
        assert_eq!(
            vm.vm.heap().stats().chunk_allocations,
            chunks,
            "camera tween must not allocate VM payload chunks per sample"
        );
        models::drive(&mut vm, false);
    }
    let camera = vm
        .stage()
        .nodes()
        .find_map(|node| match node.kind {
            reel_ui::stage::NodeKind::Camera(view) => Some(view),
            _ => None,
        })
        .unwrap();
    assert_eq!(
        (camera.x, camera.y, camera.zoom, camera.rotation),
        (300., 150., 1.5, 45.)
    );
    let readout = vm
        .stage()
        .nodes()
        .find(|node| node.kind == reel_ui::stage::NodeKind::Text("focus".into()))
        .unwrap();
    assert_eq!(readout.props.x, 301.5);
    eprintln!(
        "camera: 256 tween samples with derived projection {:?}; tween sample VM chunk growth=0",
        started.elapsed()
    );
    advance_dialogue(&mut vm);
    assert!(
        !vm.stage()
            .nodes()
            .any(|node| matches!(node.kind, reel_ui::stage::NodeKind::Camera(_)))
    );
    assert!(!vm.activities_need_time());
}
