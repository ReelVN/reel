use super::*;

#[test]
fn repeated_constructor_sites_share_labels_after_a_backward_source_jump() {
    let source = r#"fn early() { text("early") }
fn opening() {
    let root = stack();
    stage.replace(root);
    let label = "中文🐈"; root.add(text(label));
    for i in 0..4 { root.add(early()); }
    narrator("ready");
}"#
    .replace('\n', "\r\n");
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(&source, encoded);
        models::drive(&mut vm, &mut session, false);
        let stage = vm.stage();
        let root = stage.node(stage.root().unwrap()).unwrap();
        let labels: Vec<_> = root
            .children
            .iter()
            .map(|&id| {
                stage
                    .node(id)
                    .unwrap()
                    .props
                    .appearance_origin
                    .as_ref()
                    .unwrap()
            })
            .collect();
        assert_eq!(labels[0].as_ref(), "model:5:33");
        assert_eq!(labels[1].as_ref(), "model:1:14");
        assert!(
            labels[2..]
                .iter()
                .all(|label| std::sync::Arc::ptr_eq(labels[1], label))
        );
    }
}

#[test]
fn node_property_names_share_storage_without_keeping_retired_schemas_alive() {
    let source = r#"
        fn page() { column() { for i in 0..200 { text(f"{i}", x: i); } } }
        fn opening() {
            stage.replace(page()); narrator("first");
            stage.replace(stack()); narrator("empty");
            stage.replace(page()); narrator("rebuilt");
        }
    "#;
    let (mut session, mut vm) = models::prepared(source, true);
    let keys = |vm: &SessionVm| {
        let heap = vm.vm.heap();
        vm.stage()
            .nodes()
            .filter_map(|node| {
                let reel_ui::stage::NodeKind::Text(text) = &node.kind else {
                    return None;
                };
                assert_eq!(node.props.x, text.parse::<f64>().unwrap());
                let value = vm.stage.value(heap, node.id).unwrap();
                let fields = heap.host_fields(value).unwrap();
                Some(heap.handle(heap.table_entry(fields, 1).unwrap().0).unwrap())
            })
            .collect::<Vec<_>>()
    };
    models::drive(&mut vm, &mut session, false);
    collect(&mut vm);
    let first = keys(&vm);
    assert_eq!(first.len(), 200);
    assert!(first.iter().all(|key| *key == first[0]));
    let advance = |vm: &mut SessionVm, session: &mut Session| {
        let id = session.view().interaction.unwrap().id();
        for _ in 0..2 {
            session
                .handle_local_input(session.root_owner(), InputAction::Advance(id))
                .unwrap();
        }
        models::drive(vm, session, false);
        collect(vm);
    };
    advance(&mut vm, &mut session);
    assert!(vm.vm.heap().import_handle(first[0]).is_err());
    advance(&mut vm, &mut session);
    let rebuilt = keys(&vm);
    assert_eq!(rebuilt.len(), 200);
    assert!(rebuilt.iter().all(|key| *key == rebuilt[0]));
    assert_ne!(first[0], rebuilt[0]);
}

fn drive(vm: &mut SessionVm, session: &mut Session) -> RunOutcome {
    loop {
        match next(vm, session) {
            RunOutcome::HostCall(ticket) => {
                if let Err(error) = vm.dispatch(session, ticket, "en", NativeBudget::Exact(256)) {
                    vm.reject_native(session, ticket, error).unwrap();
                }
            }
            other => return other,
        }
    }
}

#[test]
fn bound_node_methods_edit_the_same_tree_and_retire_owned_activities() {
    let code = r#"fn dynamic(value) {value} fn opening() {
        let first = text("first");
        let root = column() { first; };
        stage.replace(root);
        let insert = root.add;
        let part = column() { text("nested"); };
        let moving = tween(part, x: 100).run(owner: part);
        if insert(index: 0, child: part) != part { throw "identity"; }
        narrator("indexed");
        let last = root.add(text("last"));
        let mut rejected = 0;
        try { root.add(first); } catch error { rejected += 1; }
        try { last.add(text("leaf child")); } catch error { rejected += 1; }
        try { root.add(text("bad index"), index: -1); } catch error { rejected += 1; }
        try { root.add(text("far index"), index: 99); } catch error { rejected += 1; }
        try { dynamic(root).add = null; } catch error { rejected += 1; }
        try { dynamic(insert)(receiver: last, child: text("override")); } catch error { rejected += 1; }
        if rejected != 6 { throw "invalid edit accepted"; }
        let remove_part = part.remove;
        narrator("inserted");
        root.move(last, index: 0);
        last.reparent(root, index: 1);
        root.move(first, index: 0);
        narrator("reordered");
        remove_part();
        remove_part();
        let mut cancelled = false;
        try { await moving; } catch error { cancelled = true; }
        if !cancelled { throw "removed target still animates"; }
        first.value = "retained";
        narrator("removed");
        root.clear();
        let mut retired = 0;
        try { first.value = "bad"; } catch error { retired += 1; }
        try { root.add(last); } catch error { retired += 1; }
        if retired != 2 { throw "child resurrected"; }
        insert(text("replacement"));
        narrator("cleared");
        root.remove();
        true
    }"#;
    let (mut session, mut vm) = setup(code, Context::Ordinary);
    let mut root = None;
    let mut children = None;
    for (labels, count, retains_children) in [
        (vec!["nested", "first"], 4, true),
        (vec!["nested", "first", "last"], 5, true),
        (vec!["first", "nested", "last"], 5, true),
        (vec!["retained", "last"], 3, true),
        (vec!["replacement"], 2, false),
    ] {
        let outcome = drive(&mut vm, &mut session);
        assert!(matches!(outcome, RunOutcome::Waiting(_)), "{outcome:?}");
        collect(&mut vm);
        vm.sync_stage(&session).unwrap();
        let id = vm.stage().root().unwrap();
        assert_eq!(*root.get_or_insert(id), id);
        let heap = vm.vm.heap();
        let value = vm.stage.value(heap, id).unwrap();
        let edges = heap.host_payload(value, 1).unwrap();
        let children_handle = heap.handle(edges).unwrap();
        if retains_children {
            assert_eq!(*children.get_or_insert(children_handle), children_handle);
        }
        let direct = &vm.stage().node(id).unwrap().children;
        assert_eq!(heap.sequence_len(edges).unwrap() as usize, direct.len());
        for (index, &child) in direct.iter().enumerate() {
            let edge = heap.sequence_get(edges, index as u32).unwrap();
            assert_eq!(vm.stage.id(heap, edge).unwrap(), child);
        }
        // Traverse in authored order instead of the registry's allocation order.
        let mut pending = vec![id];
        let mut texts = Vec::new();
        let mut visited = 0;
        while let Some(id) = pending.pop() {
            let node = vm.stage().node(id).unwrap();
            if let reel_ui::stage::NodeKind::Text(text) = &node.kind {
                texts.push(text.as_ref());
            }
            pending.extend(node.children.iter().rev().copied());
            visited += 1;
        }
        assert_eq!(texts, labels);
        assert_eq!(visited, count);
        let id = session.view().interaction.unwrap().id();
        for _ in 0..2 {
            session
                .handle_local_input(session.root_owner(), InputAction::Advance(id))
                .unwrap();
        }
    }
    let outcome = drive(&mut vm, &mut session);
    assert!(matches!(outcome, RunOutcome::Returned(_)), "{outcome:?}");
    assert_eq!(vm.retain_return(&session).unwrap().as_bool(), Some(true));
    assert!(vm.stage().root().is_none());
    collect(&mut vm);
    vm.sync_stage(&session).unwrap();
    assert_eq!(vm.stage().nodes().count(), 0);
}

#[test]
fn detached_components_reject_cycles_without_changing_either_tree() {
    let code = r#"fn opening() {
        let inner = stack();
        let outer = stack() { inner; };
        let mut rejected = 0;
        try { inner.add(outer); } catch error { rejected += 1; }
        try { outer.add(outer); } catch error { rejected += 1; }
        if rejected != 2 { throw "cycle"; }
        stage.replace(outer);
        narrator("still usable");
    }"#;
    let (mut session, mut vm) = setup(code, Context::Ordinary);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Waiting(_)
    ));
    collect(&mut vm);
    vm.sync_stage(&session).unwrap();
    let root = vm.stage().node(vm.stage().root().unwrap()).unwrap();
    assert_eq!(root.children.len(), 1);
    assert!(
        vm.stage()
            .node(root.children[0])
            .unwrap()
            .children
            .is_empty()
    );
}

#[test]
fn same_parent_move_preserves_identity_bindings_activities_and_ownership() {
    let source = r#"fn opening() {
        let first = text("first");
        let second = text("second");
        let third = text("third");
        let root = stack { first; second; third; };
        stage.replace(root);
        let job = tween(first, x: 80, duration: 2).run(owner: first);
        let move = root.move;
        if move(first, index: 2) != first { throw "move identity"; }
        root.move(first, index: 2);
        first.value = "moving";
        let mut rejected = 0;
        try { root.move(first, index: -1); } catch e { rejected += 1; }
        try { root.move(first, index: 3); } catch e { rejected += 1; }
        try { root.move(text("detached"), index: 0); } catch e { rejected += 1; }
        let other = stack { text("other"); };
        try { other.move(first, index: 0); } catch e { rejected += 1; }
        try { root.move(root, index: 0); } catch e { rejected += 1; }
        if rejected != 5 { throw "invalid reorder"; }
        narrator("reordered");
        if await job != "Completed" || first.x != 80 { throw "animation survived"; }
        root.move(first, index: 0);
        let pending = tween(first, y: 100, duration: 10).run(owner: first);
        root.move(first, index: 1);
        first.remove();
        let mut cancelled = false;
        try { await pending; } catch e { cancelled = true; }
        if !cancelled { throw "owner still retires"; }
        narrator("removed");
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(source, encoded);
        models::drive(&mut vm, &mut session, false);
        let root = vm.stage().root().unwrap();
        let ids = vm.stage().node(root).unwrap().children.clone();
        let labels = |vm: &SessionVm| {
            vm.stage()
                .node(root)
                .unwrap()
                .children
                .iter()
                .map(|id| match &vm.stage().node(*id).unwrap().kind {
                    reel_ui::stage::NodeKind::Text(text) => text.to_string(),
                    _ => panic!("text"),
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(labels(&vm), ["second", "third", "moving"]);
        collect(&mut vm);
        activities::advance_clock(&mut vm, &session, 2., 4);
        assert_eq!(vm.stage().node(root).unwrap().children, ids);
        let interaction = session.view().interaction.unwrap().id();
        for _ in 0..2 {
            session
                .handle_local_input(session.root_owner(), InputAction::Advance(interaction))
                .unwrap();
        }
        models::drive(&mut vm, &mut session, false);
        assert_eq!(labels(&vm), ["second", "third"]);
        assert_eq!(vm.stage().node(root).unwrap().children, ids[..2]);
        assert!(!vm.activities_need_time());
    }
}

#[test]
fn same_parent_reorder_callbacks_keep_the_animation() {
    use reel_ui::stage::NodeKind;
    let source = r##"// Supply fonts/body.ttf relative to the asset root. No artwork is required.
fn main() {
    game.configure(title: "Keep the same card", width: 800, height: 500, fonts: ["fonts/body.ttf"]);
    let cards = stack(width: 800, height: 360);
    let left = button(
        "Blue card", x: 160, y: 70, width: 300, height: 240, decorated: false,
        background: "#3b6594",
        on_click: |event| {
            cards.move(event.target, index: 1);
        }
    );
    let right = button(
        "Red card", x: 330, y: 100, width: 300, height: 240, decorated: false,
        background: "#ab5b62",
        on_click: |event| {
            cards.move(event.target, index: 1);
        }
    );
    cards.add(left);
    cards.add(right);
    stage.replace(
        stack(width: 800, height: 500, background: "#142335") {
            cards;
            column(x: 80, y: 390, gap: 10) {
                text("Click the exposed part of a card to bring it forward.", font_size: 22);
                text(
                    "The blue card keeps moving, with the same callback and identity.",
                    font_size: 18
                );
            }
        }
    );
    await stage.presented(owner: cards);
    repeat(
            sequence(
                tween(left, y: 50, duration: 1.5, easing: "in_out"),
                tween(left, y: 90, duration: 1.5, easing: "in_out")
            )
        ).run(owner: left);
}

"##
    .replace("fn main()", "fn opening()");
    let (mut session, mut vm) = models::prepared(&source, false);
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Waiting(_)
    ));
    vm.accept_presentation(&session, vm.presentation_request())
        .unwrap();
    assert!(matches!(
        drive(&mut vm, &mut session),
        RunOutcome::Returned(_)
    ));
    vm.discard_delivery(&mut session).unwrap();
    vm.sync_stage(&session).unwrap();
    let blue = vm.stage().nodes().find(|node| matches!(&node.kind, NodeKind::Button {label: Some(label), ..} if label == "Blue card")).unwrap().id;
    let red = vm.stage().nodes().find(|node| matches!(&node.kind, NodeKind::Button {label: Some(label), ..} if label == "Red card")).unwrap().id;
    let cards = vm.stage().node(blue).unwrap().parent.unwrap();
    assert_eq!(vm.stage().node(cards).unwrap().children, [blue, red]);
    for (target, order) in [(blue, [red, blue]), (red, [blue, red]), (blue, [red, blue])] {
        assert!(vm.click(&mut session, target).unwrap());
        models::drive(&mut vm, &mut session, false);
        assert_eq!(vm.stage().node(cards).unwrap().children, order);
    }
    activities::advance_clock(&mut vm, &session, 0.75, 4);
    vm.sync_stage(&session).unwrap();
    assert_eq!(vm.stage().node(blue).unwrap().props.y, 60.);
    assert!(
        vm.activities_need_time(),
        "the original repeating animation survives every reorder"
    );
}

#[test]
fn reparent_keeps_bindings_callbacks_and_node_owned_work_after_old_parent_retires() {
    let source = r#"fn opening() {
        let state = model({caption: "moving"});
        let card = button(derive(|| state.caption), on_click: || { state.caption = "clicked"; });
        let first = stack { card; };
        let second = stack();
        stage.replace(row { first; second; });
        let moving = tween(card, x: 80, duration: 2).run(owner: card);
        let transferred = card.reparent(second);
        if transferred != card { throw "changed node identity"; }
        first.remove();
        narrator("transferred");
        if await moving != "Completed" || card.x != 80 { throw "lost animation"; }
        if state.caption != "clicked" { throw "lost callback or binding"; }
        let pending = tween(card, y: 100, duration: 10).run(owner: card);
        second.remove();
        let mut cancelled = false;
        try { await pending; } catch error { cancelled = true; }
        if !cancelled { throw "new parent does not own lifetime"; }
        narrator("retired");
    }"#;
    for encoded in [false, true] {
        let (mut session, mut vm) = models::prepared(source, encoded);
        models::drive(&mut vm, &mut session, false);
        collect(&mut vm);
        vm.sync_stage(&session).unwrap();
        let card = vm
            .stage()
            .nodes()
            .find(|node| {
                matches!(&node.kind,
                    reel_ui::stage::NodeKind::Button { label: Some(label), .. } if label == "moving"
                )
            })
            .unwrap()
            .id;
        assert!(vm.click(&mut session, card).unwrap());
        models::drive(&mut vm, &mut session, false);
        activities::advance_clock(&mut vm, &session, 2., 4);
        let interaction = session.view().interaction.unwrap().id();
        for _ in 0..2 {
            session
                .handle_local_input(session.root_owner(), InputAction::Advance(interaction))
                .unwrap();
        }
        models::drive(&mut vm, &mut session, false);
        collect(&mut vm);
        vm.sync_stage(&session).unwrap();
        assert!(vm.stage().node(card).is_none());
        assert!(!vm.activities_need_time());
    }
}

#[test]
fn invert_is_a_validated_reactive_node_property() {
    let (mut session, mut runtime) = super::models::prepared(
        r#"
        fn opening() {
            let state = model({amount: 0.25});
            let scene = stack(invert: derive(|| state.amount)) { text("content"); };
            stage.replace(scene);
            state.amount = 0.75;
            let other = text("untouched");
            if other.invert != 0 { throw "default inversion"; }
            let mut rejected = false;
            try { other.invert = 2; } catch error { rejected = true; }
            if !rejected || other.invert != 0 { throw "invalid inversion accepted"; }
            narrator("ready");
        }
    "#,
        true,
    );
    super::models::drive(&mut runtime, &mut session, false);
    let root = runtime
        .stage()
        .node(runtime.stage().root().unwrap())
        .unwrap();
    assert_eq!(root.props.invert, 0.75);
    assert_eq!(
        runtime.stage().node(root.children[0]).unwrap().props.invert,
        0.
    );
}

#[test]
fn blend_is_a_validated_reactive_node_property() {
    use reel_ui::frame::BlendMode;
    use reel_ui::peniko::{Compose, Mix};
    for (name, expected) in [
        ("normal", BlendMode::default()),
        (
            "add",
            reel_ui::peniko::BlendMode::new(Mix::Normal, Compose::PlusLighter).into(),
        ),
        ("subtract", BlendMode::Subtract),
        ("multiply", Mix::Multiply.into()),
        ("screen", Mix::Screen.into()),
        ("overlay", Mix::Overlay.into()),
        ("hard_light", Mix::HardLight.into()),
        ("color_dodge", Mix::ColorDodge.into()),
        ("lighten", Mix::Lighten.into()),
        ("difference", Mix::Difference.into()),
        ("soft_light", Mix::SoftLight.into()),
        ("linear_burn", BlendMode::LinearBurn),
    ] {
        let source = format!(
            r#"
            fn opening() {{
                let state = model({{mode: "normal"}});
                let scene = stack(blend: derive(|| state.mode));
                let other = stack();
                if other.blend != "normal" {{ throw "blend default"; }}
                let mut rejected = false;
                try {{ other.blend = "unknown"; }} catch error {{ rejected = true; }}
                if !rejected || other.blend != "normal" {{ throw "blend validation"; }}
                stage.replace(scene);
                state.mode = "{name}";
                narrator("ready");
            }}
        "#
        );
        for asb in [false, true] {
            let (mut session, mut runtime) = models::prepared(&source, asb);
            models::drive(&mut runtime, &mut session, false);
            assert_eq!(
                runtime
                    .stage()
                    .node(runtime.stage().root().unwrap())
                    .unwrap()
                    .props
                    .blend,
                expected
            );
        }
    }
}
