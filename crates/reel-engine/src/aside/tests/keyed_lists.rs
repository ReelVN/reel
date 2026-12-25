use super::{stage_driver::button, *};
use reel_ui::stage::NodeKind;

fn click(vm: &mut Session, label: &str) {
    assert!(vm.click(button(vm, label)).unwrap());
    drive(vm, true);
}
fn has_text(vm: &Session, value: &str) -> bool {
    vm.stage()
        .nodes()
        .any(|n| matches!(&n.kind, NodeKind::Text(s) if &**s == value))
}

fn drive(vm: &mut Session, gc: bool) {
    let budget = SessionBudget::Exact(instructions(23));
    for _ in 0..200_000 {
        match vm.run_slice(&mut None, budget, || 0).unwrap() {
            SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                let list = native_symbol(vm, ticket) == "reel::list";
                dispatch_or_reject(vm, ticket, 8);
                if gc && list {
                    collect(vm);
                }
            }
            SessionStep::Vm(RunOutcome::Fault(id)) => {
                panic!("list fault: {:?}", vm.vm.delivery_fault(id).unwrap())
            }
            SessionStep::Vm(RunOutcome::ResourceBlocked(e)) => panic!("list resource: {e:?}"),
            SessionStep::Vm(RunOutcome::Returned(_)) => vm.discard_delivery().unwrap(),
            SessionStep::Idle | SessionStep::Vm(RunOutcome::Waiting(_))
                if !vm.has_runnable_tasks() =>
            {
                vm.sync_stage().unwrap();
                return;
            }
            _ => {}
        }
    }
    panic!("list did not settle");
}

#[test]
fn keys_preserve_nodes_local_state_and_callbacks_while_values_and_order_change() {
    let source = r#"
    fn opening() {
        let data = model({items: [{id: "a", label: "A"}, {id: "b", label: "B"}], selected: "", built: 0});
        let rows = list(|| data.items, key: |item| item.id, build: |row| {
            data.built += 1;
            let local = model({clicks: 0});
            button(label: derive(|| f"{row.index}:{row.value.label}:{local.clicks}"), on_click: |e| {
                local.clicks += 1; data.selected = row.value.label;
            })
        });
        stage.replace(column() {
            rows;
            text(value: derive(|| f"built {data.built}, selected {data.selected}"));
            button("replace", on_click: |e| { data.items = [{id: "b", label: "Bee"}, {id: "a", label: "Ay"}, {id: "c", label: "C"}]; });
            button("field", on_click: |e| { data.items[0].label = "B2"; });
            button("remove", on_click: |e| { data.items.remove(1); });
            button("return", on_click: |e| { data.items.append({id: "a", label: "Again"}); });
        });
        narrator("ready");
    }"#;

    let mut vm = models::prepared(source);
    drive(&mut vm, true);
    let a = button(&vm, "0:A:0");
    let b = button(&vm, "1:B:0");
    click(&mut vm, "0:A:0");
    click(&mut vm, "replace");
    assert_eq!(button(&vm, "1:Ay:1"), a);
    assert_eq!(button(&vm, "0:Bee:0"), b);
    assert!(has_text(&vm, "built 3, selected A"));
    click(&mut vm, "1:Ay:1");
    assert!(has_text(&vm, "built 3, selected Ay"));
    click(&mut vm, "field");
    assert_eq!(button(&vm, "0:B2:0"), b);
    click(&mut vm, "remove");
    assert!(vm.stage().node(a).is_none());
    assert!(vm.stage().node(b).is_some());
    assert!(!vm.click(a).unwrap());
    click(&mut vm, "return");
    assert_ne!(button(&vm, "2:Again:0"), a);
    assert!(has_text(&vm, "built 4, selected Ay"));
    stage_driver::revoke_and_drain(&mut vm, 32, SliceBudget::default());
    collect(&mut vm);
    assert!(!vm.vm.heap().reactive_evaluating());
    assert!(vm.stage().nodes().next().is_none());
}

#[test]
fn large_reorder_builds_only_the_new_row_and_idle_has_no_list_work() {
    let source = r#"
    fn opening() {
        let data = model({items: [], built: 0});
        let mut i = 0; while i < 1000 { data.items.append(i); i += 1; }
        stage.replace(column() {
            list(|| data.items, key: |x| x, build: |row| { data.built += 1; text(value: derive(|| f"{row.key}:{row.index}")) });
            text(value: derive(|| f"built {data.built}"));
            button("reverse", on_click: |e| { data.items.reverse(); data.items.append(1000); });
        });
        narrator("ready");
    }"#;
    let session = session();
    let story = source::compile_story(source, "list_cost", 1, "opening").unwrap();
    // This workload deliberately exceeds the embedding host's default object
    // budget. Give it an explicit budget, including all persistent row bindings.
    let mut limits = VmLimits::default();
    limits.heap.max_objects = 131_072;
    limits.heap.max_bytes = 256 << 20;
    let mut vm = Session::load(session, story.program, limits).unwrap();
    vm.start(story.initializer).unwrap();
    drive(&mut vm, false);
    vm.start(story.entry).unwrap();
    drive(&mut vm, false);
    let id = vm
        .stage()
        .nodes()
        .find(|n| n.kind == NodeKind::Text("0:0".into()))
        .unwrap()
        .id;
    let control = button(&vm, "reverse");
    let start = std::time::Instant::now();
    vm.click(control).unwrap();
    drive(&mut vm, false);
    eprintln!(
        "1000-row reorder + append (debug, VM/stage): {:?}",
        start.elapsed()
    );
    assert_eq!(
        vm.stage().node(id).unwrap().kind,
        NodeKind::Text("0:999".into())
    );
    assert!(has_text(&vm, "built 1001"));
    let heap_before = vm.vm.heap().stats();
    let entries_before = vm.vm.stats().native_entries;
    for _ in 0..1000 {
        assert!(matches!(
            vm.run_slice(
                &mut None,
                SessionBudget::Exact(SliceBudget::default()),
                || 0
            )
            .unwrap(),
            SessionStep::Idle | SessionStep::Vm(RunOutcome::Waiting(_))
        ));
    }
    assert_eq!(
        vm.vm.heap().stats().charged_bytes,
        heap_before.charged_bytes
    );
    assert_eq!(
        vm.vm.heap().stats().chunk_allocations,
        heap_before.chunk_allocations
    );
    assert_eq!(vm.vm.stats().native_entries, entries_before);
}

#[test]
fn failed_reconciliation_preserves_mounted_children_and_reports_the_source() {
    let source = r#"fn opening() {
        let data = model({items: [1, 2]});
        stage.replace(column() {
            list(|| data.items, key: |x| x, build: |row| text(value: f"{row.value}"));
            button("duplicate", on_click: |e| { data.items.append(1); });
        });
        narrator("ready");
    }"#;
    let mut vm = models::prepared(source);
    drive(&mut vm, true);
    let before: Vec<_> = vm
        .stage()
        .nodes()
        .map(|n| (n.id, n.children.clone()))
        .collect();
    let duplicate = button(&vm, "duplicate");
    vm.click(duplicate).unwrap();
    loop {
        match vm
            .run_slice(
                &mut None,
                SessionBudget::Exact(SliceBudget::default()),
                || 0,
            )
            .unwrap()
        {
            SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                dispatch_or_reject(&mut vm, ticket, 1);
                collect(&mut vm);
            }
            SessionStep::Vm(RunOutcome::Fault(id)) => {
                let fault = vm.vm.delivery_fault(id).unwrap().unwrap();
                assert_eq!(fault.kind, FaultKind::Type);
                assert!(fault.location.source.is_some());
                break;
            }
            _ => {}
        }
    }
    let after: Vec<_> = vm
        .stage()
        .nodes()
        .map(|n| (n.id, n.children.clone()))
        .collect();
    assert_eq!(after, before);
    assert!(!vm.vm.heap().reactive_evaluating());
}
