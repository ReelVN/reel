use super::*;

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
        if rejected != 8 || pose.sway != 0 { throw "invalid clip accepted"; }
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
