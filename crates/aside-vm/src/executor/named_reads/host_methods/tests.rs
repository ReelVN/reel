//! Exercise host method lookup, admission, and retained bindings.
use super::*;
use crate::snapshot::{SnapshotBudget, SnapshotRegistry};

const OWNER: RootOwner = RootOwner(121);

fn load(encoded: bool, call: bool) -> (Vm, TaskId, Value, Value, RuntimeSupport) {
    load_reads(encoded, call, 1)
}

fn load_reads(
    encoded: bool,
    call: bool,
    reads: usize,
) -> (Vm, TaskId, Value, Value, RuntimeSupport) {
    let mut p = fixtures::helper_native();
    p.signatures[0].parameters[0].ty = TypeId(0);
    p.signatures[0].return_type = TypeId(0);
    p.signatures[1].return_type = TypeId(0);
    let symbol = SymbolId(p.symbols.len() as u32);
    p.symbols.push("sample".into());
    let f = &mut p.functions[0];
    f.register_count = 3;
    f.bindings.clear();
    f.source_map.clear();
    f.descriptors.clear();
    f.code = vec![Instruction::new(Opcode::MemberGet, 1, 0, symbol.0); reads];
    if call {
        f.code.push(Instruction::new(Opcode::Call, 2, 0, 0));
        f.descriptors.push(Descriptor::Call(CallDesc {
            target: CallTarget::Register(Reg(1)),
            arguments: Arguments::Window(RegWindow {
                start: Reg(2),
                len: 0,
            }),
            names: Vec::new(),
            contract: None,
        }));
    }
    f.code.push(Instruction::new(
        Opcode::Return,
        if call { 2 } else { 1 },
        0,
        0,
    ));
    let native = &mut p.functions[1];
    native.kind = FunctionKind::Native(NativeId(0));
    native.name = p.natives[0].symbol;
    native.register_count = 0;
    native.bindings.clear();
    native.descriptors.clear();
    native.source_map.clear();
    native.code.clear();
    let program = verify(p, Limits::default()).unwrap();
    let program = if encoded {
        VerifiedProgram::decode(
            program.encode(Limits::default()).unwrap().as_bytes(),
            Limits::default(),
        )
        .unwrap()
    } else {
        program
    };
    let mut support = review_tests::echo_registry();
    support.natives[0].signature.parameters[0].ty = TypeId(0);
    support.natives[0].signature.return_type = TypeId(0);
    support.host_types.push(crate::HostTypeSupport {
        await_adapter: None,
        call: None,
        name: "test::Curve".into(),
        version: 1,
        bases: Vec::new(),
        methods: vec![crate::HostMethodSupport {
            name: "sample".into(),
            native: "host::echo".into(),
            abi_version: 1,
        }],
    });
    let mut vm = Vm::load(
        program,
        support.clone(),
        VmLimits::default(),
        SessionEpoch(121),
    )
    .unwrap();
    let fields = vm.heap.alloc_table().unwrap();
    let host = vm.heap.alloc_host(fields, &[], None).unwrap();
    let ty = vm.heap.host_type("test::Curve").unwrap();
    vm.heap.set_host_type(host, ty).unwrap();
    let task = start(&mut vm, host);
    (vm, task, host, fields, support)
}

fn start(vm: &mut Vm, host: Value) -> TaskId {
    let task = vm
        .start(FunctionId(0), &[], OWNER, Context::Ordinary)
        .unwrap();
    let Frame::Script(mut frame) = *vm.active.frames.data.last().unwrap() else {
        unreachable!()
    };
    frame.phase = ScriptPhase::Body;
    vm.put(frame.regs, 0, host).unwrap();
    vm.publish_script_frame(vm.active.frames.data.len() - 1, &frame);
    task
}

fn finish(vm: &mut Vm, task: TaskId, work: u64, deadline: bool) -> DeliveryId {
    let mut budget = SliceBudget {
        instructions: 1,
        work,
        allocation_bytes: 0,
        deadline_ns: deadline.then_some(1),
    };
    for _ in 0..10000 {
        let mut clocks = 0;
        let result = vm
            .run_slice(task, budget, || {
                clocks += 1;
                u64::from(clocks > 1)
            })
            .unwrap();
        assert!(vm.last_usage.instructions <= budget.instructions);
        assert!(vm.last_usage.work <= budget.work);
        assert!(vm.last_usage.allocation_bytes <= budget.allocation_bytes);
        assert_eq!(clocks != 0, deadline);
        match result {
            RunOutcome::BudgetYield(usage) => {
                budget.work = work.max(usage.required_work);
                budget.allocation_bytes = usage.required_allocation;
                review_tests::gc(vm);
            }
            RunOutcome::HostCall(ticket) => {
                assert_eq!(vm.host_arguments(ticket).unwrap().len(), 1);
                assert_eq!(
                    vm.heap
                        .info(vm.host_arguments(ticket).unwrap()[0])
                        .unwrap()
                        .kind,
                    ObjectKind::Host
                );
                vm.respond(ticket, HostResponse::Ready(Value::int(42)))
                    .unwrap();
            }
            RunOutcome::Returned(delivery) | RunOutcome::Fault(delivery) => return delivery,
            other => panic!("host method: {other:?}"),
        }
    }
    panic!("host method did not finish");
}

#[test]
fn empty_hosts_keep_work_clock_native_binding_and_small_budget_results() {
    for encoded in [false, true] {
        for work in [1, 2, 3, 7, 31, 64, 1024] {
            for deadline in [false, true] {
                let (mut vm, task, _, _, _) = load(encoded, true);
                let before = vm.stats().native_entries;
                let result = finish(&mut vm, task, work, deadline);
                assert!(vm.delivery_fault(result).unwrap().is_none());
                assert_eq!(vm.delivery_value(result).unwrap().as_int(), Some(42));
                assert_eq!(vm.stats().native_entries - before, 1);
            }
        }
    }
}

#[test]
fn method_values_keep_weak_identity_own_field_priority_and_retired_receiver_rules() {
    let (mut vm, task, host, fields, _) = load(true, false);
    let first = finish(&mut vm, task, 1024, false);
    let value = vm.delivery_value(first).unwrap();
    assert_eq!(vm.closure_function(value).unwrap(), FunctionId(1));
    assert!(
        vm.callable_receiver(value)
            .unwrap()
            .unwrap()
            .same_bits(host)
    );
    let second_task = start(&mut vm, host);
    let second = finish(&mut vm, second_task, 1024, false);
    assert!(vm.delivery_value(second).unwrap().same_bits(value));
    let key = vm.heap.alloc_string("sample").unwrap();
    vm.heap.table_store(fields, 0, key, Value::int(7)).unwrap();
    let shadowed_task = start(&mut vm, host);
    let shadowed = finish(&mut vm, shadowed_task, 1024, false);
    assert_eq!(vm.delivery_value(shadowed).unwrap().as_int(), Some(7));
    vm.heap.retire_host(host).unwrap();
    let retired_task = start(&mut vm, host);
    let retired = finish(&mut vm, retired_task, 1024, false);
    assert!(vm.delivery_value(retired).unwrap().same_bits(value));
}

#[test]
fn member_binding_precedes_later_mutation_and_restores_before_call() {
    let (mut vm, task, host, fields, support) = load(true, true);
    loop {
        let outcome = vm
            .run_slice(
                task,
                SliceBudget {
                    instructions: 1,
                    ..Default::default()
                },
                || 0,
            )
            .unwrap();
        assert!(matches!(outcome, RunOutcome::BudgetYield(_)));
        if matches!(vm.active.frames.data.last(), Some(Frame::Script(f)) if f.pc != Pc(0) && matches!(f.phase, ScriptPhase::Body))
        {
            break;
        }
    }
    let key = vm.heap.alloc_string("sample").unwrap();
    vm.heap.table_store(fields, 0, key, Value::int(-1)).unwrap();
    review_tests::collect(&mut vm);
    let registry = SnapshotRegistry::default();
    let mut capture = vm.snapshot_begin(&registry).unwrap();
    while !capture.step(SnapshotBudget { units: 1 }).unwrap().complete {}
    let image = capture.finish().unwrap();
    let mut restoring = Vm::restore_begin(
        &image,
        vm.program().clone(),
        support,
        vm.limits,
        SessionEpoch(122),
        &registry,
    )
    .unwrap();
    while !restoring
        .step(SnapshotBudget { units: 1 })
        .unwrap()
        .complete
    {}
    let (mut restored, map) = restoring.finish().unwrap();
    let result = finish(&mut restored, map.task(task).unwrap(), 1024, false);
    assert_eq!(restored.delivery_value(result).unwrap().as_int(), Some(42));
    assert!(restored.delivery_fault(result).unwrap().is_none());
    // The original VM also retains the pre-mutation binding and receiver.
    assert!(vm.heap.info(host).is_ok());
}

#[test]
fn method_binding_requires_allocation_effect() {
    let (mut vm, task, _, _, _) = load(true, true);
    let Frame::Script(frame) = vm.active.frames.data.last_mut().unwrap() else {
        unreachable!()
    };
    frame.effects = Effects(Effects::ALL.0 & !Effects::ALLOCATE);
    let result = finish(&mut vm, task, 1024, false);
    assert_eq!(
        vm.delivery_fault(result).unwrap().unwrap().kind,
        FaultKind::Effect
    );
}

#[test]
fn insufficient_admission_keeps_the_versioned_cursor_and_cancellation_roots() {
    for cancel in [false, true] {
        let (mut vm, task, _, fields, _) = load(true, true);
        vm.program.package().functions[0]
            .code
            .fetch_budgeted(0, &mut vm.code_window, &mut |_, _| true)
            .unwrap()
            .unwrap();
        assert!(matches!(
            vm.run_slice(
                task,
                SliceBudget {
                    instructions: 1,
                    work: 1,
                    ..Default::default()
                },
                || 0
            )
            .unwrap(),
            RunOutcome::BudgetYield(_)
        ));
        assert!(
            matches!(vm.active.frames.data.last(), Some(Frame::Script(f)) if matches!(f.phase, ScriptPhase::TableValidate) && f.table_work.is_some())
        );
        if cancel {
            vm.cancel_task(task).unwrap();
            loop {
                match vm.run_slice(task, SliceBudget::default(), || 0) {
                    Err(VmError::Idle) => break,
                    Ok(RunOutcome::BudgetYield(_)) => {}
                    other => panic!("cancelling lookup: {other:?}"),
                }
            }
            assert!(vm.active.frames.data.is_empty());
            assert!(vm.active.equality_cursors.data.is_empty());
        } else {
            let key = vm.heap.alloc_string("sample").unwrap();
            vm.heap.table_store(fields, 0, key, Value::int(7)).unwrap();
            let result = finish(&mut vm, task, 1024, false);
            assert_eq!(
                vm.delivery_fault(result).unwrap().unwrap().kind,
                FaultKind::ConcurrentModification,
            );
        }
    }
}

#[test]
fn repeated_lookups_yield_at_the_soft_deadline() {
    let (mut vm, task, host, _, _) = load_reads(true, false, 96);
    // Cache the bound method first so most reads can fuse without allocation.
    let result = finish(&mut vm, task, 1024, false);
    let method = vm.delivery_value(result).unwrap();
    let task = start(&mut vm, host);
    let mut clocks = 0;
    let RunOutcome::BudgetYield(usage) = vm
        .run_slice(
            task,
            SliceBudget {
                instructions: 1000,
                work: 100_000,
                deadline_ns: Some(1),
                ..Default::default()
            },
            || {
                clocks += 1;
                u64::from(clocks > 1)
            },
        )
        .unwrap()
    else {
        panic!("clock yield")
    };
    assert_eq!(clocks, 2);
    assert!((1..96).contains(&usage.instructions));
    let resumed = finish(&mut vm, task, 1024, false);
    assert!(vm.delivery_value(resumed).unwrap().same_bits(method));
}

#[cfg(feature = "execution-counts")]
#[test]
fn cached_empty_host_methods_bypass_the_table_cursor() {
    let (mut vm, task, host, _, _) = load(true, false);
    let previous = finish(&mut vm, task, 1024, false);
    let method = vm.delivery_value(previous).unwrap();
    let task = start(&mut vm, host);
    let before = vm.execution_counts();
    let result = finish(&mut vm, task, 1024, false);
    let counts = vm.execution_counts().checked_delta(&before).unwrap();
    assert!(vm.delivery_value(result).unwrap().same_bits(method));
    assert_eq!(counts.named_host_methods, 1);
    assert_eq!(counts.named_table_starts, 0);
    assert_eq!(counts.native_binding_misses, 0);
}
