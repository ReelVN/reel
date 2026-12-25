use super::*;
use aside_vm::PropertyId;
use reel_ui::stage::effect::EffectValue;

fn property(vm: &Session, id: reel_ui::stage::NodeId, field: stage::NodeProperty) -> PropertyId {
    let host = vm.stage.value(vm.vm.heap(), id).unwrap();
    PropertyId {
        host,
        field: vm.stage.property_offset(vm.vm.heap(), host).unwrap() + field.index() as u32,
    }
}

#[test]
fn clamping_a_selection_updates_its_bound_sibling_in_the_same_sync() {
    let mut vm = models::prepared(
        r#"fn opening() {
        let editor = text_input(value: "abcd");
        let marker = stack(x: bind(editor.selection_focus));
        stage.replace(stack { marker; editor; });
        editor.select_all();
        narrator("full");
        editor.value = "x";
        narrator("clamped");
    }"#,
        true,
    );
    models::drive(&mut vm, false);
    let marker = vm
        .stage()
        .node(vm.stage().root().unwrap())
        .unwrap()
        .children[0];
    assert_eq!(vm.stage().node(marker).unwrap().props.x, 4.);
    activities::advance_dialogue(&mut vm);
    vm.sync_stage().unwrap();
    assert_eq!(vm.stage().node(marker).unwrap().props.x, 1.);
}

fn mounted() -> Session {
    let code = r#"fn opening() {
        let root = stack();
        for i in 0..513 { root.add(text("stationary", x: i)); }
        stage.replace(root);
        narrator("ready");
    }"#;
    let mut vm = models::prepared(code, false);
    models::drive(&mut vm, false);
    vm
}

#[test]
fn unrelated_array_writes_leave_the_mounted_tree_current() {
    let mut vm = mounted();
    let private = vm.vm.heap_mut().alloc_array(&[Value::NULL]).unwrap();
    for i in 0..1024 {
        vm.vm
            .heap_mut()
            .set_field(private, 0, Value::int(i))
            .unwrap();
    }
    assert!(vm.stage.mounted_properties_current(vm.vm.heap()).unwrap());
    vm.sync_stage().unwrap();
}

fn update_x(writes: i64) {
    let mut vm = mounted();
    let root = vm.stage().root().unwrap();
    let child = vm.stage().node(root).unwrap().children[17];
    let x = property(&vm, child, stage::NodeProperty::X);
    // Put an invalid value outside the dirty mask. A whole-node decode would
    // try to convert it and fail, even if the final X happened to be correct.
    let y = property(&vm, child, stage::NodeProperty::Y);
    let heap = vm.vm.heap_mut();
    let fields = heap.host_fields(y.host).unwrap();
    let key = heap.dict_entry(fields, y.field).unwrap().0;
    heap.dict_store(fields, y.field, key, Value::bool(true))
        .unwrap();
    heap.accept_changes();
    for i in 1..=writes {
        vm.vm
            .heap_mut()
            .write_host_property(x, Value::int(i), true)
            .unwrap();
    }
    assert!(!vm.stage.mounted_properties_current(vm.vm.heap()).unwrap());
    vm.sync_stage().unwrap();
    assert_eq!(vm.stage().node(child).unwrap().props.x, writes as f64);
    assert!(vm.stage.mounted_properties_current(vm.vm.heap()).unwrap());
    assert_eq!(vm.stage().node(child).unwrap().props.y, 0.);
}

#[test]
fn one_write() {
    update_x(1);
}
#[test]
fn repeated_512_writes() {
    update_x(512);
}
#[test]
fn repeated_513_writes() {
    update_x(513);
}

#[test]
fn distinct_513_nodes_reach_their_final_values() {
    let mut vm = mounted();
    let root = vm.stage().root().unwrap();
    let children = vm.stage().node(root).unwrap().children.clone();
    for &child in &children {
        let field = property(&vm, child, stage::NodeProperty::Y);
        vm.vm
            .heap_mut()
            .write_host_property(field, Value::int(37), true)
            .unwrap();
    }
    vm.sync_stage().unwrap();
    assert!(
        children
            .iter()
            .all(|id| vm.stage().node(*id).unwrap().props.y == 37.)
    );
    collect(&mut vm);
    vm.sync_stage().unwrap();
    assert!(vm.stage.mounted_properties_current(vm.vm.heap()).unwrap());
}

#[test]
fn detached_roots_are_checked_at_the_collection_cutoff() {
    let code = r#"fn abandon() {
        let unused = stack() { stack(); };
        unused.x;
    }
    fn opening() {
        let retained = [];
        for i in 0..128 { retained.append(stack(x: i)); }
        stage.replace(stack());
        narrator("ready");
        retained[0].remove();
        abandon();
        narrator("settled");
        if retained[1].x != 1 { throw "detached root lost"; }
    }"#;
    let mut vm = models::prepared(code, false);
    models::drive(&mut vm, false);
    let first = vm.stage().detached_roots().next().unwrap();
    assert_eq!(vm.stage().detached_roots().len(), 128);
    let x = property(&vm, vm.stage().root().unwrap(), stage::NodeProperty::X);

    let interaction = vm.reading.view().interaction.unwrap().id();
    for _ in 0..2 {
        vm.reading
            .handle_local_input(vm.reading.root_owner(), InputAction::Advance(interaction))
            .unwrap();
    }
    vm.sync_reading().unwrap();
    models::drive(&mut vm, false);
    let abandoned = vm.stage().detached_roots().next_back().unwrap();
    let abandoned_child = vm.stage().node(abandoned).unwrap().children[0];
    assert!(vm.stage().node(first).is_none());
    assert_eq!(vm.stage().detached_roots().len(), 128);

    let step = GcBudget {
        units: 1,
        ..Default::default()
    };
    vm.begin_collection().unwrap();
    vm.vm
        .heap_mut()
        .write_host_property(x, Value::int(513), true)
        .unwrap();
    vm.sync_stage().unwrap();
    assert!(vm.stage().node(abandoned).is_some());
    while vm.vm.heap().phase() == aside_vm::GcPhase::Mark {
        vm.gc_step(step).unwrap();
    }
    assert_ne!(vm.vm.heap().phase(), aside_vm::GcPhase::Idle);
    vm.sync_stage().unwrap();
    assert!(vm.stage().node(abandoned).is_none());
    assert!(vm.stage().node(abandoned_child).is_none());
    assert_eq!(vm.stage().detached_roots().len(), 127);
    while vm.vm.heap().phase() != aside_vm::GcPhase::Idle {
        vm.gc_step(step).unwrap();
    }
    vm.sync_stage().unwrap();
}

#[test]
fn shared_effect_changes_reach_each_dependent_node() {
    let code = r#"
use reel::types::Fragment;
fn coverage(pixel: Fragment, amount: float = 0.5) -> float { amount }
fn opening() {
    let paint = effect(coverage);
    stage.replace(stack(effect: paint) { stack(effect: paint); stack(); });
    narrator("ready");
}"#;
    let mut vm = models::prepared(code, true);
    models::drive(&mut vm, false);
    let root = vm.stage().root().unwrap();
    let child = vm.stage().node(root).unwrap().children[0];
    let field = property(&vm, root, stage::NodeProperty::Effect);
    let fields = vm.vm.heap().host_fields(field.host).unwrap();
    let effect = vm.vm.heap().dict_entry(fields, field.field).unwrap().1;
    for value in [0.25, 0.75] {
        vm.vm
            .heap_mut()
            .write_host_property(
                PropertyId {
                    host: effect,
                    field: 0,
                },
                Value::float(value),
                true,
            )
            .unwrap();
    }
    assert!(!vm.stage.mounted_properties_current(vm.vm.heap()).unwrap());
    vm.sync_stage().unwrap();
    for id in [root, child] {
        assert_eq!(
            vm.stage()
                .node(id)
                .unwrap()
                .props
                .effect
                .as_ref()
                .unwrap()
                .values(),
            &[EffectValue::Float(0.75_f32.to_bits())]
        );
    }
}
