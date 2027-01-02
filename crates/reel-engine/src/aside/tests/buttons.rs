use super::{stage_driver::button, *};
use reel_ui::stage::NodeKind;
mod callback_cost;

#[test]
fn named_action_handler_replacement_cancels_old_generation_and_freezes_nested_data() {
    use reel_ui::{input::ActionPhase, stage::NodeAction};
    let code = r#"fn opening() {
        let result = text("result");
        let record = {bindings: ["KeyD"], on_press: || { result.x += 1; },
            on_release: || { throw "stale release activated"; },
            on_cancel: |e| {
                if e.phase != "cancelled" || e.value != 0 || e.target.value("hold") != 0 {
                    throw "old generation was not cancelled";
                }
                result.y += 10;
            }};
        let pad = input(actions: {hold: record});
        stage.replace(stack { pad; result;
            button("mutate", on_click: || {
                record.bindings[0] = "KeyJ";
                record.on_cancel = || { throw "nested handler edit leaked"; };
                pad.x += 1;
            });
            button("replace", on_click: || {
                let next = {hold: {bindings: ["KeyD"],
                    on_release: || { throw "replacement installed before synchronization"; },
                    on_cancel: || { throw "new handler received old cancel"; }}};
                pad.actions = next;
                next.hold.on_release = || {result.x += 100;};
                if pad.value("hold") != 0 { throw "replacement retained old hold"; }
            });
        });
    }"#;

    for terminal in [ActionPhase::Cancelled, ActionPhase::Released] {
        for project in [false, true] {
            let mut vm = models::prepared(code);
            pump(&mut vm);
            let node = vm
                .stage()
                .nodes()
                .find(|n| matches!(n.kind, NodeKind::Input { .. }))
                .unwrap();
            let NodeKind::Input { bindings, .. } = &node.kind else {
                unreachable!()
            };
            let mut event = NodeAction {
                node: node.id,
                action: "hold".into(),
                value: 1.,
                phase: ActionPhase::Pressed,
                bindings: bindings.clone(),
            };
            assert!(vm.input_action(&event).unwrap());
            pump(&mut vm);
            assert_eq!(text_x(&vm, "result"), 1.);
            assert!(vm.click(button(&vm, "mutate")).unwrap());
            pump(&mut vm);
            let NodeKind::Input { bindings, .. } = &vm.stage().node(event.node).unwrap().kind
            else {
                unreachable!()
            };
            assert_eq!(
                *bindings, event.bindings,
                "nested mutation does not rebuild a generation"
            );
            assert!(vm.click(button(&vm, "replace")).unwrap());
            drive(&mut vm, project);
            collect(&mut vm);
            event.phase = terminal;
            event.value = 0.;
            assert!(vm.input_action(&event).unwrap());
            pump(&mut vm);
            let output = vm
                .stage()
                .nodes()
                .find(|n| n.kind == NodeKind::Text("result".into()))
                .unwrap();
            assert_eq!((output.props.x, output.props.y), (1., 10.));
            assert!(
                !vm.input_action(&event).unwrap(),
                "old generation terminates exactly once"
            );
            let NodeKind::Input { bindings, .. } = &vm.stage().node(event.node).unwrap().kind
            else {
                unreachable!()
            };
            assert_ne!(
                *bindings, event.bindings,
                "handler-only replacement cancels physical holds too"
            );
            assert_eq!(
                bindings.iter().next().unwrap().bindings,
                event.bindings.iter().next().unwrap().bindings
            );
            event.bindings = bindings.clone();
            event.phase = ActionPhase::Pressed;
            event.value = 1.;
            assert!(!vm.input_action(&event).unwrap());
            event.phase = ActionPhase::Released;
            event.value = 0.;
            assert!(vm.input_action(&event).unwrap());
            pump(&mut vm);
            assert_eq!(text_x(&vm, "result"), 101.);
        }
    }
}

fn pump(vm: &mut Session) {
    drive(vm, true);
}
fn drive(vm: &mut Session, project: bool) {
    let budget = SessionBudget::Exact(instructions(7));
    for _ in 0..50_000 {
        match vm.run_slice(&mut None, budget, || 0).unwrap() {
            SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                dispatch_or_reject(vm, ticket, 8);
            }
            SessionStep::Vm(RunOutcome::Returned(_)) => vm.discard_delivery().unwrap(),
            SessionStep::Vm(RunOutcome::Fault(id)) => {
                panic!("button fault: {:?}", vm.vm.delivery_fault(id).unwrap())
            }
            SessionStep::Vm(RunOutcome::ResourceBlocked(error)) => {
                panic!("button resource: {error:?}")
            }
            SessionStep::Idle | SessionStep::Vm(RunOutcome::Waiting(_))
                if !vm.has_runnable_tasks() && !vm.activities_pending() =>
            {
                if project {
                    vm.sync_stage().unwrap();
                }
                return;
            }
            _ => {}
        }
    }
    panic!("button tasks did not suspend");
}
fn text_x(vm: &Session, name: &str) -> f64 {
    vm.stage()
        .nodes()
        .find(|node| node.kind == NodeKind::Text(name.into()))
        .unwrap()
        .props
        .x
}

#[test]
fn modal_click_validation_reads_script_writes_before_projection() {
    let mut vm = setup(
        r#"fn opening() {
        let count = text("count");
        let panel = column(modal: true, visible: false);
        panel.add(button("close", on_click: |event| { panel.visible = false; }));
        stage.replace(stack() {
            button("open", on_click: |event| { panel.visible = true; });
            button("blocked", on_click: |event| { count.x += 1; });
            count;
            panel;
        });
    }"#,
        Context::Ordinary,
    );
    pump(&mut vm);
    let open = button(&vm, "open");
    let blocked = button(&vm, "blocked");
    let close = button(&vm, "close");
    let panel = vm.stage().nodes().find(|node| node.props.modal).unwrap().id;
    assert!(vm.click(open).unwrap());
    drive(&mut vm, false);
    assert!(
        !vm.stage().node(panel).unwrap().props.visible,
        "projection still describes the old frame"
    );
    let before = vm.vm.heap().stats();
    assert!(!vm.click(blocked).unwrap());
    assert_eq!(
        before.chunk_allocations,
        vm.vm.heap().stats().chunk_allocations
    );
    assert!(vm.fg.scheduler.callbacks().is_empty());
    assert!(vm.click(close).unwrap());
    drive(&mut vm, false);
    assert!(vm.click(blocked).unwrap());
    pump(&mut vm);
    assert_eq!(text_x(&vm, "count"), 1.);
}

#[test]
fn retiring_a_future_target_wakes_waiters_of_paused_compositions_without_clock_ticks() {
    let mut vm = setup(
        r#"fn opening() {
        let count = text("count");
        let future = text("future");
        let motion = sequence(tween(count, y: 10), tween(future, y: 20)).run();
        motion.pause();
        stage.replace(column() { count; future;
            button("wait", on_click: |event| {
                try { await motion; } catch error { count.x += 1; }
            });
            button("retire", on_click: |event| { future.remove(); });
        });
        narrator("waiting");
    }"#,
        Context::Ordinary,
    );
    pump(&mut vm);
    assert!(!vm.activities_need_time());
    let waiter = button(&vm, "wait");
    vm.click(waiter).unwrap();
    pump(&mut vm);
    assert_eq!(vm.fg.scheduler.callbacks().len(), 1);
    let retire = button(&vm, "retire");
    vm.click(retire).unwrap();
    pump(&mut vm);
    collect(&mut vm);
    assert_eq!(text_x(&vm, "count"), 1.);
    assert!(vm.fg.scheduler.callbacks().is_empty());
    assert!(!vm.fg.activities.has_active());
}

#[test]
fn event_callbacks_adapt_zero_parameters_bound_receivers_defaults_and_rest() {
    let code = r#"class Controller {
        let output;
        fn init(self, output) { self.output = output; }
        fn zero(self) { self.output.x += 10; }
        fn event(self, event) {
            if !event.target.enabled { throw "bound event"; }
            self.output.x += 100;
        }
    }
    fn opening() {
        let output = text("result");
        let controller = Controller(output);
        let removed = text("removed");
        fn zero() { output.x += 1; }
        fn optional(event = null) {
            if event == null || !event.target.enabled { throw "optional event"; }
            output.x += 1000;
        }
        fn rest(...events) {
            if events.len() != 1 || !events[0].target.enabled { throw "rest event"; }
            output.x += 10000;
        }
        let mut strict = false;
        let dynamic = {call: zero};
        try { dynamic.call(null); } catch error { strict = true; }
        if !strict { throw "ordinary calls must reject excess arguments"; }
        stage.replace(column() {
            output; removed;
            button("zero", on_click: zero);
            button("bound zero", on_click: controller.zero);
            button("bound event", on_click: controller.event);
            button("optional", on_click: optional);
            button("rest", on_click: rest);
            button("native zero", on_click: removed.remove);
            button("waiting", on_click: || {
                await delay(10).run();
                output.y = 1;
            });
        });
        narrator("callbacks");
    }"#;

    let mut vm = models::prepared(code);
    pump(&mut vm);
    for label in [
        "zero",
        "bound zero",
        "bound event",
        "optional",
        "rest",
        "native zero",
    ] {
        let id = button(&vm, label);
        vm.click(id).unwrap();
        pump(&mut vm);
    }
    assert_eq!(text_x(&vm, "result"), 11111.);
    assert!(
        vm.stage()
            .nodes()
            .all(|n| n.kind != NodeKind::Text("removed".into()))
    );
    let waiting = button(&vm, "waiting");
    vm.click(waiting).unwrap();
    pump(&mut vm);
    assert_eq!(
        vm.activities_poll_after(),
        Some(std::time::Duration::from_secs(10))
    );
    super::activities::advance_clock(&mut vm, 10., 1);
    pump(&mut vm);
    let output = vm
        .stage()
        .nodes()
        .find(|n| n.kind == NodeKind::Text("result".into()))
        .unwrap();
    assert_eq!(output.props.y, 1.);
    assert_eq!(vm.activities_poll_after(), None);
}
