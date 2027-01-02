use super::*;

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
    let mut vm = models::prepared(source);
    let keys = |vm: &Session| {
        let heap = vm.vm.heap();
        vm.stage()
            .nodes()
            .filter_map(|node| {
                let reel_ui::stage::NodeKind::Text(text) = &node.kind else {
                    return None;
                };
                assert_eq!(node.props.x, text.parse::<f64>().unwrap());
                let value = vm.fg.stage.value(heap, node.id).unwrap();
                let fields = heap.host_fields(value).unwrap();
                Some(heap.handle(heap.dict_entry(fields, 1).unwrap().0).unwrap())
            })
            .collect::<Vec<_>>()
    };
    models::drive(&mut vm, false);
    collect(&mut vm);
    let first = keys(&vm);
    assert_eq!(first.len(), 200);
    assert!(first.iter().all(|key| *key == first[0]));
    let advance = |vm: &mut Session| {
        let id = vm.reading.view().interaction.unwrap().id();
        for _ in 0..2 {
            vm.reading
                .handle_local_input(vm.reading.root_owner(), InputAction::Advance(id))
                .unwrap();
        }
        models::drive(vm, false);
        collect(vm);
    };
    advance(&mut vm);
    assert!(vm.vm.heap().import_handle(first[0]).is_err());
    advance(&mut vm);
    let rebuilt = keys(&vm);
    assert_eq!(rebuilt.len(), 200);
    assert!(rebuilt.iter().all(|key| *key == rebuilt[0]));
    assert_ne!(first[0], rebuilt[0]);
}

fn drive(vm: &mut Session) -> RunOutcome {
    loop {
        match next(vm) {
            RunOutcome::HostCall(ticket) => {
                dispatch_or_reject(vm, ticket, 256);
            }
            other => return other,
        }
    }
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
    let mut vm = setup(code, Context::Ordinary);
    assert!(matches!(drive(&mut vm), RunOutcome::Waiting(_)));
    collect(&mut vm);
    vm.sync_stage().unwrap();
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

    let mut vm = models::prepared(source);
    models::drive(&mut vm, false);
    collect(&mut vm);
    vm.sync_stage().unwrap();
    let card = stage_driver::button(&vm, "moving");
    assert!(vm.click(card).unwrap());
    models::drive(&mut vm, false);
    activities::advance_clock(&mut vm, 2., 4);
    let interaction = vm.reading.view().interaction.unwrap().id();
    for _ in 0..2 {
        vm.reading
            .handle_local_input(vm.reading.root_owner(), InputAction::Advance(interaction))
            .unwrap();
    }
    models::drive(&mut vm, false);
    collect(&mut vm);
    vm.sync_stage().unwrap();
    assert!(vm.stage().node(card).is_none());
    assert!(!vm.activities_need_time());
}
