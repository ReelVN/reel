//! Motion descriptions keep model property identity through mutation and restore.
use super::*;

#[test]
fn model_motion_restores_bound_fields_after_removing_an_earlier_slot() {
    let source = r#"
        use std::resume::{state, root};
        class Scene {
            let pose: table = {temporary: 7, sway: 0, breath: 0};
            let mut sprite: ImageNode | null = null;
            let mut moving: Activity | null = null;
        }
        state(Scene, "scene");
        root(main, "game");
        fn main(s: Scene = model(Scene())) { s }
        fn opening() {
            let s = main();
            let pose = s.pose;
            let shapes = {
                sway: [(0, 0), (0, 0), (0.5, 0), (0.5, 0)],
                breath: [(0, 0), (0, 0), (0, 0.25), (0, 0.25)]
            };
            let node = image("sprite.png", x: bind(pose.sway), y: bind(pose.breath),
                warp: (1, 1, shapes, pose));
            s.sprite = node;
            stage.replace(node);
            s.moving = motion(pose, {sway: 1, breath: -2}, duration: 2).run(owner: node);
            pose.remove("temporary");
            persistent.write("capture",s);
        }
    "#;
    for encoded in [false, true] {
        let (session, mut old, _, value) = pending_resource_write(source, encoded);
        advance_clock(&mut old, &session, 0.5, 1);
        let document = capture_document(&mut old, value);
        let (session, mut current, _, _) = pending_resource_write(source, encoded);
        let (root, loaded) = restore_document(&mut current, document);
        let sprite = field(&current, loaded, "sprite");
        let id = mount(&mut current, &session, sprite);
        let props = &current.stage.scene.node(id).unwrap().props;
        assert_eq!((props.x, props.y), (0.25, -0.5));
        while !current.adopt_checkpoint_resources(&session, 1).unwrap() {}
        advance_clock(&mut current, &session, 1., 1);
        current.sync_stage(&session).unwrap();
        let props = &current.stage.scene.node(id).unwrap().props;
        assert_eq!((props.x, props.y), (0.75, -1.5));
        let reel_ui::stage::NodeKind::Image {
            warp: Some(grid), ..
        } = &current.stage.scene.node(id).unwrap().kind
        else {
            panic!("restored image lost its shape channels");
        };
        assert_eq!(grid.offsets[3], [0.375, -0.25]);
        let pose = field(&current, loaded, "pose");
        let sway = aside_vm::PropertyId {
            host: pose,
            field: 0,
        };
        assert_eq!(
            current.vm.heap().host_property(sway).unwrap().as_float(),
            Some(0.75)
        );
        current
            .vm
            .heap_mut()
            .write_host_property(sway, Value::float(0.4), true)
            .unwrap();
        advance_clock(&mut current, &session, 2., 1);
        current.sync_stage(&session).unwrap();
        let props = &current.stage.scene.node(id).unwrap().props;
        assert_eq!((props.x, props.y), (0.4, -1.5));
        assert!(!current.activities.needs_time());
        current.vm.heap_mut().release_root(root).unwrap();
    }
}

#[test]
fn removed_motion_fields_cancel_active_and_delayed_claims() {
    let source = r#"fn opening() {
        let pose = model({sway: 0});
        let moving = motion(pose, {sway: 1}, duration: 2).run();
        pose.remove("sway");
        pose.sway = 2;
        let mut cancelled = false;
        try { await moving; } catch error { cancelled = true; }
        if !cancelled || pose.sway != 2 { throw "removed field remained active"; }
        let delayed = model({sway: 0});
        let original = motion(delayed, {sway: 1}, duration: 2);
        let pending = sequence(delay(1), original).run();
        delayed.clear();
        delayed.sway = 3;
        cancelled = false;
        try { await pending; } catch error { cancelled = true; }
        if !cancelled || delayed.sway != 3 { throw "a delayed field was reused"; }
        let mut retired = false;
        try { original.run(); } catch error { retired = true; }
        if !retired { throw "a stale action targeted another field"; }
        narrator("done");
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(source, encoded);
        models::drive(&mut vm, &mut session, true);
        assert!(!vm.activities.needs_time());
        assert!(
            matches!(session.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "done")
        );
    }
}
