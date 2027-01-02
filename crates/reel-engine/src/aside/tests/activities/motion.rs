use super::*;

#[test]
fn long_keyframes_admit_once_and_seek_without_visiting_missed_keys() {
    const CLIP_WORK: u32 = 64 * (4 + 2);
    let mut vm = models::prepared(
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
    );
    loop {
        let RunOutcome::HostCall(ticket) = next(&mut vm) else {
            panic!("expected a keyframe constructor");
        };
        if native_symbol(&vm, ticket) == "reel::keyframes" {
            assert!(matches!(
                vm.dispatch(&mut None, ticket, "en", NativeBudget::Exact(CLIP_WORK - 1))
                    .unwrap(),
                NativeDispatch::BudgetYield {
                    work: 0,
                    required_work: CLIP_WORK
                }
            ));
            assert!(matches!(
                vm.dispatch(&mut None, ticket, "en", NativeBudget::RetryMinimum(1))
                    .unwrap(),
                NativeDispatch::Ready { work: CLIP_WORK }
            ));
            break;
        }
        vm.dispatch(&mut None, ticket, "en", NativeBudget::Exact(256))
            .unwrap();
    }
    assert!(matches!(drive(&mut vm), RunOutcome::Waiting(_)));
    advance_clock(&mut vm, 0.125, 1);
    let late = advance_clock(&mut vm, 62.5, 1);
    assert!(late.work <= 5, "crossed inactive segments: {late:?}");
    vm.sync_stage().unwrap();
    let props = &vm.stage().node(vm.stage().root().unwrap()).unwrap().props;
    assert_eq!((props.x, props.y), (62.5, -62.5));
}

#[test]
fn motion_rejects_invalid_descriptions_before_claiming_properties() {
    let code = r#"fn dynamic(value) { value }
    fn opening() {
        let pose = model({sway: 0});
        let actor = stack();
        stage.replace(actor);
        let mut rejected = 0;
        try { let bad = motion(pose, {unknown: 1}); } catch err { rejected += 1; }
        try { let bad = motion(actor, dynamic({visible: 1})); } catch err { rejected += 1; }
        try { let bad = motion(pose, {sway: 1}, from: {other: 1}); } catch err { rejected += 1; }
        try { let bad = keyframes(pose, dynamic([(0,{sway:0}), (0,{sway:1})])); } catch err { rejected += 1; }
        try { let bad = keyframes(pose, [(0,{sway:0}), (1,{other:1})]); } catch err { rejected += 1; }
        let keys = [];
        for i in 0..257 { keys.append((i, {sway: i})); }
        try { let bad = keyframes(pose, keys); } catch err { rejected += 1; }
        try { let bad = image("hair", warp: (1,1,{sway: [(0,0)]},pose)); } catch err { rejected += 1; }
        try { let bad = warp_field(1,1, |u,v| (u, 3)); } catch err { rejected += 1; }
        try { let bad = warp_field(1,1, |u,v| { throw "sample"; }); } catch err { rejected += 1; }
        try { let bad = spring(pose, {sway:bind(pose.sway)}); } catch err { rejected += 1; }
        try { let bad = spring(pose, {sway:0}, damping:dynamic(0)); } catch err { rejected += 1; }
        try { let bad = blend_pose(pose, pose, model({sway:0}), 1); } catch err { rejected += 1; }
        if rejected != 12 || pose.sway != 0 { throw "invalid clip accepted"; }
        await parallel(
            motion(pose, {sway:1}, duration: 1, easing: "spring_out"),
            keyframes(actor, [(0,{x:5}), (1,{x:20})])
        ).run(owner: actor);
        if actor.x != 20 || pose.sway != 1 { throw "endpoint"; }
        narrator("complete");
    }"#;
    let mut vm = models::prepared(code);
    assert!(matches!(drive(&mut vm), RunOutcome::Waiting(_)));
    advance_clock(&mut vm, 1., 1);
    assert!(matches!(drive(&mut vm), RunOutcome::Waiting(_)));
    assert!(
        matches!(vm.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "complete")
    );
}
