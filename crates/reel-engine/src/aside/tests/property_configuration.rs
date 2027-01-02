use super::*;
use aside_vm::PropertyId;

#[test]
fn with_exact_zero_and_budgeted_retries_evaluates_arguments_once() {
    let code = r#"fn opening() {
        let state=model({value:1,calls:0});
        let node=text("source",x:bind(state.value));
        let followers=[];
        for index in 0..40 {followers.append(text("follower",x:bind(state.value)));}
        let evaluate=|| {state.calls+=1; 9};
        node.with(x:evaluate(),y:4);
        if state.calls!=1 || state.value!=9 || node.x!=9 || node.y!=4 {throw "argument replay or partial result";}
        for follower in followers {if follower.x!=9 {throw "follower missing";}}
        true
    }"#;

    let mut vm = models::prepared(code);
    let mut zero = false;
    let mut resumed = false;
    for _ in 0..100_000 {
        match next(&mut vm) {
            RunOutcome::HostCall(ticket) => {
                if !native_symbol(&vm, ticket).ends_with("::with") {
                    vm.dispatch(&mut None, ticket, "en", NativeBudget::RetryMinimum(128))
                        .unwrap();
                    continue;
                }
                if !zero {
                    let before = vm.vm.heap().stats();
                    assert!(matches!(
                        vm.dispatch(&mut None, ticket, "en", NativeBudget::Exact(0))
                            .unwrap(),
                        NativeDispatch::BudgetYield {
                            work: 0,
                            required_work: 32
                        }
                    ));
                    let after = vm.vm.heap().stats();
                    assert_eq!(before.charged_bytes, after.charged_bytes);
                    assert_eq!(before.chunk_allocations, after.chunk_allocations);
                    zero = true;
                } else {
                    let result = vm
                        .dispatch(&mut None, ticket, "en", NativeBudget::RetryMinimum(1))
                        .unwrap();
                    resumed |= matches!(
                        result, NativeDispatch::BudgetYield { work, .. } if work > 32
                    );
                }
            }
            RunOutcome::Returned(id) => {
                assert_eq!(vm.vm.delivery_value(id).unwrap().as_bool(), Some(true));
                assert!(zero && resumed);
                break;
            }
            RunOutcome::Fault(id) => panic!(
                "configuration retry fault: {:?}; value {:?}",
                vm.vm.delivery_fault(id).unwrap(),
                text::read_string(vm.vm.heap(), vm.vm.delivery_value(id).unwrap())
            ),
            other => panic!("unexpected {other:?}"),
        }
    }
}

#[test]
fn with_validation_fault_uses_the_original_call_location() {
    let code = "fn opening() {let node=text(\"invalid\"); node.with(opacity:2);}";

    let mut vm = models::prepared(code);
    loop {
        match next(&mut vm) {
            RunOutcome::HostCall(ticket) => {
                vm.dispatch(&mut None, ticket, "en", NativeBudget::RetryMinimum(1))
                    .unwrap();
            }
            RunOutcome::Fault(id) => {
                let fault = vm.vm.delivery_fault(id).unwrap().unwrap();
                assert_eq!(fault.kind, FaultKind::Type);
                let span = fault.location.source.unwrap();
                assert_eq!(
                    &code[span.start as usize..span.end as usize],
                    "node.with(opacity:2)"
                );
                break;
            }
            other => panic!("expected configuration validation fault: {other:?}"),
        }
    }
}

#[test]
fn real_with_updates_report_vm_native_and_storage_cost_against_assignments() {
    for followers in [0, 100, 1000] {
        for chained in [false, true] {
            let update = if chained {
                "node.with(x:index,y:index,opacity:0.5);"
            } else {
                "node.x=index;node.y=index;node.opacity=0.5;"
            };
            let code = format!(
                r#"fn opening() {{
                let node=text("source");
                let followers=[];
                for index in 0..{followers} {{followers.append(text("follower",x:bind(node.x)));}}
                for index in 0..21 {{{update}}}
                if node.x!=20 || node.y!=20 || node.opacity!=0.5 {{throw "configuration result";}}
                for follower in followers {{if follower.x!=20 {{throw "follower result";}}}}
                true
            }}"#
            );
            let mut vm = models::prepared(&code);
            let mut vm_work = 0;
            let mut native_work = 0;
            let mut configure_dispatches = 0;
            let mut first_configuration = None;
            let mut last_configuration = None;
            let mut finished = false;
            let started = std::time::Instant::now();
            let budget = SessionBudget::RetryMinimum(instructions(1024));
            for _ in 0..100_000 {
                let outcome = vm.run_slice(&mut None, budget, || 0).unwrap();
                if let SessionStep::Vm(_) = outcome {
                    vm_work += vm.vm.stats().usage.work;
                }
                match outcome {
                    SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                        let configuration = native_symbol(&vm, ticket).ends_with("::with");
                        let before = vm.vm.heap().stats();
                        let result = vm
                            .dispatch(&mut None, ticket, "en", NativeBudget::RetryMinimum(4096))
                            .unwrap();
                        if configuration {
                            configure_dispatches += 1;
                            native_work += u64::from(match result {
                                NativeDispatch::Ready { work }
                                | NativeDispatch::BudgetYield { work, .. } => work,
                                other => panic!("{other:?}"),
                            });
                            if matches!(result, NativeDispatch::Ready { .. }) {
                                let stats = vm.vm.heap().stats();
                                if followers == 0 && configure_dispatches > 1 {
                                    assert_eq!(stats.payload_bytes, before.payload_bytes);
                                    assert_eq!(stats.external_bytes, before.external_bytes);
                                }
                                // The first two method lookups finish the lazily built field index.
                                if configure_dispatches >= 2 {
                                    first_configuration.get_or_insert(stats);
                                }
                                last_configuration = Some(stats);
                            }
                        }
                    }
                    SessionStep::Vm(RunOutcome::Returned(id)) => {
                        assert_eq!(vm.vm.delivery_value(id).unwrap().as_bool(), Some(true));
                        finished = true;
                        break;
                    }
                    SessionStep::Vm(RunOutcome::Fault(id)) => panic!(
                        "cost fixture fault: {:?}",
                        vm.vm.delivery_fault(id).unwrap()
                    ),
                    _ => {}
                }
            }
            assert!(finished);
            let elapsed = started.elapsed();
            let growth = first_configuration
                .zip(last_configuration)
                .map(|(first, last)| {
                    (
                        last.charged_bytes - first.charged_bytes,
                        last.chunk_allocations - first.chunk_allocations,
                    )
                });
            if chained && followers == 0 {
                let first = first_configuration.unwrap();
                let last = last_configuration.unwrap();
                assert_eq!(last.payload_bytes, first.payload_bytes);
                assert_eq!(last.external_bytes, first.external_bytes);
                assert_eq!(last.chunk_allocations, first.chunk_allocations);
                // Existing bound-method objects may cross an object-slot capacity boundary.
                // Configuration itself retains no new payload or external storage.
                assert_eq!(
                    last.charged_bytes - first.charged_bytes,
                    last.reserved_bytes - first.reserved_bytes
                );
                assert_eq!(configure_dispatches, 21);
            }
            eprintln!(
                "real DSL updates: with={chained} followers={followers} updates=21 vm_work={vm_work} native_work={native_work} configure_dispatches={configure_dispatches} storage_growth={growth:?} elapsed={elapsed:?}"
            );
        }
    }
}

#[test]
fn with_revalidates_an_initially_empty_actions_dict_before_atomic_commit() {
    let code = r#"fn opening() {
        let actions={};
        let pad=input();
        let mut caught=false;
        try {pad.with(actions:actions);} catch error {caught=true;}
        if !caught || pad.actions!=null {throw "changed actions passed old validation";}
        true
    }"#;

    let mut vm = models::prepared(code);
    let mut injected = false;
    let mut finished = false;
    for _ in 0..100_000 {
        match next(&mut vm) {
            RunOutcome::HostCall(ticket) => {
                if native_symbol(&vm, ticket).ends_with("::with") && !injected {
                    let args = vm.vm.host_arguments(ticket).unwrap();
                    let receiver = args[0];
                    let actions = args[1];
                    if let Some(plan) = vm.vm.host_continuation(ticket).unwrap().first().copied() {
                        let writes = [(
                            PropertyId {
                                host: receiver,
                                field: 0,
                            },
                            actions,
                        )];
                        // Prepare through the public two-phase protocol so
                        // the mutation occurs before commit regardless of
                        // whether both phases fit one native work grant.
                        let progress = vm
                            .vm
                            .heap_mut()
                            .step_property_batch(
                                aside_vm::PropertyBatch::from_value(plan),
                                &writes,
                                4096,
                            )
                            .unwrap();
                        if matches!(progress, aside_vm::PropertyBatchProgress::Prepared { .. }) {
                            let key = vm.vm.heap_mut().alloc_string("bad").unwrap();
                            vm.vm
                                .heap_mut()
                                .dict_store(actions, 0, key, Value::int(1))
                                .unwrap();
                            injected = true;
                        }
                    }
                }
                vm.dispatch(&mut None, ticket, "en", NativeBudget::RetryMinimum(1))
                    .unwrap();
            }
            RunOutcome::Returned(id) => {
                assert_eq!(vm.vm.delivery_value(id).unwrap().as_bool(), Some(true));
                finished = true;
                break;
            }
            RunOutcome::Fault(id) => panic!(
                "empty actions fault: {:?}; value {:?}",
                vm.vm.delivery_fault(id).unwrap(),
                text::read_string(vm.vm.heap(), vm.vm.delivery_value(id).unwrap())
            ),
            other => panic!("unexpected {other:?}"),
        }
    }
    assert!(injected && finished);
}

#[test]
fn property_writes_preserve_specific_runtime_input_messages() {
    let cases = [
        (
            r#"fn apply(v: any) { let n = text("a"); n.opacity = v; } fn opening() { apply(1.5) }"#,
            "opacity must be between zero and one",
        ),
        (
            r#"fn apply(v: any) { let n = text("a"); n.writing_mode = v; } fn opening() { apply("horizontal-tb") }"#,
            "writing_mode must be horizontal_tb, vertical_rl or vertical_lr",
        ),
        (
            r##"fn apply(v: any) { let n = text("a"); n.color = v; } fn opening() { apply("#fff") }"##,
            "color requires #rrggbb or #rrggbbaa",
        ),
        (
            r#"fn apply(v: any) { let n = popup(); n.placement = v; } fn opening() { apply("bottom-start") }"#,
            "placement must be a valid snake_case popup placement",
        ),
        (
            r#"fn apply(v: any) { let n = grid(); n.columns = v; } fn opening() { apply(0) }"#,
            "columns must be an integer from 1 to 10000",
        ),
        (
            r#"fn apply(v: any) { let n = scroll(); n.overscroll = v; } fn opening() { apply("rubber") }"#,
            "overscroll must be clamp or bounce",
        ),
        (
            r#"fn apply(v: any) { let n = image("a.png"); n.slice = v; } fn opening() { apply([1, 2, 3, 4]) }"#,
            "slice needs null, nonnegative number, or 4-tuple",
        ),
        (
            r#"fn apply(v: any) { let n = image("a.png"); n.brightness = v; } fn opening() { apply([1, 1, 1]) }"#,
            "color adjustment needs a number or (r, g, b) tuple",
        ),
    ];
    for (code, expected) in cases {
        let mut vm = models::prepared(code);
        loop {
            match next(&mut vm) {
                RunOutcome::HostCall(ticket) => {
                    vm.dispatch(&mut None, ticket, "en", NativeBudget::RetryMinimum(1))
                        .unwrap();
                }
                RunOutcome::Fault(id) => {
                    let fault = vm.vm.delivery_value(id).unwrap();
                    let info = vm.vm.heap().core_error_info(fault).unwrap();
                    let message = text::read_string(vm.vm.heap(), info.details).unwrap();
                    assert!(
                        message.contains(expected),
                        "expected {expected:?} in {message:?} for {code}"
                    );
                    break;
                }
                other => panic!("expected fault with error details for {code}, got {other:?}"),
            }
        }
    }
}
