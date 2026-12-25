use super::*;

#[test]
fn atomic_native_steps_quote_and_charge_once_before_publishing() {
    let (mut session, mut vm) = models::prepared(
        r#"fn opening() {
            game.configure(frame_rate:60);
            let portrait = layered_image([{source:"body.png", x:7}, null]);
            stage.replace(stack() { portrait; });
        }"#,
        true,
    );
    for _ in 0..64 {
        let RunOutcome::HostCall(ticket) = next(&mut vm, &mut session) else {
            panic!("stage replacement not reached");
        };
        let symbol = native_symbol(&vm, ticket);
        let replacing = symbol == "reel::stage::replace";
        let fixed = match symbol {
            "reel::game::configure" => Some(4),
            "reel::stack" => Some(vm.vm.host_arguments(ticket).unwrap().len() as u32),
            "reel::layered_image" => None,
            _ => Some(1),
        };
        let before = vm.vm.heap().mutation_revision();
        let rate = vm.game_settings().frame_rate_millihertz;
        let quote = vm
            .dispatch(&mut session, ticket, "en", NativeBudget::Exact(0))
            .unwrap();
        let NativeDispatch::BudgetYield {
            work: 0,
            required_work: cost,
        } = quote
        else {
            panic!("expected non-mutating quote, got {quote:?}");
        };
        if cost > 1 {
            assert_eq!(
                vm.dispatch(&mut session, ticket, "en", NativeBudget::Exact(cost - 1))
                    .unwrap(),
                quote
            );
        }
        assert_eq!(vm.vm.heap().mutation_revision(), before);
        assert_eq!(vm.game_settings().frame_rate_millihertz, rate);
        assert!(vm.stage().root().is_none());
        let budget = if let Some(expected) = fixed {
            assert_eq!(cost, expected);
            NativeBudget::RetryMinimum(0)
        } else {
            NativeBudget::Exact(cost)
        };
        let RunOutcome::HostCall(retry) = next(&mut vm, &mut session) else {
            panic!("waiting ticket disappeared");
        };
        assert_eq!(retry, ticket);
        assert_eq!(
            vm.dispatch(&mut session, retry, "en", budget).unwrap(),
            NativeDispatch::Ready { work: cost }
        );
        assert!(vm.dispatch(&mut session, ticket, "en", budget).is_err());
        if replacing {
            break;
        }
    }
    vm.sync_stage(&session).unwrap();
    assert_eq!(vm.stage().nodes().count(), 3);
    assert_eq!(vm.game_settings().frame_rate_millihertz, Some(60_000));
}

#[test]
fn native_heap_failures_keep_their_kind_through_vm_calls() {
    for (error, expected) in [
        (
            HeapError::ConcurrentModification,
            Some(FaultKind::ConcurrentModification),
        ),
        (HeapError::WrongKind, Some(FaultKind::Type)),
        (HeapError::TypeMismatch, Some(FaultKind::Type)),
        (HeapError::RetiredHost, Some(FaultKind::InvalidState)),
        (HeapError::BindingCycle, Some(FaultKind::InvalidState)),
        (HeapError::ReadOnly, Some(FaultKind::ReadOnly)),
        (HeapError::OutOfBounds, Some(FaultKind::OutOfBounds)),
        (HeapError::WrongHeap, None),
    ] {
        assert_eq!(
            AdapterError::Heap(error.clone()).native_fault_kind(),
            expected
        );
        assert_eq!(
            AdapterError::Vm(VmError::Heap(error)).native_fault_kind(),
            expected
        );
    }
}

#[test]
fn derive_allocation_failure_reaches_script_catch() {
    let (mut session, mut vm) = models::prepared(
        r#"fn opening() {
            try {
                derive(|| [88][0]);
                return 0;
            } catch error {
                return 42;
            }
        }"#,
        false,
    );
    let RunOutcome::HostCall(ticket) = next(&mut vm, &mut session) else {
        panic!("expected derive native call");
    };
    let usage = vm.vm.heap().budget_usage();
    let pressure = usage.reserve(usage.remaining_bytes()).unwrap();
    let error = vm
        .dispatch(&mut session, ticket, "en", NativeBudget::RetryMinimum(32))
        .unwrap_err();
    assert!(matches!(
        error,
        AdapterError::Vm(VmError::Heap(HeapError::ResourceLimit { .. }))
    ));
    vm.reject_native(&session, ticket, error).unwrap();
    drop(pressure);
    let RunOutcome::Returned(delivery) = next(&mut vm, &mut session) else {
        panic!("expected the catch branch to return");
    };
    assert_eq!(vm.vm.delivery_value(delivery).unwrap().as_int(), Some(42));
}

#[test]
fn host_budget_retries_interrupted_calls_and_cleanup() {
    let small = SliceBudget {
        work: 64,
        ..Default::default()
    };
    for body in [
        "wide(42);",
        "let work = spawn(|| wide(42)); await work;",
        "stage.replace(text(derive(|| f\"{wide(42)}\")));",
    ] {
        // A wide callee needs more work than the slice even on a warm stack.
        let locals = (0..192)
            .map(|i| format!("let v{i} = n;"))
            .collect::<String>();
        let code = format!("fn wide(n) {{ {locals} v191 }} fn opening() {{ {body} }}");
        for encoded in [false, true] {
            for cancel in [false, true] {
                let (mut session, mut vm) = models::prepared(&code, encoded);
                let mut reached_call = false;
                let mut finished = false;
                for _ in 0..10_000 {
                    match vm
                        .step(&mut session, SessionBudget::RetryMinimum(small), || 0)
                        .unwrap()
                    {
                        SessionStep::Vm(RunOutcome::BudgetYield(u))
                            if !reached_call && u.required_work > small.work =>
                        {
                            reached_call = true;
                            if cancel {
                                break;
                            }
                            let SessionStep::Vm(RunOutcome::BudgetYield(rejected)) = vm
                                .step(&mut session, SessionBudget::Exact(small), || 0)
                                .unwrap()
                            else {
                                panic!("exact grant advanced")
                            };
                            assert_eq!(rejected.required_work, u.required_work);
                            assert_eq!(rejected.instructions, 0);

                            let expired = SliceBudget {
                                deadline_ns: Some(1),
                                ..small
                            };
                            let SessionStep::Vm(RunOutcome::BudgetYield(usage)) = vm
                                .step(&mut session, SessionBudget::RetryMinimum(expired), || 1)
                                .unwrap()
                            else {
                                panic!("expired grant advanced")
                            };
                            assert_eq!(usage, aside_vm::executor::SliceUsage::default());

                            let retry = SliceBudget {
                                instructions: 1,
                                ..small
                            };
                            vm.step(&mut session, SessionBudget::RetryMinimum(retry), || 0)
                                .unwrap();
                            let usage = vm.vm.stats().usage;
                            assert_eq!(usage.instructions, 1);
                            assert!(
                                usage.work > small.work && usage.work <= u.required_work,
                                "body={body} encoded={encoded} denied={u:?} retry={usage:?}"
                            );
                        }
                        SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                            vm.dispatch(&mut session, ticket, "en", NativeBudget::RetryMinimum(32))
                                .unwrap();
                        }
                        SessionStep::Vm(RunOutcome::Returned(_)) => {
                            vm.discard_delivery(&mut session).unwrap()
                        }
                        SessionStep::Vm(RunOutcome::Fault(id)) => {
                            panic!("{:?}", vm.vm.delivery_fault(id).unwrap())
                        }
                        SessionStep::Vm(RunOutcome::ResourceBlocked(error)) => panic!("{error:?}"),
                        SessionStep::Idle => {
                            finished = true;
                            break;
                        }
                        _ => {}
                    }
                }
                assert!(reached_call, "{body} encoded={encoded}");
                assert_eq!(finished, !cancel);
                vm.revoke(&mut session).unwrap();
                let cleanup = SessionBudget::RetryMinimum(SliceBudget {
                    instructions: 1,
                    work: 0,
                    allocation_bytes: 0,
                    deadline_ns: None,
                });
                let mut denied = false;
                for _ in 0..10_000 {
                    if !vm.cleanup_pending() {
                        break;
                    }
                    vm.cleanup_step(&mut session, 64, cleanup, || 0).unwrap();
                    denied |= vm.vm.stats().usage.required_work != 0;
                }
                if cancel {
                    assert!(denied, "cleanup must retry its own work minimum");
                }
                assert!(!vm.cleanup_pending());
                collect(&mut vm);
                assert_eq!(vm.vm.heap().stats().roots, 0);
            }
        }
    }
}

#[test]
fn host_budget_keeps_each_rotating_callback_minimum_and_cleans_cancelled_tasks() {
    let code = "fn opening() { for i in 0..4 { spawn(|| { let marker = 7; await completion(); marker }); } }";
    let (mut session, mut vm) = models::prepared(code, false);
    loop {
        match next(&mut vm, &mut session) {
            RunOutcome::HostCall(ticket) => {
                vm.dispatch(&mut session, ticket, "en", NativeBudget::Exact(32))
                    .unwrap();
            }
            RunOutcome::Returned(_) => {
                vm.discard_delivery(&mut session).unwrap();
                break;
            }
            outcome => panic!("{outcome:?}"),
        }
    }
    assert_eq!(vm.scheduler.callbacks().len(), 4);
    let small = SliceBudget {
        instructions: 1,
        work: 0,
        allocation_bytes: 0,
        deadline_ns: None,
    };
    // Exercise task-local hints with deliberate scheduler rotation between
    // retries; production still keeps each synchronous script segment together.
    for index in 1..=4 {
        vm.scheduler.select_slot(index);
        let SessionStep::Vm(RunOutcome::BudgetYield(usage)) = vm
            .step(&mut session, SessionBudget::Exact(small), || 0)
            .unwrap()
        else {
            panic!("zero grant advanced");
        };
        assert!(usage.required_work > 0 || usage.required_allocation > 0);
    }
    for index in 1..=4 {
        vm.scheduler.select_slot(index);
        vm.step(&mut session, SessionBudget::RetryMinimum(small), || 0)
            .unwrap();
        let usage = vm.vm.stats().usage;
        assert!(
            usage.work != 0 || usage.allocation_bytes != 0,
            "callback {index} lost its minimum"
        );
        // A completed native boundary clears the grant. Resuming with zero work
        // must request a new minimum, even though this task received one before.
        let ticket = loop {
            vm.scheduler.select_slot(index);
            if let SessionStep::Vm(RunOutcome::HostCall(ticket)) = vm
                .step(
                    &mut session,
                    SessionBudget::RetryMinimum(SliceBudget::default()),
                    || 0,
                )
                .unwrap()
            {
                break ticket;
            }
        };
        vm.dispatch(&mut session, ticket, "en", NativeBudget::Exact(32))
            .unwrap();
        loop {
            vm.scheduler.select_slot(index);
            if let SessionStep::Vm(RunOutcome::BudgetYield(usage)) = vm
                .step(&mut session, SessionBudget::RetryMinimum(small), || 0)
                .unwrap()
            {
                assert_eq!(usage.work, 0);
                assert_eq!(usage.allocation_bytes, 0);
                break;
            }
        }
    }
    vm.revoke(&mut session).unwrap();
    let mut denied = false;
    for _ in 0..100_000 {
        if !vm.cleanup_pending() {
            break;
        }
        vm.cleanup_step(&mut session, 64, SessionBudget::RetryMinimum(small), || 0)
            .unwrap();
        denied |= vm.vm.stats().usage.required_work != 0;
    }
    assert!(
        denied,
        "cancellation did not exercise its hidden BudgetYield"
    );
    assert!(!vm.cleanup_pending());
    assert!(vm.scheduler.callbacks().is_empty());
    collect(&mut vm);
    assert_eq!(vm.vm.heap().stats().roots, 0);
}
