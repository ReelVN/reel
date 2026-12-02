use super::*;
use reel_ui::stage::NodeKind;

fn shown(vm: &SessionVm) -> String {
    vm.stage()
        .nodes()
        .find_map(|node| {
            if node.props.visible
                && let NodeKind::Image { source, .. } = &node.kind
            {
                return Some(source.key().to_owned());
            }
            None
        })
        .unwrap()
}

fn advance_dialogue(vm: &mut SessionVm, session: &mut Session) {
    let id = session.view().interaction.unwrap().id();
    for _ in 0..2 {
        session
            .handle_local_input(session.root_owner(), InputAction::Advance(id))
            .unwrap();
    }
    models::drive(vm, session, false);
}

#[test]
fn frame_animation_example_runs_from_source_and_asb() {
    let example = include_str!("../../../tests/fixtures/scripts/author_frame_animation.aside");
    for encoded in [false, true] {
        let code = format!("{example}\nfn opening() {{ main(); }}");
        let (mut session, mut vm) = models::prepared(&code, encoded);
        models::drive(&mut vm, &mut session, false);
        vm.accept_presentation(&session, vm.presentation_request())
            .unwrap();
        models::drive(&mut vm, &mut session, false);
        for (time, expected) in [
            (0.125, "assets/sun.jpg"),
            (2., "assets/panels.png"),
            (3., "assets/panels.png"),
            (3.125, "assets/sun.jpg"),
            (5., "assets/panels.png"),
        ] {
            activities::advance_clock(&mut vm, &session, time, 1);
            models::drive(&mut vm, &mut session, false);
            assert_eq!(shown(&vm), expected);
        }
        assert!(!vm.activities_need_time());
    }
}

#[test]
fn frame_animation_coalesces_missed_frames_and_reuses_the_image_node() {
    let code = r#"fn opening() {
        let frames=["frame-a.png","frame-b.png","frame-c.png","frame-d.png"];
        let owner=stack(width:64,height:64);
        let timer=clock(interval:0.125,paused:true,owner:owner);
        owner.add(image(source:derive(||frames[timer.ticks%4]),width:64,height:64));
        stage.replace(owner);
        timer.resume();
        narrator("running");
    }"#;
    let (mut session, mut vm) = models::prepared(code, false);
    models::drive(&mut vm, &mut session, false);
    let image = vm
        .stage()
        .nodes()
        .find(|n| matches!(n.kind, NodeKind::Image { .. }))
        .unwrap()
        .id;
    for (time, expected) in [
        (0.124, "a"),
        (0.125, "b"),
        (0.249, "b"),
        (0.25, "c"),
        (0.875, "d"),
        (1., "a"),
    ] {
        activities::advance_clock(&mut vm, &session, time, 1);
        models::drive(&mut vm, &mut session, false);
        assert_eq!(shown(&vm), format!("frame-{expected}.png"));
        assert!(vm.stage().node(image).is_some());
        assert_eq!(
            vm.stage()
                .nodes()
                .filter(|n| matches!(n.kind, NodeKind::Image { .. }))
                .count(),
            1
        );
    }
}

#[test]
fn frame_animation_waits_for_presentation_and_preserves_pause_and_retirement() {
    let code = r#"fn opening() {
        let frames=["frame-a.png","frame-b.png"];
        let owner=stack(width:64,height:64);
        let timer=clock(interval:0.125,paused:true,owner:owner);
        owner.add(image(source:derive(||frames[timer.ticks%frames.len()]),width:64,height:64));
        stage.replace(owner);
        await stage.presented(owner:owner);timer.resume();
        narrator("started");timer.pause();narrator("paused");
        timer.resume();narrator("resumed");timer.stop();narrator("stopped");
        let retiring=clock(interval:0.125,owner:owner);owner.remove();
        let mut cancelled=false;try {await retiring;}catch error {cancelled=true;}
        if !cancelled {throw "clock owner survived retirement";}
        narrator("done");
    }"#;
    let (mut session, mut vm) = models::prepared(code, false);
    models::drive(&mut vm, &mut session, false);
    let node = vm
        .stage()
        .nodes()
        .find(|n| matches!(n.kind, NodeKind::Image { .. }))
        .unwrap()
        .id;
    activities::advance_clock(&mut vm, &session, 5., 1);
    models::drive(&mut vm, &mut session, false);
    assert_eq!(shown(&vm), "frame-a.png");
    assert!(!vm.activities_need_time());
    vm.accept_presentation(&session, vm.presentation_request())
        .unwrap();
    models::drive(&mut vm, &mut session, false);
    activities::advance_clock(&mut vm, &session, 5.375, 1);
    models::drive(&mut vm, &mut session, false);
    assert_eq!(shown(&vm), "frame-b.png");
    assert!(
        vm.stage().node(node).is_some(),
        "the image node must retain its identity"
    );
    advance_dialogue(&mut vm, &mut session);
    assert!(!vm.activities_need_time());
    activities::advance_clock(&mut vm, &session, 50., 1);
    models::drive(&mut vm, &mut session, false);
    assert_eq!(shown(&vm), "frame-b.png");
    advance_dialogue(&mut vm, &mut session);
    activities::advance_clock(&mut vm, &session, 50.125, 1);
    models::drive(&mut vm, &mut session, false);
    assert_eq!(shown(&vm), "frame-a.png");
    advance_dialogue(&mut vm, &mut session);
    activities::advance_clock(&mut vm, &session, 100., 1);
    models::drive(&mut vm, &mut session, false);
    assert_eq!(shown(&vm), "frame-a.png");
    advance_dialogue(&mut vm, &mut session);
    assert!(
        matches!(session.view().interaction,Some(crate::InteractionView::Dialogue(d)) if d.text()=="done")
    );
    assert!(!vm.activities_need_time());
}

#[test]
fn derived_animation_publishes_one_stage_update_per_tick() {
    let code = r#"fn opening() {
        let root=stack(width:960,height:544);
        let timer=clock(interval:0.016,owner:root);
        root.add(text("Animated scenery",x:derive(||timer.ticks*1.0)));
        for i in 0..29 {
            root.add(button("Menu",x:i%6*100,y:i/6*28));
        }
        stage.replace(root);
        narrator("A conversation stays visible while the scenery moves.");
    }"#;
    let (mut session, mut vm) = models::prepared(code, false);
    models::drive(&mut vm, &mut session, false);
    let moving = vm
        .stage()
        .node(vm.stage().root().unwrap())
        .unwrap()
        .children[0];
    let before = vm.stage.sync_count;
    for frame in 1..=24 {
        activities::advance_clock(&mut vm, &session, f64::from(frame) * 0.016 + 0.001, 64);
        models::drive(&mut vm, &mut session, false);
        assert_eq!(vm.stage().node(moving).unwrap().props.x, f64::from(frame));
    }
    assert_eq!(vm.stage.sync_count - before, 24);
}
