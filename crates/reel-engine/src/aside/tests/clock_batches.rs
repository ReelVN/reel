use super::*;

fn one_step(vm: &mut Session) {
    let budget = SessionBudget::Exact(instructions(3));
    match vm.run_slice(&mut None, budget, || 0).unwrap() {
        SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
            vm.dispatch(&mut None, ticket, "en", NativeBudget::RetryMinimum(1))
                .unwrap();
        }
        SessionStep::Vm(RunOutcome::Returned(_)) => vm.discard_delivery().unwrap(),
        SessionStep::Vm(RunOutcome::Fault(id)) => panic!(
            "source fault: {:?}, value: {:?}",
            vm.vm.delivery_fault(id).unwrap(),
            text::read_string(vm.vm.heap(), vm.vm.delivery_value(id).unwrap())
        ),
        SessionStep::Vm(RunOutcome::ResourceBlocked(error)) => panic!("{error:?}"),
        _ => {}
    }
}

fn position(vm: &Session) -> f64 {
    let mut nodes = vm.stage().nodes().filter(|node| {
        matches!(&node.kind, reel_ui::stage::NodeKind::Text(text) if text.as_ref() == "sample")
    });
    let first = nodes.next().unwrap();
    assert_eq!(first.props.y, first.props.x * 2.);
    for node in nodes {
        assert_eq!(node.props.x, first.props.x, "one published time batch");
        assert_eq!(node.props.y, first.props.x * 2.);
    }
    first.props.x
}

#[test]
fn continuous_reveal_settles_sliced_derivations_before_the_line_finishes() {
    let source = format!(
        r#"fn sample(body) {{
        let before = body.reveal;
        let mut i = 0;
        while i < 8 {{ i += 1; }}
        if before != game.dialogue().reveal {{ throw "reveal changed inside a derived batch"; }}
        before
    }}
    fn opening() {{
        let body = game.dialogue();
        let root = stack();
        for i in 0..6 {{
            root.add(text("sample",
                x: derive(|| sample(body)), y: derive(|| sample(body) * 2)));
        }}
        stage.replace(root);
        narrator("{}");
        narrator("finished");
    }}"#,
        "a".repeat(4000)
    );

    let mut vm = models::prepared(&source);
    models::drive(&mut vm, false);
    let id = vm.reading.view().interaction.unwrap().id();
    let mut last = position(&vm);
    let mut publications = 0;
    for tick in 1..=2000 {
        vm.reading
            .advance_reveal(
                vm.reading.root_owner(),
                id,
                std::time::Duration::from_millis(1),
                1000.,
            )
            .unwrap();
        vm.advance_time(f64::from(tick) / 1000., 1).unwrap();
        one_step(&mut vm);
        let current = position(&vm);
        if current != last {
            assert!(current > last);
            publications += 1;
            last = current;
        }
    }
    assert!(
        publications >= 2,
        "reveal must publish while its source is still changing"
    );
    vm.reading
        .handle_local_input(vm.reading.root_owner(), InputAction::Advance(id))
        .unwrap();
    models::drive(&mut vm, false);
    assert_eq!(
        position(&vm),
        4000.,
        "the complete line must become visible"
    );
    vm.reading
        .handle_local_input(vm.reading.root_owner(), InputAction::Advance(id))
        .unwrap();
    models::drive(&mut vm, false);
    assert!(matches!(vm.reading.view().interaction,
            Some(crate::InteractionView::Dialogue(dialogue)) if dialogue.text() == "finished"));
}

#[test]
fn revoking_a_session_clears_narrative_and_scope_state() {
    let source = r#"fn opening() {
        let current = game.reading();
        narrator("hello");
    }"#;
    let mut vm = models::prepared(source);
    models::drive(&mut vm, false);
    assert!(vm.fg.narratives.current.is_some());
    assert!(vm.display_page().is_some());

    vm.revoke(&mut None).unwrap();
    assert!(vm.fg.narratives.current.is_none());
    assert!(vm.display_page().is_none());
    vm.sync_reading().unwrap();
    while vm.cleanup_pending() {
        vm.cleanup_step(1, SessionBudget::RetryMinimum(SliceBudget::default()), || 0)
            .unwrap();
    }
    assert_eq!(vm.vm.heap().stats().roots, 0);
}
