use super::*;

#[test]
fn long_keyframes_admit_once_and_seek_without_visiting_missed_keys() {
    let (mut session, mut vm) = models::prepared(
        r#"fn opening() {
        let actor = stack();
        stage.replace(actor);
        let keys = [];
        for i in 0..64 {
            keys.append((i, {x: i, y: -i, scale_x: 1, scale_y: 1}));
        }
        await keyframes(actor, keys).run(owner: actor);
        narrator("finished");
    }"#,
        true,
    );
    loop {
        let RunOutcome::HostCall(ticket) = next(&mut vm, &mut session) else {
            panic!("expected a keyframe constructor");
        };
        let package = vm.vm.program().package();
        if package.symbols[package.natives[ticket.native.index()].symbol.index()]
            == "reel::keyframes"
        {
            assert!(matches!(
                vm.dispatch(&mut session, ticket, "en", NativeBudget::Exact(1))
                    .unwrap(),
                NativeDispatch::BudgetYield {
                    work: 0,
                    required_work: 256
                }
            ));
            assert!(matches!(
                vm.dispatch(&mut session, ticket, "en", NativeBudget::RetryMinimum(1))
                    .unwrap(),
                NativeDispatch::Ready { work: 256 }
            ));
            break;
        }
        vm.dispatch(&mut session, ticket, "en", NativeBudget::Exact(256))
            .unwrap();
    }
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Waiting(_)
    ));
    advance_clock(&mut vm, &session, 0.125, 1);
    let late = advance_clock(&mut vm, &session, 62.5, 1);
    assert!(late.work <= 5, "crossed inactive segments: {late:?}");
    vm.sync_stage(&session).unwrap();
    let props = &vm.stage().node(vm.stage().root().unwrap()).unwrap().props;
    assert_eq!((props.x, props.y), (62.5, -62.5));
}

#[test]
fn a_delayed_spring_cannot_take_over_an_input_rebound_to_its_output() {
    let code = r#"fn opening() {
        let arm = stack();
        let sleeve = stack();
        stage.replace(stack { arm; sleeve; });
        let follower = sequence(delay(1), spring(sleeve, {x:bind(arm.x)})).run(owner: sleeve);
        tween(sleeve, x: 6, duration: 2).run(owner: sleeve);
        arm.x = bind(sleeve.x);
        let mut cancelled = false;
        try { await follower; } catch err { cancelled = true; }
        if !cancelled { throw "invalid spring was admitted"; }
        narrator("cancelled");
    }"#;
    let (mut session, mut vm) = models::prepared(code, true);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Waiting(_)
    ));
    advance_clock(&mut vm, &session, 1.5, 1);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Waiting(_)
    ));
    assert!(
        matches!(session.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "cancelled")
    );
    vm.sync_stage(&session).unwrap();
    let root = vm.stage().node(vm.stage().root().unwrap()).unwrap();
    assert_eq!(vm.stage().node(root.children[1]).unwrap().props.x, 4.5);
}

#[test]
fn shared_pose_updates_geometry_without_node_writes_and_replays_the_first_key() {
    let code = r#"fn opening() {
        let pose = model({lean: 0, lift: 0});
        let shapes = {
            lean: warp_field(1, 1, |u,v| (v * 0.5,0)),
            lift: warp_field(1, 1, |u,v| (0,v * 0.25))
        };
        let actor = image("actor.png", warp: (1,1,shapes,pose));
        let hair = image("hair.png", warp: (1,1,shapes,pose), warp_weight: -1);
        let group = stack { actor; hair; };
        stage.replace(group);
        let keys = [(0, {lean:-1, lift:0}), (1, {lift:1, lean:1}), (2, {lean:0, lift:0}, "step_end")];
        let clip = keyframes(pose, keys);
        keys[1][1].lean = -1;
        await repeat(clip, times: 2).run(owner: group);
        if pose.lean != 0 || pose.lift != 0 { throw "incorrect final pose"; }
        narrator("complete");
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        assert!(matches!(
            drive(&mut vm, &mut session),
            RunOutcome::Waiting(_)
        ));
        for (time, expected) in [
            (0.25, [-0.25, 0.0625]),
            (1.5, [0.5, 0.25]),
            (2.5, [0., 0.125]),
            (4., [0., 0.]),
        ] {
            advance_clock(&mut vm, &session, time, 1);
            vm.sync_stage(&session).unwrap();
            let group = vm.stage().node(vm.stage().root().unwrap()).unwrap();
            assert_eq!(group.children.len(), 2);
            for (&id, weight) in group.children.iter().zip([1., -1.]) {
                let reel_ui::stage::NodeKind::Image {
                    warp: Some(grid), ..
                } = &vm.stage().node(id).unwrap().kind
                else {
                    panic!("missing grid")
                };
                assert_eq!(grid.weight, weight);
                assert_eq!(grid.offsets[3], expected);
            }
        }
        assert!(matches!(
            drive(&mut vm, &mut session),
            RunOutcome::Waiting(_)
        ));
    }
}

#[test]
fn motion_rejects_invalid_descriptions_before_claiming_properties() {
    let code = r#"fn opening() {
        let pose = model({sway: 0});
        let actor = stack();
        stage.replace(actor);
        let mut rejected = 0;
        try { let bad = motion(pose, {unknown: 1}); } catch err { rejected += 1; }
        try { let bad = motion(actor, {visible: 1}); } catch err { rejected += 1; }
        try { let bad = motion(pose, {sway: 1}, from: {other: 1}); } catch err { rejected += 1; }
        try { let bad = keyframes(pose, [(0,{sway:0}), (0,{sway:1})]); } catch err { rejected += 1; }
        try { let bad = keyframes(pose, [(0,{sway:0}), (1,{other:1})]); } catch err { rejected += 1; }
        try { let bad = image("hair", warp: (1,1,{sway: [(0,0)]},pose)); } catch err { rejected += 1; }
        try { let bad = warp_field(1,1, |u,v| (u, 3)); } catch err { rejected += 1; }
        try { let bad = warp_field(1,1, |u,v| { throw "sample"; }); } catch err { rejected += 1; }
        try { let bad = spring(pose, {sway:bind(pose.sway)}); } catch err { rejected += 1; }
        try { let bad = spring(pose, {sway:0}, damping:0); } catch err { rejected += 1; }
        try { let bad = blend_pose(pose, pose, model({sway:0}), 1); } catch err { rejected += 1; }
        if rejected != 11 || pose.sway != 0 { throw "invalid clip accepted"; }
        await parallel(
            motion(pose, {sway:1}, duration: 1, easing: "spring_out"),
            keyframes(actor, [(0,{x:5}), (1,{x:20})])
        ).run(owner: actor);
        if actor.x != 20 || pose.sway != 1 { throw "endpoint"; }
        narrator("complete");
    }"#;
    let (mut session, mut vm) = models::prepared(code, true);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Waiting(_)
    ));
    advance_clock(&mut vm, &session, 1., 1);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Waiting(_)
    ));
    assert!(
        matches!(session.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "complete")
    );
}

#[test]
fn pose_drivers_sample_after_timed_actions_and_sleep_at_rest() {
    let code = r#"fn opening() {
        let base = model({turn: 2.0});
        let layer = model({turn: 0.0});
        let out = model({turn: 0.0, hair: 0.0, weight: 0.0});
        let actor = stack(x: bind(out.turn), y: bind(out.hair));
        stage.replace(actor);
        spring(out, {hair: bind(out.turn)}, frequency: 1, damping: 1).run(owner: actor);
        blend_pose(out, base, layer, bind(out.weight)).run(owner: actor);
        parallel(
            motion(out, {weight: 1.0}, duration: 1),
            keyframes(layer, [(0, {turn: 0}), (0.1, {turn: 3}), (0.5, {turn: 6}), (1, {turn: 5})])
        ).run(owner: actor);
        narrator("ready");
        out.weight = 0;
        narrator("changed");
        actor.remove();
        narrator("retired");
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(code, encoded);
        assert!(matches!(
            drive(&mut vm, &mut session),
            RunOutcome::Waiting(_)
        ));
        let read = |vm: &mut SessionVm, session: &Session| {
            vm.sync_stage(session).unwrap();
            let props = &vm.stage().node(vm.stage().root().unwrap()).unwrap().props;
            (props.x, props.y)
        };
        assert_eq!(read(&mut vm, &session), (2., 0.));
        advance_clock(&mut vm, &session, 0.5, 1);
        let (x, y) = read(&mut vm, &session);
        assert_eq!(x, 4.);
        let pi = std::f64::consts::PI;
        assert!((y - 4. * (1. - (1. + pi) * (-pi).exp())).abs() < 1e-6);
        advance_clock(&mut vm, &session, 1., 1);
        assert!(vm.activities.needs_time());
        advance_clock(&mut vm, &session, 20., 1);
        assert_eq!(read(&mut vm, &session), (5., 5.));
        // Allow one final sample for any earlier driver consuming the new value.
        advance_clock(&mut vm, &session, 20.02, 1);
        assert!(!vm.activities.needs_time());
        advance_dialogue(&mut vm, &mut session);
        assert_eq!(read(&mut vm, &session), (2., 5.));
        assert!(vm.activities.needs_time());
        advance_dialogue(&mut vm, &mut session);
        assert!(!vm.activities.has_active());
    }
}

#[test]
fn additive_layer_keeps_playing_and_exits_when_its_source_is_retired() {
    let code = r#"fn opening() {
        let base = model({x: 3});
        let overlay = model({x: 4});
        let pose = model({x: 0});
        let actor = stack(x: bind(pose.x));
        stage.replace(actor);
        let mixer = blend_pose(pose, base, overlay, 0.5, additive: true).run(owner: actor);
        narrator("mix");
        overlay.remove("x");
        overlay.x = 10;
        let mut cancelled = false;
        try { await mixer; } catch err { cancelled = true; }
        if !cancelled || pose.x != 5 { throw "revived pose input"; }
        narrator("released");
    }"#;
    let (mut session, mut vm) = models::prepared(code, true);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Waiting(_)
    ));
    assert!(!vm.activities.needs_time());
    advance_dialogue(&mut vm, &mut session);
    assert!(
        matches!(session.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "released")
    );
}
