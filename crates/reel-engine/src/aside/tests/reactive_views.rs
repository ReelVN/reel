use super::*;

use reel_ui::stage::NodeKind;

#[test]
fn nested_derived_guard_and_index_share_the_same_model_update() {
    let code = r#"
    fn opening(){
        let state=model({index:0,other:0});
        let items=["first","second","third"];
        let visible=derive(||state.index>0);
        stage.replace(column(){
            text(value:derive(||if state.other>=0 && visible.value {items[state.index-1]} else {"hidden"}));
            button("one",on_click:||{state.other+=1;state.index=1;});
            button("two",on_click:||{state.other+=1;state.index=2;});
            button("zero",on_click:||{state.other+=1;state.index=0;});
        });
        narrator("ready");
    }"#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, false);
    for (action, expected) in [
        ("one", "first"),
        ("two", "second"),
        ("one", "first"),
        ("zero", "hidden"),
        ("two", "second"),
        ("zero", "hidden"),
    ] {
        let id = stage_driver::button(&vm, action);
        vm.click(id).unwrap();
        models::drive(&mut vm, false);
        assert!(
            vm.stage()
                .nodes()
                .any(|n| n.kind == NodeKind::Text(expected.into()))
        );
    }
}

#[track_caller]
fn next_reactive_fault(vm: &mut Session) -> Option<FaultInfo> {
    for _ in 0..99_999 {
        match stage_driver::step_one_instruction(vm) {
            SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                vm.dispatch(&mut None, ticket, "en", NativeBudget::RetryMinimum(1))
                    .unwrap();
            }
            SessionStep::Vm(RunOutcome::Returned(_)) => vm.discard_delivery().unwrap(),
            SessionStep::Vm(RunOutcome::Fault(id)) => {
                return Some(vm.vm.delivery_fault(id).unwrap().unwrap());
            }
            _ => {}
        }
    }
    None
}

#[test]
fn nested_derived_fault_keeps_the_producer_source_and_releases_capture() {
    let code = r#"fn opening(){
        let state=model({index:1,other:0});
        let source=derive(||if state.index>0 {"first"} else {throw "upstream failed";});
        let consumer=derive(||if state.other>=0 {source.value} else {"hidden"});
        stage.replace(column(){text(value:consumer);
            button("fail",on_click:||{state.other+=1;state.index=0;});
        });narrator("ready");
    }"#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, false);
    let id = stage_driver::button(&vm, "fail");
    vm.click(id).unwrap();
    let fault = next_reactive_fault(&mut vm).expect("upstream fault did not finish");
    assert_eq!(fault.kind, FaultKind::Thrown);
    let span = fault.location.source.unwrap();
    assert_eq!(
        &code[span.start as usize..span.end as usize],
        "throw \"upstream failed\";"
    );
    assert!(!vm.vm.heap().reactive_evaluating());
}

#[test]
fn nested_derived_cycle_reports_the_author_read() {
    let code = r#"fn opening(){
        let state=model({cycle:false});
        let mut first=null;let mut second=null;
        first=derive(||if state.cycle {second.value} else {1});
        second=derive(||first.value);
        stage.replace(column(){text(value:derive(||f"{second.value}"));
            button("cycle",on_click:||{state.cycle=true;});
        });narrator("ready");
    }"#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, false);
    let id = stage_driver::button(&vm, "cycle");
    vm.click(id).unwrap();
    let fault = next_reactive_fault(&mut vm).expect("cycle was not diagnosed");
    assert_eq!(fault.kind, FaultKind::InvalidState);
    let span = fault.location.source.unwrap();
    assert_eq!(&code[span.start as usize..span.end as usize], "first.value");
    assert!(!vm.vm.heap().reactive_evaluating());
}

#[test]
fn derived_and_conditional_views_share_model_dependencies() {
    let code = r##"
    fn opening() {
        let data = model({left: true, a: 3, b: 9, items: [1, 2]});
        let value = derive(|| { let mut total = 0; for x in data.items { total += x; } total + if data.left { data.a } else { data.b } });
        let caption = text(value: derive(|| f"value {value.value}"));
        let page = view(|| { if data.left { text("left") } else { text("right") } });
        let control = button("update", on_click: |e| { data.left = false; data.b = 20; data.items.append(4); });
        stage.replace(column() { caption; page; control; });
        narrator("ready");
    }"##;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, true);
    assert!(
        vm.stage()
            .nodes()
            .any(|n| n.kind == NodeKind::Text("value 6".into()))
    );
    let button = vm
        .stage()
        .nodes()
        .find(|n| matches!(n.kind, NodeKind::Button { .. }))
        .unwrap()
        .id;
    assert!(vm.click(button).unwrap());
    models::drive(&mut vm, true);
    assert!(
        vm.stage()
            .nodes()
            .any(|n| n.kind == NodeKind::Text("value 27".into()))
    );
    assert!(
        vm.stage()
            .nodes()
            .any(|n| n.kind == NodeKind::Text("right".into()))
    );
}

#[test]
fn conditional_dependencies_and_rebinding_drop_old_sources() {
    let code = r##"
    fn opening() {
        let data = model({left: true, a: 2, b: 8});
        let plain = {offset: 0};
        let shown = text("result", x: derive(|| if data.left { data.a + plain.offset } else { data.b + plain.offset }));
        let target = text("target", x: bind(data.a));
        let follower = text("follower", x: derive(|| target.x + 1));
        stage.replace(column() {
            shown; target; follower;
            button("switch", on_click: |e| { data.left = false; target.x = bind(data.b); });
            button("unrelated", on_click: |e| { plain.offset = 100; data.a = 4; });
            button("related", on_click: |e| { data.b = 9; });
        });
        narrator("ready");
    }"##;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, true);
    for (label, expected, following) in [
        ("switch", 8., 9.),
        ("unrelated", 8., 9.),
        ("related", 109., 10.),
    ] {
        let button = stage_driver::button(&vm, label);
        vm.click(button).unwrap();
        models::drive(&mut vm, true);
        for (caption, value) in [("result", expected), ("follower", following)] {
            assert_eq!(
                vm.stage()
                    .nodes()
                    .find(|n| n.kind == NodeKind::Text(caption.into()))
                    .unwrap()
                    .props
                    .x,
                value
            );
        }
    }
}

#[test]
fn reading_controls_are_observable_transactional_and_gate_narrative_input() {
    let code = r#"
    let r = game.reading();
    fn dynamic(value) {value}
    fn opening() {
        if r != game.reading() || r.auto || r.paused || r.delay != 2.0 { throw "reading defaults"; }
        game.reading().set_auto(true, delay: 0.5);
        let mut errors = 0;
        try { game.reading().set_auto(false, delay: -1); } catch e { errors += 1; }
        try { game.reading().set_auto(dynamic(2)); } catch e { errors += 1; }
        try { r.auto = false; } catch e { errors += 1; }
        if errors != 3 || !r.auto || r.delay != 0.5 { throw "invalid settings changed state"; }
        stage.replace(column() {
            text(value: derive(|| if r.paused { "paused" } else { "reading" }));
            button("resume", on_click: |e| { game.reading().pause(false); game.reading().set_auto(false); });
        });
        game.reading().pause(true);
        narrator("waiting");
        if r.paused || r.auto || r.delay != 0.5 { throw "resume settings"; }
        let choices = game.choice();
        game.reading().pause(true);
        choose([{key: "ok", label: "OK"}]);
    }"#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, true);
    let id = vm.reading.view().interaction.unwrap().id();
    assert_eq!(
        vm.reading
            .handle_local_input(vm.reading.root_owner(), InputAction::Advance(id)),
        Err(crate::InputRejection::ReadingPaused)
    );
    assert!(
        !vm.reading
            .reveal_more(vm.reading.root_owner(), id, usize::MAX)
            .unwrap()
    );
    assert!(
        vm.stage()
            .nodes()
            .any(|n| n.kind == NodeKind::Text("paused".into()))
    );
    let button = vm
        .stage()
        .nodes()
        .find(|n| matches!(n.kind, NodeKind::Button { .. }))
        .unwrap()
        .id;
    vm.click(button).unwrap();
    models::drive(&mut vm, true);
    assert!(!vm.reading.reading().paused());
    for _ in 0..2 {
        vm.reading
            .handle_local_input(vm.reading.root_owner(), InputAction::Advance(id))
            .unwrap();
        models::drive(&mut vm, true);
    }
    let Some(crate::InteractionView::Choice(choice)) = vm.reading.view().interaction else {
        panic!("choice")
    };
    let option = choice.options()[0].id().clone();
    assert_eq!(
        vm.reading
            .handle_local_input(vm.reading.root_owner(), InputAction::Select(option)),
        Err(crate::InputRejection::ReadingPaused)
    );
}
