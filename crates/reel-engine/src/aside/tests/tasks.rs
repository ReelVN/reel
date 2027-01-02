use super::{
    models::{drive, prepared},
    *,
};
use reel_ui::stage::NodeKind;

#[test]
fn callback_retirement_preserves_next_task_and_wait_order() {
    let code = r#"fn opening() {
        let log=text("");
        let gate=completion();
        stage.replace(column {
            log;
            button("A", on_click: || { log.value += "A"; });
            button("B", on_click: || { log.value += "B"; await gate; log.value += "b"; });
            button("C", on_click: || { log.value += "C"; });
            button("resume", on_click: || { gate.resolve(); log.value += "R"; });
        });
    }"#;
    let click = |vm: &mut Session, label: &str| {
        let id = vm
            .stage()
            .nodes()
            .find_map(|node| match &node.kind {
                NodeKind::Button {
                    label: Some(name), ..
                } if name == label => Some(node.id),
                _ => None,
            })
            .unwrap();
        assert!(vm.click(id).unwrap());
    };
    let log = |vm: &Session| {
        vm.stage()
            .nodes()
            .find_map(|node| match &node.kind {
                NodeKind::Text(text) => Some(text.to_string()),
                _ => None,
            })
            .unwrap()
    };

    let mut vm = prepared(code);
    drive(&mut vm, false);
    for label in ["A", "B", "C"] {
        click(&mut vm, label);
    }
    drive(&mut vm, false);
    assert_eq!(
        log(&vm),
        "ABC",
        "retiring A must leave B next, then C can run while B awaits"
    );
    assert_eq!(vm.fg.scheduler.callbacks().len(), 1);
    assert!(
        vm.fg.scheduler.callbacks()[0]
            .wait()
            .is_some_and(|wait| vm.vm.wait_is_pending(wait))
    );
    for label in ["A", "C"] {
        click(&mut vm, label);
    }
    drive(&mut vm, false);
    assert_eq!(
        log(&vm),
        "ABCAC",
        "new callbacks retain order beside a suspended task"
    );
    click(&mut vm, "resume");
    drive(&mut vm, false);
    assert_eq!(
        log(&vm),
        "ABCACRb",
        "the resumed task follows the resolver's synchronous segment"
    );
    assert!(vm.fg.scheduler.callbacks().is_empty());
    for label in ["A", "C"] {
        click(&mut vm, label);
    }
    drive(&mut vm, false);
    assert_eq!(
        log(&vm),
        "ABCACRbAC",
        "an idle scheduler starts the next batch in arrival order"
    );
}

#[test]
fn session_shutdown_releases_waiting_script_task_roots() {
    let code = r#"fn opening() {
        let started = completion();
        spawn(|| { started.resolve(); await completion(); });
        await started;
    }"#;

    let mut vm = prepared(code);
    drive(&mut vm, true);
    assert_eq!(vm.fg.scheduler.callbacks().len(), 1);
    vm.revoke(&mut None).unwrap();
    for _ in 0..100_000 {
        if !vm.cleanup_pending() {
            break;
        }
        vm.cleanup_step(1, SessionBudget::Exact(SliceBudget::default()), || 0)
            .unwrap();
    }
    assert!(!vm.cleanup_pending());
    assert!(vm.fg.scheduler.callbacks().is_empty());
    collect(&mut vm);
    assert_eq!(vm.vm.heap().stats().roots, 0);
}

#[test]
fn task_fault_keeps_original_source_as_a_cause_after_gc_and_await() {
    let code = "fn broken() { throw \"original failure\"; }\nfn opening() { let task = spawn(broken); await task; }";

    let mut vm = prepared(code);
    loop {
        match next(&mut vm) {
            RunOutcome::HostCall(ticket) => {
                vm.dispatch(&mut None, ticket, "en", NativeBudget::Exact(32))
                    .unwrap();
            }
            RunOutcome::Fault(delivery) => {
                let info = vm.vm.delivery_fault(delivery).unwrap().unwrap();
                assert_eq!(info.kind, FaultKind::Thrown);
                let heap = vm.vm.heap();
                let cause = heap
                    .fault_causes(info.id)
                    .unwrap()
                    .next(heap)
                    .unwrap()
                    .unwrap();
                let original = heap.fault_info(cause.fault.unwrap()).unwrap();
                let package = vm.vm.program().package();
                assert_eq!(
                    package.symbols[package.functions[original.location.code.function.index()]
                        .name
                        .index()],
                    "broken"
                );
                vm.discard_delivery().unwrap();
                break;
            }
            _ => {}
        }
        collect(&mut vm);
    }
    assert!(vm.fg.scheduler.callbacks().is_empty());
}
