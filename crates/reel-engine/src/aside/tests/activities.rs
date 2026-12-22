use super::*;
mod chains;
mod motion;
mod tween_from;

#[test]
fn picture_prediction_follows_a_finite_activity_wait() {
    let (mut session, mut vm) = models::prepared(
        r#"fn opening() {
            stage.replace(stack());
            await wait(0.25);
            stage.replace(image("next.png"));
            narrator("ready");
        }"#,
        true,
    );
    vm.visual_plan =
        visual_plan::VisualPlan::compile(vm.vm.program(), 64 * 1024).map(std::sync::Arc::new);
    assert!(vm.predicted_images(&session).is_empty());
    models::drive(&mut vm, &mut session, false);
    assert_eq!(
        vm.predicted_images(&session),
        &[Box::<str>::from("next.png")]
    );

    vm.advance_time(&session, 1., 4096).unwrap();
    models::drive(&mut vm, &mut session, false);
    assert!(vm.predicted_images(&session).is_empty());
}

#[test]
fn explicit_and_scoped_prefetch_priorities_and_fast_forward_suppression() {
    let oversized = "界".repeat(342);
    let code = r#"fn opening() {
        assets.prefetch(["global/a.png", "global/b.png"]);
        for sources in ["OVERSIZED", ["valid.png", "OVERSIZED"]] {
            let mut rejected = false;
            try { assets.prefetch(sources); } catch error { rejected = true; }
            if !rejected { throw "oversized path accepted"; }
        }
        scope(body: |s| {
            s.prefetch(["scope/one.png", "global/a.png"]);
            narrator("inside scope");
        });
        narrator("after scope");
        stage.replace(image("auto/next.png"));
        narrator("done");
    }"#
    .replace("OVERSIZED", &oversized);
    let (mut session, mut vm) = models::prepared(&code, true);
    vm.visual_plan =
        visual_plan::VisualPlan::compile(vm.vm.program(), 64 * 1024).map(std::sync::Arc::new);
    // A hint changes the prediction before the story reaches a new wait.
    let RunOutcome::HostCall(prefetch) = next(&mut vm, &mut session) else {
        panic!("expected the global prefetch call");
    };
    assert!(vm.predicted_images(&session).is_empty());
    vm.dispatch(&mut session, prefetch, "en", NativeBudget::Exact(32))
        .unwrap();
    assert_eq!(
        vm.predicted_images(&session),
        &["global/a.png", "global/b.png"].map(Box::<str>::from)
    );

    models::drive(&mut vm, &mut session, false);
    let in_scope = ["scope/one.png", "global/a.png", "global/b.png"].map(Box::<str>::from);
    assert_eq!(vm.predicted_images(&session), &in_scope);
    session.set_skip_reading(true, true, true);
    assert!(vm.predicted_images(&session).is_empty());
    session.set_skip_reading(false, true, true);
    assert_eq!(vm.predicted_images(&session), &in_scope);
    advance_dialogue(&mut vm, &mut session);
    assert_eq!(
        vm.predicted_images(&session),
        &[
            Box::<str>::from("global/a.png"),
            Box::<str>::from("global/b.png"),
            Box::<str>::from("auto/next.png"),
        ]
    );
}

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
    let (mut session, mut vm) = models::prepared(code, true);
    models::drive(&mut vm, &mut session, false);
    assert_eq!(
        vm.activities_poll_after(),
        Some(std::time::Duration::from_nanos(16_666_667))
    );
    assert_eq!(vm.activities_deadline_after(), None);
    advance_clock(&mut vm, &session, 0.017, 1);
    vm.sync_stage(&session).unwrap();
    let actor = vm.stage().node(vm.stage().root().unwrap()).unwrap();
    assert!((actor.props.x - 3.).abs() < 1e-6, "x = {}", actor.props.x);
    assert!((actor.props.y - 1.).abs() < 1e-6, "y = {}", actor.props.y);
}

#[test]
fn initially_paused_activity_samples_current_state_on_first_activation() {
    let source = r#"fn opening() {
        let node=stack(x:0); stage.replace(node);
        let moving=tween(node,x:100,duration:10).run();
        let prepared=tween(node,x:60,duration:1).run(paused:true);
        let timer=clock(interval:0.25,paused:true);
        node.add(text("clock",x:bind(timer.ticks),y:bind(timer.elapsed)));
        narrator("prepared");
        if node.x!=20 || timer.ticks!=0 || timer.elapsed!=0 {throw "initial pause";}
        moving.stop();
        node.x=30;
        prepared.resume();timer.resume();
        narrator("resumed");
        if node.x!=45 || timer.ticks!=2 {throw "activation must read current start";}
        narrator("halfway");
        if await prepared!="Completed" || node.x!=60 || timer.ticks!=4 {throw "completion";}
        timer.stop();
        narrator("done");
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(source, encoded);
        models::drive(&mut vm, &mut session, false);
        let allocations = vm.vm.heap().stats().chunk_allocations;
        for i in 1..=120 {
            advance_clock(&mut vm, &session, i as f64 / 60., 64);
        }
        assert_eq!(vm.vm.heap().stats().chunk_allocations, allocations);
        let node = vm.stage().root().unwrap();
        vm.sync_stage(&session).unwrap();
        assert_eq!(vm.stage().node(node).unwrap().props.x, 20.);
        advance_dialogue(&mut vm, &mut session);
        advance_clock(&mut vm, &session, 2.5, 64);
        advance_dialogue(&mut vm, &mut session);
        advance_clock(&mut vm, &session, 3., 64);
        advance_dialogue(&mut vm, &mut session);
        assert!(matches!(session.view().interaction,
            Some(crate::InteractionView::Dialogue(d)) if d.text()=="done"));
        assert!(!vm.activities_need_time());
    }
}

#[test]
fn initially_paused_actions_defer_zero_duration_and_preserve_controls() {
    let source = r#"fn dynamic(value) { value } fn opening() {
        let node=stack(x:7);stage.replace(node);
        let zero=tween(node,x:99,duration:0).run(paused:true);
        let empty=sequence().run(paused:true);
        if node.x!=7 {throw "paused zero wrote";}
        zero.stop();
        if await zero!="Stopped" || node.x!=7 {throw "paused stop";}
        empty.resume();
        if await empty!="Completed" {throw "empty resume";}
        let forced=tween(node,x:42,duration:0).run(paused:true);
        forced.finish();
        if await forced!="Completed" || node.x!=42 {throw "paused finish";}
        scope(body:|s| {
            let grouped=sequence(tween(node,x:50,duration:0),delay(0)).run(owner: s, paused:true);
            if node.x!=42 {throw "scope activated early";}
            grouped.resume();
            if await grouped!="Completed" || node.x!=50 {throw "scope resume";}
        });
        let waiting=tween(node,x:60,duration:1).run(paused:true, owner:node);
        node.remove();
        let mut cancelled=false;
        try {await waiting;} catch error {cancelled=true;}
        if !cancelled {throw "paused owner retirement";}
        let mut rejected=0;
        try {clock(paused:dynamic(1));} catch error {rejected+=1;}
        try {delay(1).run(paused:dynamic(1));} catch error {rejected+=1;}
        if rejected!=2 {throw "paused requires bool";}
        narrator("done");
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(source, encoded);
        models::drive(&mut vm, &mut session, false);
        assert!(matches!(session.view().interaction,
            Some(crate::InteractionView::Dialogue(d)) if d.text()=="done"));
        assert!(!vm.activities_need_time());
    }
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
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(source, encoded);
        models::drive(&mut vm, &mut session, false);
        let position = |vm: &SessionVm| {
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
        advance_clock(&mut vm, &session, 59., 1);
        assert_eq!(vm.vm.heap().stats().chunk_allocations, allocations);
        assert_eq!(vm.activities_poll_after(), Some(Duration::from_secs(1)));
        let work = advance_clock(&mut vm, &session, 60_000_000., 1);
        assert!(
            work.work < 40,
            "a million missed ticks must be coalesced: {work:?}"
        );
        assert_eq!(vm.vm.heap().stats().chunk_allocations, allocations);
        models::drive(&mut vm, &mut session, false);
        assert_eq!(position(&vm), (1_000_000., 60_000_000.));
        advance_dialogue(&mut vm, &mut session);
        assert_eq!(vm.activities_poll_after(), None);
        assert!(
            !vm.continuous_time_pending(),
            "paused clocks have no sampling event"
        );
        advance_clock(&mut vm, &session, 60_000_030., 1);
        advance_dialogue(&mut vm, &mut session);
        assert_eq!(vm.activities_poll_after(), Some(Duration::from_secs(60)));
        assert!(vm.continuous_time_pending());
        advance_clock(&mut vm, &session, 60_000_090., 1);
        models::drive(&mut vm, &mut session, false);
        assert_eq!(position(&vm), (1_000_001., 60_000_060.));
        let id = session.view().interaction.unwrap().id();
        for _ in 0..2 {
            session
                .handle_local_input(session.root_owner(), InputAction::Advance(id))
                .unwrap();
        }
        models::drive(&mut vm, &mut session, false);
        assert!(!vm.activities_need_time());
        assert!(!vm.activities.has_active());
        assert!(!vm.continuous_time_pending());
    }
}

#[test]
fn clock_ticks_index_and_slice_through_pause_resume_and_stop() {
    use std::time::Duration;
    let source = r#"fn check(timer, expected: int) {
        let ticks: int = timer.ticks;
        let elapsed: float = timer.elapsed;
        let prefixes = ["", "雪", "雪a", "雪a🙂", "雪a🙂b"];
        if ticks != expected || "雪a🙂b".slice_scalars(0..ticks) != prefixes[ticks] {
            throw "integer clock indexing";
        }
        if elapsed != ticks * 0.25 { throw "clock elapsed"; }
    }
    fn opening() {
        let owner = stack(); stage.replace(owner);
        let timer = clock(interval: 0.25, owner: owner);
        owner.add(text(derive(|| "雪a🙂b".slice_scalars(0..timer.ticks))));
        check(timer, 0);
        narrator("initial");
        check(timer, 2);
        narrator("running");
        check(timer, 3);
        timer.pause();
        narrator("paused");
        check(timer, 3);
        timer.resume();
        narrator("resumed");
        check(timer, 4);
        timer.stop();
        if await timer != "Stopped" { throw "clock stop"; }
        check(timer, 4);
        narrator("stopped");
        check(timer, 4);
        narrator("done");
    }"#;
    let shown = |vm: &SessionVm, value: &str| {
        assert!(vm.stage().nodes().any(
            |node| matches!(&node.kind, reel_ui::stage::NodeKind::Text(text) if text.as_ref() == value)
        ));
    };
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(source, encoded);
        models::drive(&mut vm, &mut session, false);
        shown(&vm, "");
        advance_clock(&mut vm, &session, 0.625, 1);
        advance_dialogue(&mut vm, &mut session);
        shown(&vm, "雪a");
        advance_clock(&mut vm, &session, 0.875, 1);
        advance_dialogue(&mut vm, &mut session);
        shown(&vm, "雪a🙂");
        assert_eq!(vm.activities_poll_after(), None);
        advance_clock(&mut vm, &session, 10.875, 1);
        models::drive(&mut vm, &mut session, false);
        shown(&vm, "雪a🙂");
        advance_dialogue(&mut vm, &mut session);
        assert_eq!(vm.activities_poll_after(), Some(Duration::from_millis(125)));
        advance_clock(&mut vm, &session, 11., 1);
        advance_dialogue(&mut vm, &mut session);
        shown(&vm, "雪a🙂b");
        assert!(!vm.activities_need_time());
        advance_clock(&mut vm, &session, 100., 1);
        advance_dialogue(&mut vm, &mut session);
        assert!(matches!(session.view().interaction,
            Some(crate::InteractionView::Dialogue(dialogue)) if dialogue.text() == "done"));
    }
}

#[test]
fn clock_rejects_tick_count_overflow_before_publishing() {
    let (mut session, mut vm) = models::prepared(
        r#"fn opening() {
            let timer = clock(interval: 1e-20);
            stage.replace(text("clock", x: bind(timer.ticks), y: bind(timer.elapsed)));
            narrator("running");
        }"#,
        false,
    );
    models::drive(&mut vm, &mut session, false);
    assert!(matches!(
        vm.advance_time(&session, 1., 256),
        Err(AdapterError::Input("clock tick count overflow"))
    ));
    vm.sync_stage(&session).unwrap();
    let node = vm.stage().node(vm.stage().root().unwrap()).unwrap();
    assert_eq!((node.props.x, node.props.y), (0., 0.));
}

fn drive(vm: &mut SessionVm, session: &mut Session) -> RunOutcome {
    loop {
        match next(vm, session) {
            RunOutcome::HostCall(ticket) => {
                if let Err(error) = vm.dispatch(session, ticket, "en", NativeBudget::Exact(256)) {
                    vm.reject_native(session, ticket, error).unwrap();
                }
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
                        vm.step(session, SessionBudget::Exact(SliceBudget::default()), || 0)
                            .unwrap(),
                        SessionStep::Progress
                    ));
                }
                return other;
            }
        }
    }
}
pub(super) fn advance_dialogue(vm: &mut SessionVm, session: &mut Session) {
    reveal_and_advance(session);
    assert!(matches!(drive(vm, session), RunOutcome::Waiting(_)));
}

#[test]
fn delays_share_composition_controls_and_sleep_until_their_deadline() {
    use std::time::Duration;
    let (mut session, mut vm) = setup(
        r#"fn opening() {
        let node = text("timed"); stage.replace(node);
        let mut rejected = false;
        try { delay(-1); } catch e { rejected = true; }
        if !rejected { throw "negative delay"; }
        if await delay(0).run() != "Completed" { throw "zero delay"; }
        let action = sequence(delay(1), parallel(delay(0.5), tween(node, x: 100, duration: 0.5)));
        let activity = action.run();
        activity.pause(); activity.resume();
        if await activity != "Completed" || node.x != 100 { throw "composition"; }
        let ended = repeat(delay(1), times: 3).run();
        ended.finish();
        if await ended != "Completed" { throw "finish"; }
        let stopped = delay(4).run(); stopped.stop();
        if await stopped != "Stopped" { throw "stop"; }
        let owned = delay(20).run(owner: node);
        stage.replace(text("replacement"));
        let mut cancelled = false;
        try { await owned; } catch e { cancelled = true; }
        if !cancelled { throw "owner"; }
        true
    }"#,
        Context::Ordinary,
    );
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Waiting(_)
    ));
    assert_eq!(vm.activities_poll_after(), Some(Duration::from_secs(1)));
    assert!(
        !vm.continuous_time_pending(),
        "the initial delay is a pure deadline"
    );
    let chunks = vm.vm.heap().stats().chunk_allocations;
    assert!(!advance_clock(&mut vm, &session, 0.5, 1).woke);
    assert_eq!(vm.vm.heap().stats().chunk_allocations, chunks);
    assert_eq!(vm.activities_poll_after(), Some(Duration::from_millis(500)));
    advance_clock(&mut vm, &session, 1.25, 1);
    assert_eq!(
        vm.stage().node(vm.stage().root().unwrap()).unwrap().props.x,
        0.,
        "projection stays explicit"
    );
    assert_eq!(
        vm.activities_poll_after(),
        Some(Duration::from_nanos(16_666_667))
    );
    assert!(
        vm.continuous_time_pending(),
        "the following tween samples continuously"
    );
    advance_clock(&mut vm, &session, 1.5, 1);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Returned(_)
    ));
    assert_eq!(vm.retain_return(&session).unwrap().as_bool(), Some(true));
    assert_eq!(vm.activities_poll_after(), None);
}

pub(super) fn advance_clock(
    vm: &mut SessionVm,
    session: &Session,
    seconds: f64,
    budget: u32,
) -> ActivityProgress {
    let mut total = ActivityProgress::default();
    for _ in 0..100_000 {
        let progress = vm.advance_time(session, seconds, budget).unwrap();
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
fn image_warp_tweens_share_offsets_and_reject_invalid_geometry() {
    let code = r#"fn opening() {
        let grid = (1, 1, [(0, 0), (0, 0), (0.05, 0), (0.05, 0)]);
        let node = image("hair.png", width: 40, height: 60, warp: grid, warp_weight: -1);
        let mut rejected = 0;
        try { node.warp = (1, 2, [(0, 0)]); } catch err { rejected += 1; }
        try { node.warp_weight = 2; } catch err { rejected += 1; }
        try { let other = image("hair.png", warp: grid, slice: 4); } catch err { rejected += 1; }
        if rejected != 3 || node.warp_weight != -1 { throw "bad warp validation"; }
        stage.replace(node);
        await tween(node, duration: 2, warp_weight: 1, x: 20).run(owner: node);
        node.warp = null;
        narrator("ordinary image");
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        assert!(matches!(
            drive(&mut vm, &mut session),
            RunOutcome::Waiting(_)
        ));
        let mut offsets = None;
        for step in 1..4 {
            advance_clock(&mut vm, &session, f64::from(step) / 2., 1);
            vm.sync_stage(&session).unwrap();
            let node = vm.stage().node(vm.stage().root().unwrap()).unwrap();
            let reel_ui::stage::NodeKind::Image {
                warp: Some(grid), ..
            } = &node.kind
            else {
                panic!("expected an animated image");
            };
            assert_eq!(grid.weight, step as f32 / 2. - 1.);
            assert_eq!(node.props.x, f64::from(step) * 5.);
            let first = offsets.get_or_insert_with(|| grid.offsets.clone());
            assert!(std::ptr::eq(first.as_ptr(), grid.offsets.as_ptr()));
            assert_eq!(vm.stage.projection_pool.usage().tickets, 1);
        }
        advance_clock(&mut vm, &session, 2., 1);
        assert!(matches!(
            drive(&mut vm, &mut session),
            RunOutcome::Waiting(_)
        ));
        vm.sync_stage(&session).unwrap();
        let node = vm.stage().node(vm.stage().root().unwrap()).unwrap();
        assert!(matches!(
            &node.kind,
            reel_ui::stage::NodeKind::Image { warp: None, .. }
        ));
        assert_eq!(vm.stage.projection_pool.usage().tickets, 1);
        drop(offsets);
        assert_eq!(vm.stage.projection_pool.usage().bytes, 0);
    }
}

#[test]
fn author_tween_await_clock_projection_and_steady_heap_cost() {
    let code = r#"fn opening() {
        let node = text("moving", x: 20, opacity: 0);
        stage.replace(node);
        let action = tween(node, x: 220, opacity: 1, rotation: 360, duration: 2);
        if await action.run() != "Completed" { throw "result"; }
        if node.x != 220 || node.opacity != 1 || node.rotation != 360 { throw "end"; }
        if await action.run() != "Completed" { throw "reuse"; }
        true
    }"#;
    let (mut session, mut vm) = setup(code, Context::Ordinary);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Waiting(_)
    ));
    collect(&mut vm);
    let chunks = vm.vm.heap().stats().chunk_allocations;
    let started = std::time::Instant::now();
    for step in 1..=256 {
        assert!(
            !vm.advance_time(&session, step as f64 / 256., 64)
                .unwrap()
                .woke
        );
    }
    assert_eq!(
        vm.vm.heap().stats().chunk_allocations,
        chunks,
        "steady animation must not allocate script storage"
    );
    println!(
        "256 tween updates: {:?}, 0 VM payload chunk allocations",
        started.elapsed()
    );
    vm.sync_stage(&session).unwrap();
    let node = vm.stage().node(vm.stage().root().unwrap()).unwrap();
    assert_eq!(
        (node.props.x, node.props.opacity, node.props.rotation),
        (120., 0.5, 180.)
    );
    assert!(vm.advance_time(&session, 2., 64).unwrap().woke);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Waiting(_)
    ));
    assert!(vm.advance_time(&session, 4., 64).unwrap().woke);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Returned(_)
    ));
    assert_eq!(vm.retain_return(&session).unwrap().as_bool(), Some(true));
    assert!(!vm.activities_need_time());
}

#[test]
fn quadratic_curves_keep_distinct_midpoints_and_exact_endpoints() {
    let code = r#"fn opening() {
        let root = stack(); stage.replace(root);
        for curve in ["quad_in", "quad_out", "quad_in_out"] {
            let node = text(curve); root.add(node);
            tween(node, x: 100, duration: 1, easing: curve).run();
        }
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        models::drive(&mut vm, &mut session, false);
        let allocations = vm.vm.heap().stats().chunk_allocations;
        for (time, expected) in [
            (0.25, [6.25, 43.75, 12.5]),
            (0.75, [56.25, 93.75, 87.5]),
            (1., [100.; 3]),
        ] {
            advance_clock(&mut vm, &session, time, 32);
            vm.sync_stage(&session).unwrap();
            for (curve, expected) in ["quad_in", "quad_out", "quad_in_out"]
                .into_iter()
                .zip(expected)
            {
                let node = vm
                    .stage()
                    .nodes()
                    .find(|node| node.kind == reel_ui::stage::NodeKind::Text(curve.into()))
                    .unwrap();
                assert_eq!(node.props.x, expected);
            }
        }
        assert_eq!(vm.vm.heap().stats().chunk_allocations, allocations);
        assert!(!vm.activities_need_time());
    }
}

#[test]
fn activity_controls_takeover_direct_writes_and_retirement() {
    let code = r#"fn opening() {
        let node = text("moving");
        stage.replace(node);
        let first = tween(node, x: 100, y: 100, duration: 1).run();
        first.pause();
        narrator("paused");
        if node.x != 0 { throw "paused clock"; }
        first.resume();
        narrator("resumed");
        if node.x != 50 { throw "resume clock"; }
        node.opacity = 0.8;
        first.pause();
        first.resume();
        let second = tween(node, x: 200, duration: 1).run();
        if await first != "Stopped" { throw "takeover"; }
        node.x = node.x;
        if await second != "Stopped" { throw "same-value write"; }
        let third = tween(node, x: 300, duration: 1).run();
        third.finish();
        third.finish();
        if await third != "Completed" || node.x != 300 { throw "finish"; }
        let stopped = tween(node, x: 400).run();
        stopped.stop();
        stopped.finish();
        if await stopped != "Stopped" || node.x != 300 { throw "terminal changed"; }
        if await tween(node, x: 20, duration: 0).run() != "Completed" || node.x != 20 { throw "zero"; }
        let independent = tween(node, opacity: 1).run();
        node.y = 7;
        try { node.opacity = 2; } catch error {}
        independent.finish();
        if await independent != "Completed" { throw "unrelated or failed write"; }
        let mut invalid = 0;
        try { tween(node, x: 1, duration: -1); } catch error { invalid += 1; }
        try { tween(node, x: 1, easing: "unknown"); } catch error { invalid += 1; }
        try { tween(node, width: 100).run(); } catch error { invalid += 1; }
        if invalid != 3 { throw "bad action admitted"; }
        let retired = tween(node, x: 200).run(owner: node);
        stage.replace(text("new"));
        let mut cancelled = false;
        try { await retired; } catch error { cancelled = true; }
        if !cancelled { throw "retirement"; }
        true
    }"#;
    let (mut session, mut vm) = setup(code, Context::Ordinary);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Waiting(_)
    ));
    assert!(!vm.activities_need_time());
    assert!(!vm.advance_time(&session, 100., 64).unwrap().woke);
    advance_dialogue(&mut vm, &mut session);
    assert!(vm.activities_need_time());
    vm.advance_time(&session, 100.5, 64).unwrap();
    reveal_and_advance(&mut session);
    let outcome = drive(&mut vm, &mut session);
    if let RunOutcome::Fault(id) = outcome {
        panic!("{:?}", vm.vm.delivery_fault(id));
    }
    assert!(matches!(outcome, RunOutcome::Returned(_)), "{outcome:?}");
    assert_eq!(vm.retain_return(&session).unwrap().as_bool(), Some(true));
    assert!(!vm.activities_need_time());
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
    let (mut session, mut vm) = setup(code, Context::Ordinary);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Waiting(_)
    ));
    collect(&mut vm);
    let roots = vm.vm.heap().stats().roots;
    let chunks = vm.vm.heap().stats().chunk_allocations;
    let first = vm.advance_time(&session, 1., 1).unwrap();
    assert_eq!(first.work, 1);
    assert!(first.pending);
    // A time pass is sampled once, even when the host clock advances between slices.
    let mut work = first.work;
    loop {
        let step = vm.advance_time(&session, 1.5, 7).unwrap();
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
    vm.sync_stage(&session).unwrap();
    for node in vm
        .stage()
        .nodes()
        .filter(|n| matches!(n.kind, reel_ui::stage::NodeKind::Text(_)))
    {
        assert_eq!(node.props.y, 50.);
    }
    assert_eq!(vm.vm.heap().stats().chunk_allocations, chunks);
    assert!(vm.advance_time(&session, 1.4, 1).is_err());
    let mut woke = false;
    loop {
        let step = vm.advance_time(&session, 2., 7).unwrap();
        woke |= step.woke;
        if !step.pending {
            break;
        }
    }
    assert!(woke);
    assert!(!vm.activities_need_time());
    assert!(vm.vm.heap().stats().roots < roots);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Returned(_)
    ));
    assert_eq!(vm.retain_return(&session).unwrap().as_bool(), Some(true));
}

#[test]
fn a_long_sequence_samples_only_its_scheduled_leaf() {
    let source = r#"fn opening() {
        let moving = stack();
        let future = stack();
        stage.replace(stack(children: [moving, future]));
        let mut steps = [tween(moving, x: 50, duration: 10)];
        for i in 0..32 { steps.append(tween(future, x: i, duration: 2)); }
        let motion = sequence(...steps).run();
        narrator("moving");
        if moving.x != 5 { throw "active leaf did not sample"; }
        future.remove();
        let mut cancelled = false;
        try { await motion; } catch error { cancelled = true; }
        if !cancelled { throw "future retirement did not cancel the sequence"; }
        narrator("cancelled");
    }"#;
    let (mut session, mut vm) = setup(source, Context::Ordinary);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Waiting(_)
    ));
    let step = advance_clock(&mut vm, &session, 1., 1);
    assert!(step.work <= 4, "future leaves were visited: {}", step.work);
    advance_dialogue(&mut vm, &mut session);
    assert!(matches!(
        session.view().interaction,
        Some(crate::InteractionView::Dialogue(dialogue)) if dialogue.text() == "cancelled"
    ));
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
        let (mut session, mut vm) = setup(source, Context::Ordinary);
        assert!(matches!(
            drive(&mut vm, &mut session),
            RunOutcome::Waiting(_)
        ));
        for &time in times {
            advance_clock(&mut vm, &session, time, 1);
            collect(&mut vm);
        }
        vm.sync_stage(&session).unwrap();
        let props = &vm.stage().node(vm.stage().root().unwrap()).unwrap().props;
        assert_eq!((props.x, props.y), (125., 10.));
        assert!(advance_clock(&mut vm, &session, 2., 1).woke);
        let outcome = drive(&mut vm, &mut session);
        assert!(matches!(outcome, RunOutcome::Returned(_)), "{outcome:?}");
        assert_eq!(vm.retain_return(&session).unwrap().as_bool(), Some(true));
    }
}

#[test]
fn composed_controls_conflicts_empty_actions_and_failure_terminate_whole_roots() {
    let source = r#"fn dynamic(value) { value } fn opening() {
        let node = text("moving", width: 10);
        let future = text("future", width: 10);
        let holder = column(children: [node, future]);
        stage.replace(holder);
        let old = tween(node, x: 100, duration: 2).run();
        let mut errors = 0;
        try { parallel(tween(node, x: 7, duration: 0), sequence(tween(node, y: 5), tween(node, x: 9))).run(); }
        catch error { errors += 1; }
        if node.x != 0 { throw "conflict partially executed"; }
        old.finish();
        if await old != "Completed" || node.x != 100 { throw "conflict stopped old root"; }
        if await sequence().run() != "Completed" || await parallel().run() != "Completed" { throw "empty"; }
        if await repeat(tween(node, x: 7, duration: 0), times: 0).run() != "Completed" || node.x != 100 { throw "zero repeat"; }
        try { repeat(sequence()); } catch error { errors += 1; }
        try { repeat(tween(node, x: 0), times: -1); } catch error { errors += 1; }
        try { repeat(tween(node, x: 0), times: dynamic(1.5)); } catch error { errors += 1; }
        let cycle = sequence(tween(node, x: 0, duration: 1), tween(node, y: 20, duration: 1));
        let forever = repeat(cycle).run();
        forever.pause();
        try { forever.finish(); } catch error { errors += 1; }
        if node.x != 100 || errors != 5 { throw "invalid finish changed state"; }
        forever.stop();
        if await forever != "Stopped" { throw "infinite stop"; }
        let huge = repeat(cycle, times: 9000000000000000000).run();
        huge.finish();
        if await huge != "Completed" || node.x != 0 || node.y != 20 { throw "finite finish"; }
        let root = parallel(tween(node, x: 70), tween(node, y: 80)).run();
        node.x = node.x;
        if await root != "Stopped" || node.y != 20 { throw "direct write stopped only branch"; }
        let cancelled = sequence(tween(node, x: 50), tween(future, x: 10)).run();
        future.remove();
        let mut cancelled_ok = false;
        try { await cancelled; } catch error { cancelled_ok = true; }
        if !cancelled_ok { throw "future target retirement"; }
        let failing = sequence(tween(node, y: 30, duration: 1), tween(node, width: 100), tween(node, x: 999)).run();
        node.width = null;
        let mut failed = false;
        try { await failing; } catch error { failed = true; }
        if !failed || node.x == 999 || node.y != 30 { throw "segment failure"; }
        true
    }"#;
    let (mut session, mut vm) = setup(source, Context::Ordinary);
    let outcome = drive(&mut vm, &mut session);
    assert!(matches!(outcome, RunOutcome::Waiting(_)), "{outcome:?}");
    assert!(advance_clock(&mut vm, &session, 1., 1).woke);
    let outcome = drive(&mut vm, &mut session);
    assert!(matches!(outcome, RunOutcome::Returned(_)), "{outcome:?}");
    assert!(!vm.activities.has_active());
    assert_eq!(vm.retain_return(&session).unwrap().as_bool(), Some(true));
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
    let (mut session, mut vm) = setup(source, Context::Ordinary);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Waiting(_)
    ));
    collect(&mut vm);
    let before = vm.vm.heap().stats();
    for step in 1..=128 {
        advance_clock(&mut vm, &session, step as f64 / 8., 3);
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
    advance_clock(&mut vm, &session, 16.25, 1);
    advance_dialogue(&mut vm, &mut session);
    assert!(!vm.activities_need_time());
    advance_clock(&mut vm, &session, 30., 1);
    vm.sync_stage(&session).unwrap();
    assert_eq!(
        vm.stage().node(vm.stage().root().unwrap()).unwrap().props.x,
        5.
    );
    advance_dialogue(&mut vm, &mut session);
    advance_clock(&mut vm, &session, 30.25, 1);
    vm.sync_stage(&session).unwrap();
    assert_eq!(
        vm.stage().node(vm.stage().root().unwrap()).unwrap().props.x,
        10.
    );
    reveal_and_advance(&mut session);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Returned(_)
    ));
    assert_eq!(vm.retain_return(&session).unwrap().as_bool(), Some(true));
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
    let (mut session, mut vm) = setup(source, Context::Ordinary);
    let mut slices = 0;
    loop {
        match next(&mut vm, &mut session) {
            RunOutcome::HostCall(ticket) => {
                let dispatch = vm
                    .dispatch(&mut session, ticket, "en", NativeBudget::Exact(1))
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
        let progress = vm.advance_time(&session, 1., 1).unwrap();
        collect(&mut vm);
        woke |= progress.woke;
        if !progress.pending {
            break;
        }
    }
    assert!(woke);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Returned(_)
    ));
    assert_eq!(vm.retain_return(&session).unwrap().as_bool(), Some(true));
}

#[test]
fn bound_animation_sources_share_claims_and_release_old_connections() {
    let code = r#"fn opening() {
        let source = text("source", x: 10);
        let a = text("a", x: bind(source.x));
        let b = text("b", x: bind(a.x));
        let replacement = text("replacement", x: 30);
        let view = column() { source; a; b; replacement; };
        stage.replace(view);
        let first = tween(a, x: 100, duration: 10).run();
        let second = tween(b, x: 200, duration: 10).run();
        if await first != "Stopped" { throw "shared animation claim"; }
        second.pause();
        source.x = 20;
        if await second != "Stopped" { throw "write through source"; }
        let third = tween(b, x: 300, duration: 10).run();
        a.x = bind(replacement.x);
        if await third != "Stopped" { throw "rebinding stops old chain"; }
        let old = tween(source, x: 40, duration: 10).run();
        let fresh = tween(b, x: 50, duration: 10).run();
        old.finish();
        fresh.finish();
        if await old != "Completed" || await fresh != "Completed" { throw "stale claim"; }
        if source.x != 40 || replacement.x != 50 || a.x != 50 || b.x != 50 { throw "animated propagation"; }
        let mut conflict = false;
        try { parallel(tween(a, x: 60), tween(b, x: 70)).run(); } catch e { conflict = true; }
        if !conflict { throw "parallel alias conflict"; }
        let fourth = tween(b, x: 80).run();
        unbind(bind(a.x));
        if await fourth != "Stopped" { throw "unbind stops dependent animation"; }
        let limit = slider(value: 10, max: 100);
        let panel = stack(width: bind(limit.value));
        view.add(limit);
        view.add(panel);
        let ongoing = tween(panel, width: 80, duration: 1).run();
        limit.max = 20;
        let mut failed = false;
        try { await ongoing; } catch e { failed = true; }
        if !failed || limit.value != 10 || panel.width != 10 { throw "failed animation transaction"; }
        true
    }"#;
    let (mut session, mut vm) = setup(code, Context::Ordinary);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Waiting(_)
    ));
    collect(&mut vm);
    advance_clock(&mut vm, &session, 0.5, 7);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Returned(_)
    ));
    assert_eq!(vm.retain_return(&session).unwrap().as_bool(), Some(true));
    assert!(!vm.activities_need_time());
}

#[test]
fn skipping_finishes_story_sequences_with_a_small_budget_without_finishing_ui_or_loops() {
    let code = r#"fn opening() {
        let moving = text("story");
        let ui = text("ui");
        let default_owned = text("default");
        let looped = text("loop");
        let paused = text("paused");
        stage.replace(column() { moving; ui; default_owned; looped; paused; });
        let ui_job = tween(ui, x: 100, duration: 100).run(owner: ui);
        let default_job = tween(default_owned, x: 100, duration: 100).run();
        let loop_job = repeat(tween(looped, x: 100, duration: 100)).run(skip: "finish");
        let paused_job = tween(paused, x: 100, duration: 100).run(paused: true, skip: "finish");
        let job = sequence(tween(moving, x: 40, duration: 100),
                              repeat(tween(moving, x: 80, duration: 100), times: 1000000)).run(owner: moving, skip: "finish");
        narrator("enable skip");
        if await job != "Completed" || moving.x != 80 { throw "story finish"; }
        if ui.x != 0 || default_owned.x != 0 || looped.x != 0 || paused.x != 0 { throw "keep/control advanced"; }
        ui_job.stop(); default_job.stop(); loop_job.stop();
        paused_job.resume();
        if await paused_job != "Completed" || paused.x != 100 { throw "resumed finish"; }
        narrator("finished");
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        models::drive(&mut vm, &mut session, false);
        session.set_skip_reading(true, true, false);
        let progress = advance_clock(&mut vm, &session, 0., 1);
        assert!(
            progress.work < 200,
            "finish must not iterate a million repetitions"
        );
        let id = session.view().interaction.unwrap().id();
        for _ in 0..2 {
            session
                .handle_local_input(session.root_owner(), InputAction::Advance(id))
                .unwrap();
        }
        models::drive(&mut vm, &mut session, false);
        let Some(crate::InteractionView::Dialogue(d)) = session.view().interaction else {
            panic!("dialogue")
        };
        assert_eq!(d.text(), "finished");
    }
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
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        models::drive(&mut vm, &mut session, false);
        assert!(
            vm.stage()
                .nodes()
                .any(|node| node.kind == reel_ui::stage::NodeKind::Text("done".into()))
        );
    }
}

#[test]
fn protected_dialogue_defers_the_finish_policy() {
    let code = r#"fn opening() {
        let node = text("moving");
        stage.replace(node);
        let motion = tween(node, x: 10, duration: 100).run(skip: "finish");
        narrator("protected", reveal_skippable: false);
        if await motion != "Completed" || node.x != 10 { throw "finish policy"; }
        stage.replace(text("done"));
    }"#;
    let (mut session, mut vm) = models::prepared(code, true);
    models::drive(&mut vm, &mut session, false);
    session.set_skip_reading(true, true, false);
    advance_clock(&mut vm, &session, 1., 16);
    vm.sync_stage(&session).unwrap();
    assert_eq!(
        vm.stage().node(vm.stage().root().unwrap()).unwrap().props.x,
        0.1
    );
    let id = session.view().interaction.unwrap().id();
    session
        .advance_reveal(
            session.root_owner(),
            id,
            std::time::Duration::from_secs(10),
            30.,
        )
        .unwrap();
    assert_eq!(
        session
            .handle_local_input(session.root_owner(), InputAction::Advance(id))
            .unwrap(),
        crate::InputOutcome::Completed,
    );
    models::drive(&mut vm, &mut session, false);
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
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        models::drive(&mut vm, &mut session, false);
        collect(&mut vm);
        let started = std::time::Instant::now();
        for step in 1..=256 {
            let chunks = vm.vm.heap().stats().chunk_allocations;
            advance_clock(&mut vm, &session, step as f64 / 256., 64);
            assert_eq!(
                vm.vm.heap().stats().chunk_allocations,
                chunks,
                "camera tween must not allocate VM payload chunks per sample"
            );
            models::drive(&mut vm, &mut session, false);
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
            "camera encoded={encoded}: 256 tween samples with derived projection {:?}; tween sample VM chunk growth=0",
            started.elapsed()
        );
        advance_dialogue(&mut vm, &mut session);
        assert!(
            !vm.stage()
                .nodes()
                .any(|node| matches!(node.kind, reel_ui::stage::NodeKind::Camera(_)))
        );
        assert!(!vm.activities_need_time());
    }
}

#[test]
fn camera_public_example_executes_source_and_asb() {
    let source = include_str!("../../../tests/fixtures/scripts/author_camera.aside")
        .replace("fn main()", "fn opening()");
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(&source, encoded);
        assert!(matches!(
            drive(&mut vm, &mut session),
            RunOutcome::Waiting(_)
        ));
        vm.sync_stage(&session).unwrap();
        assert_eq!(vm.presentation_request(), 1);
        vm.accept_presentation(&session, 1).unwrap();
        assert!(matches!(
            drive(&mut vm, &mut session),
            RunOutcome::Waiting(_)
        ));
        advance_clock(&mut vm, &session, 5.4, 8);
        assert!(matches!(
            drive(&mut vm, &mut session),
            RunOutcome::Returned(_)
        ));
        vm.sync_stage(&session).unwrap();
        let view = vm
            .stage()
            .nodes()
            .find_map(|node| match node.kind {
                reel_ui::stage::NodeKind::Camera(view) => Some(view),
                _ => None,
            })
            .unwrap();
        assert_eq!(
            (view.x, view.y, view.zoom, view.rotation),
            (600., 320., 0.72, 0.)
        );
        assert!(!vm.activities_need_time());
    }
}

#[test]
fn sine_easing_source_asb_endpoints_midpoints_and_sampling_cost() {
    let source = r##"// Supply fonts/body.ttf relative to the asset root.
fn main() {
    game.configure(title: "Sine easing", width: 840, height: 300, fonts: ["fonts/body.ttf"]);
    let actions = [];
    let scene = column(x: 20, y: 30, gap: 24);
    for curve in ["sine_in", "sine_out", "sine_in_out"] {
        let marker = stack(x: 160, width: 36, height: 36, background: "#7bc6ae");
        actions.append(tween(marker, x: 720, duration: 2, easing: curve));
        scene.add(
            stack(width: 800, height: 60) {
                text(curve, font_size: 20);
                marker;
            }
        );
    }
    stage.replace(scene);
    await stage.presented(owner: scene);
    await parallel(...actions).run(owner: scene);
}
"##
    .replace("fn main()", "fn opening()");
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(&source, encoded);
        models::drive(&mut vm, &mut session, false);
        vm.accept_presentation(&session, vm.presentation_request())
            .unwrap();
        models::drive(&mut vm, &mut session, false);
        let allocations = vm.vm.heap().stats().chunk_allocations;
        let root = vm.stage().node(vm.stage().root().unwrap()).unwrap();
        let markers = root
            .children
            .iter()
            .map(|row| vm.stage().node(*row).unwrap().children[1])
            .collect::<Vec<_>>();
        for (time, expected) in [
            (0., [0.; 3]),
            (
                0.5,
                [0.0761204674887133, 0.3826834323650898, 0.1464466094067262],
            ),
            (1., [0.2928932188134524, 0.7071067811865475, 0.5]),
            (
                1.5,
                [0.6173165676349102, 0.9238795325112867, 0.8535533905932737],
            ),
            (2., [1.; 3]),
        ] {
            advance_clock(&mut vm, &session, time, 4);
            vm.sync_stage(&session).unwrap();
            for (&marker, progress) in markers.iter().zip(expected) {
                let actual = vm.stage().node(marker).unwrap().props.x;
                let expected = 160. + 560. * progress;
                if time == 0. || time == 2. {
                    assert_eq!(actual, expected, "sine tween endpoint is exact");
                } else {
                    assert!(
                        (actual - expected).abs() < 1e-9,
                        "time={time} actual={actual} expected={expected}"
                    );
                }
            }
        }
        assert_eq!(
            vm.vm.heap().stats().chunk_allocations,
            allocations,
            "sine sampling must not allocate VM payload chunks"
        );
        assert!(!vm.activities_need_time());
        models::drive(&mut vm, &mut session, false);
    }
}

#[test]
fn quart_elastic_easing_source_asb_overshoot_pause_and_terminal_values() {
    let source = r#"fn opening() {
        let owner = stack(); stage.replace(owner);
        let active = [];
        for curve in ["quart_in", "quart_out", "quart_in_out",
                      "elastic_in", "elastic_out", "elastic_in_out"] {
            let node = text(curve); owner.add(node);
            active.append(tween(node, x: 100, duration: 1, easing: curve).run(owner: owner));
        }
        narrator("running");
        for item in active { item.pause(); }
        narrator("paused");
        for item in active { item.resume(); }
        narrator("resumed");
        for item in active {
            if await item != "Completed" { throw "curve terminal"; }
        }
        narrator("done");
    }"#;
    let positions = |vm: &SessionVm| {
        vm.stage()
            .node(vm.stage().root().unwrap())
            .unwrap()
            .children
            .iter()
            .map(|id| vm.stage().node(*id).unwrap().props.x)
            .collect::<Vec<_>>()
    };
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(source, encoded);
        models::drive(&mut vm, &mut session, false);
        assert_eq!(positions(&vm), vec![0.; 6]);
        let allocations = vm.vm.heap().stats().chunk_allocations;
        advance_clock(&mut vm, &session, 0.25, 1);
        vm.sync_stage(&session).unwrap();
        let sampled = positions(&vm);
        for (actual, expected) in sampled.iter().zip([
            0.390625,
            68.359375,
            3.125,
            -0.5524271728019903,
            91.16116523516816,
            -0.78125,
        ]) {
            assert!((actual - expected).abs() < 1e-9, "{sampled:?}");
        }
        advance_clock(&mut vm, &session, 0.4, 1);
        vm.sync_stage(&session).unwrap();
        assert!(positions(&vm)[4] > 100., "elastic destination overshoot");
        assert_eq!(vm.vm.heap().stats().chunk_allocations, allocations);
        advance_dialogue(&mut vm, &mut session);
        let paused = positions(&vm);
        advance_clock(&mut vm, &session, 10.4, 1);
        models::drive(&mut vm, &mut session, false);
        assert_eq!(positions(&vm), paused);
        advance_dialogue(&mut vm, &mut session);
        advance_clock(&mut vm, &session, 11., 1);
        vm.sync_stage(&session).unwrap();
        assert_eq!(positions(&vm), vec![100.; 6]);
        advance_dialogue(&mut vm, &mut session);
        assert!(matches!(session.view().interaction,
            Some(crate::InteractionView::Dialogue(dialogue)) if dialogue.text() == "done"));
        assert!(!vm.activities_need_time());
    }
}
