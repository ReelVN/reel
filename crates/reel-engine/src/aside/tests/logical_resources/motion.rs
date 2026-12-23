//! Motion descriptions keep model property identity through mutation and restore.
use super::*;

#[test]
fn restored_pose_keeps_model_and_state_bindings_before_their_sources() {
    let source = r#"
        use std::resume::{state, root};
        class Scene {
            let mut reflected: float = 0.0;
            let pose: dict = {obsolete: 0, mirror: 0.0, turn: 0.0};
            let mut sprite: ImageNode | null = null;
            let mut moving: Activity | null = null;
        }
        state(Scene, "cast");
        root(main, "game");
        fn main(s: Scene = model(Scene())) { s }
        fn opening() {
            let s = main();
            let pose = s.pose;
            let sprite = image("sprite.png", x: 2.0);
            s.sprite = sprite;
            pose.turn = bind(sprite.x);
            let mirrored = bind(pose.turn, scale: -2, offset: 1);
            s.reflected = mirrored;
            pose.mirror = mirrored;
            pose.remove("obsolete");
            pose.extra = bind(s.reflected, offset: 3);
            sprite.y = bind(pose.extra);
            stage.replace(sprite);
            s.moving = motion(pose, {turn: 10}, duration: 2).run(owner: sprite);
            persistent.write("capture",s);
        }
    "#;
    for encoded in [false, true] {
        let (session, mut old, _, value) = pending_resource_write(source, encoded);
        advance_clock(&mut old, &session, 0.5, 1);
        assert_eq!(field(&old, value, "reflected").as_float(), Some(-7.));
        let document = capture_document(&mut old, value);
        document.inspect(&["aside.property".into()]).unwrap();
        let changed = source.replace("class Scene {", "class Scene { let added: int = 1;");
        let (session, mut current, _, _) = pending_resource_write(&changed, encoded);
        let (root, loaded) = restore_document(&mut current, document);
        let sprite = field(&current, loaded, "sprite");
        let id = mount(&mut current, &session, sprite);
        while !current.adopt_checkpoint_resources(&session, 1).unwrap() {}
        advance_clock(&mut current, &session, 1., 1);
        current.sync_stage(&session).unwrap();
        let props = &current.stage.scene.node(id).unwrap().props;
        assert_eq!((props.x, props.y), (8., -12.));
        assert_eq!(field(&current, loaded, "reflected").as_float(), Some(-15.));
        let mirror = aside_vm::PropertyId {
            host: field(&current, loaded, "pose"),
            field: 0,
        };
        let heap = current.vm.heap();
        assert_eq!(heap.host_property(mirror).unwrap().as_float(), Some(-15.));
        assert!(!heap.property_source(mirror).unwrap().1);
        current.vm.heap_mut().release_root(root).unwrap();
    }
}

#[test]
fn restored_springs_wake_and_keep_their_launch_order_across_independent_handles() {
    let source = r#"
        use std::resume::{state, root};
        class Scene {
            let mut sprite: ImageNode | null = null;
            let mut controllers: array = [];
        }
        state(Scene, "chain");
        root(main, "game");
        fn main(s: Scene = model(Scene())) { s }
        fn opening() {
            let s = main();
            let node = image("sprite.png");
            s.sprite = node;
            stage.replace(node);
            let parent = spring(node, {x: 10}, frequency: 1).run(owner: node);
            let child = spring(node, {y: bind(node.x)}, frequency: 1).run(owner: node);
            s.controllers = [child, parent];
            persistent.write("capture",s);
        }
    "#;
    let (original, mut old, _, value) = pending_resource_write(source, true);
    advance_clock(&mut old, &original, 0.125, 1);
    let document = capture_document(&mut old, value);
    let (session, mut current, _, _) = pending_resource_write(source, true);
    let (root, loaded) = restore_document(&mut current, document);
    let sprite = field(&current, loaded, "sprite");
    let id = mount(&mut current, &session, sprite);
    while !current.adopt_checkpoint_resources(&session, 1).unwrap() {}
    assert!(current.activities_need_time());
    assert!(current.activities_poll_after().is_some());
    advance_clock(&mut old, &original, 0.25, 1);
    advance_clock(&mut current, &session, 0.125, 1);
    old.sync_stage(&original).unwrap();
    current.sync_stage(&session).unwrap();
    let expected = &old.stage().node(old.stage().root().unwrap()).unwrap().props;
    let actual = &current.stage().node(id).unwrap().props;
    assert!(expected.y > 0.);
    assert_eq!((actual.x, actual.y), (expected.x, expected.y));
    current.vm.heap_mut().release_root(root).unwrap();
}

#[test]
fn single_channel_clip_restores_the_final_held_segment_of_256_keys() {
    let source = r#"
        use std::resume::{state, root};
        class Scene {
            let mut sprite: ImageNode | null = null;
            let mut moving: Activity | null = null;
        }
        state(Scene, "clip");
        root(main, "game");
        fn main(s: Scene = model(Scene())) { s }
        fn opening() {
            let s = main();
            let sprite = image("sprite.png");
            s.sprite = sprite;
            stage.replace(sprite);
            let keys = [];
            for i in 0..255 { keys.append((i, {x: i})); }
            keys.append((255, {x: 512}, "step_end"));
            s.moving = keyframes(sprite, keys).run(owner: sprite);
            persistent.write("capture",s);
        }
    "#;
    let (session, mut old, _, value) = pending_resource_write(source, true);
    advance_clock(&mut old, &session, 254.25, 1);
    let document = capture_document(&mut old, value);
    let (session, mut current, _, _) = pending_resource_write(source, true);
    let (root, loaded) = restore_document(&mut current, document);
    let sprite = field(&current, loaded, "sprite");
    let id = mount(&mut current, &session, sprite);
    while !current.adopt_checkpoint_resources(&session, 1).unwrap() {}
    for (elapsed, expected) in [(0.5, 254.), (0.75, 512.)] {
        advance_clock(&mut current, &session, elapsed, 1);
        current.sync_stage(&session).unwrap();
        assert_eq!(current.stage.scene.node(id).unwrap().props.x, expected);
    }
    current.vm.heap_mut().release_root(root).unwrap();
}

#[test]
fn restored_clip_preserves_mixed_pose_and_spring_momentum() {
    let source = r#"
        use std::resume::{state, root};
        class Scene {
            let pose: dict = {turn: 0.0, fringe: 0.0, mix: 0.5};
            let mut sprite: ImageNode | null = null;
            let mut moving: Activity | null = null;
        }
        state(Scene, "cast");
        root(main, "game");
        fn main(s: Scene = model(Scene())) { s }
        fn opening() {
            let s = main();
            let base = model({turn: 0.2});
            let layer = model({turn: 0.0});
            let pose = s.pose;
            let node = image("sprite.png", x: bind(pose.turn), y: bind(pose.fringe));
            s.sprite = node;
            stage.replace(node);
            s.moving = parallel(
                spring(pose, {fringe: bind(pose.turn, scale: -2)}, frequency: 1.5, damping: 0.4),
                blend_pose(pose, base, layer, bind(pose.mix)),
                repeat(keyframes(layer, [
                    (0, {turn: 0.0}), (0.25, {turn: 0.9}), (1, {turn: 0.0}, "sine_out")
                ]))
            ).run(owner: node);
            persistent.write("capture",s);
        }
    "#;
    for encoded in [false, true] {
        let (original, mut old, _, value) = pending_resource_write(source, encoded);
        advance_clock(&mut old, &original, 0.125, 1);
        let document = capture_document(&mut old, value);
        let (session, mut current, _, _) = pending_resource_write(source, encoded);
        let (root, loaded) = restore_document(&mut current, document);
        let sprite = field(&current, loaded, "sprite");
        let id = mount(&mut current, &session, sprite);
        while !current.adopt_checkpoint_resources(&session, 1).unwrap() {}
        for dt in [0.0625, 0.25, 0.875, 1.125] {
            advance_clock(&mut old, &original, 0.125 + dt, 1);
            old.sync_stage(&original).unwrap();
            advance_clock(&mut current, &session, dt, 1);
            current.sync_stage(&session).unwrap();
            let expected = &old.stage().node(old.stage().root().unwrap()).unwrap().props;
            let actual = &current.stage().node(id).unwrap().props;
            assert_eq!((actual.x, actual.y), (expected.x, expected.y));
        }
        current.vm.heap_mut().release_root(root).unwrap();
    }
}

#[test]
fn model_motion_restores_bound_fields_after_removing_an_earlier_slot() {
    let source = r#"
        use std::resume::{state, root};
        class Scene {
            let pose: dict = {temporary: 7, sway: 0, breath: 0};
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
