use super::*;

#[test]
fn atomic_native_steps_quote_and_charge_once_before_publishing() {
    let mut vm = models::prepared(
        r#"fn opening() {
            game.configure(frame_rate:60);
            let portrait = layered_image([{source:"body.png", x:7}, null]);
            stage.replace(stack() { portrait; });
        }"#,
    );
    for _ in 0..64 {
        let RunOutcome::HostCall(ticket) = next(&mut vm) else {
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
            .dispatch(&mut None, ticket, "en", NativeBudget::Exact(0))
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
                vm.dispatch(&mut None, ticket, "en", NativeBudget::Exact(cost - 1))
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
        let RunOutcome::HostCall(retry) = next(&mut vm) else {
            panic!("waiting ticket disappeared");
        };
        assert_eq!(retry, ticket);
        assert_eq!(
            vm.dispatch(&mut None, retry, "en", budget).unwrap(),
            NativeDispatch::Ready { work: cost }
        );
        assert!(vm.dispatch(&mut None, ticket, "en", budget).is_err());
        if replacing {
            break;
        }
    }
    vm.sync_stage().unwrap();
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
fn host_budget_keeps_each_rotating_callback_minimum_and_cleans_cancelled_tasks() {
    let code = "fn opening() { for i in 0..4 { spawn(|| { let marker = 7; await completion(); marker }); } }";
    let mut vm = models::prepared(code);
    loop {
        match next(&mut vm) {
            RunOutcome::HostCall(ticket) => {
                vm.dispatch(&mut None, ticket, "en", NativeBudget::Exact(32))
                    .unwrap();
            }
            RunOutcome::Returned(_) => {
                vm.discard_delivery().unwrap();
                break;
            }
            outcome => panic!("{outcome:?}"),
        }
    }
    assert_eq!(vm.fg.scheduler.callbacks().len(), 4);
    let small = SliceBudget {
        instructions: 1,
        work: 0,
        allocation_bytes: 0,
        deadline_ns: None,
    };
    // Exercise task-local hints with deliberate scheduler rotation between
    // retries; production still keeps each synchronous script segment together.
    for index in 1..=4 {
        vm.fg.scheduler.select_slot(index);
        let SessionStep::Vm(RunOutcome::BudgetYield(usage)) = vm
            .run_slice(&mut None, SessionBudget::Exact(small), || 0)
            .unwrap()
        else {
            panic!("zero grant advanced");
        };
        assert!(usage.required_work > 0 || usage.required_allocation > 0);
    }
    for index in 1..=4 {
        vm.fg.scheduler.select_slot(index);
        vm.run_slice(&mut None, SessionBudget::RetryMinimum(small), || 0)
            .unwrap();
        let usage = vm.vm.stats().usage;
        assert!(
            usage.work != 0 || usage.allocation_bytes != 0,
            "callback {index} lost its minimum"
        );
        // A completed native boundary clears the grant. Resuming with zero work
        // must request a new minimum, even though this task received one before.
        let ticket = loop {
            vm.fg.scheduler.select_slot(index);
            if let SessionStep::Vm(RunOutcome::HostCall(ticket)) = vm
                .run_slice(
                    &mut None,
                    SessionBudget::RetryMinimum(SliceBudget::default()),
                    || 0,
                )
                .unwrap()
            {
                break ticket;
            }
        };
        vm.dispatch(&mut None, ticket, "en", NativeBudget::Exact(32))
            .unwrap();
        loop {
            vm.fg.scheduler.select_slot(index);
            if let SessionStep::Vm(RunOutcome::BudgetYield(usage)) = vm
                .run_slice(&mut None, SessionBudget::RetryMinimum(small), || 0)
                .unwrap()
            {
                assert_eq!(usage.work, 0);
                assert_eq!(usage.allocation_bytes, 0);
                break;
            }
        }
    }
    vm.revoke(&mut None).unwrap();
    let mut denied = false;
    for _ in 0..100_000 {
        if !vm.cleanup_pending() {
            break;
        }
        vm.cleanup_step(64, SessionBudget::RetryMinimum(small), || 0)
            .unwrap();
        denied |= vm.vm.stats().usage.required_work != 0;
    }
    assert!(
        denied,
        "cancellation did not exercise its hidden BudgetYield"
    );
    assert!(!vm.cleanup_pending());
    assert!(vm.fg.scheduler.callbacks().is_empty());
    collect(&mut vm);
    assert_eq!(vm.vm.heap().stats().roots, 0);
}
