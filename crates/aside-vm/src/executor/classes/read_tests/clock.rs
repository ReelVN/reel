//! Mandatory clock queries retain one window; their observable exits stay exact.
use super::*;

fn bulk_vm(encoded: bool) -> (Vm, TaskId) {
    let (mut vm, task, _) = loaded(encoded, 11, true);
    let instance = object(&vm);
    let class = vm
        .heap
        .read_object(instance)
        .and_then(|r| r.instance_class())
        .unwrap();
    let members = vm.heap.get_field(class, ClassSlot::Members as u32).unwrap();
    for key in (10..24).step_by(2) {
        let member = vm
            .heap
            .alloc_tuple(&[
                Value::int(key),
                class,
                Value::int(0),
                Value::int(0),
                Value::bool(false),
            ])
            .unwrap();
        vm.heap.array_push(members, member).unwrap();
    }
    let target = vm.class_read_plan(instance, SymbolId(4), None).unwrap().0;
    assert_eq!(target.work(), 21);
    (vm, task)
}

fn expired_vm() -> (Vm, TaskId) {
    let (mut vm, task) = bulk_vm(true);
    let mut clocks = 0;
    assert!(matches!(
        vm.run_slice(
            task,
            SliceBudget {
                deadline_ns: Some(1),
                ..SliceBudget::default()
            },
            || {
                clocks += 1;
                u64::from(clocks >= 2)
            }
        )
        .unwrap(),
        RunOutcome::BudgetYield(_)
    ));
    assert_eq!(clocks, 2);
    let Some(Frame::Script(frame)) = vm.active.frames.data.last() else {
        unreachable!()
    };
    assert_eq!(frame.pc, Pc(1));
    assert_eq!(vm.value(frame.regs, 1).unwrap().as_int(), Some(42));
    (vm, task)
}

#[test]
fn an_expired_borrow_restores_and_observes_hard_and_cooperative_cancellation() {
    for cancel in [None, Some(false), Some(true)] {
        let (vm, task) = expired_vm();
        let registry = SnapshotRegistry::default();
        let mut capture = vm.snapshot_begin(&registry).unwrap();
        while !capture.step(SnapshotBudget { units: 1 }).unwrap().complete {}
        let image = VmSnapshot::decode(&capture.finish().unwrap().encode().unwrap()).unwrap();
        let mut restore = Vm::restore_begin(
            &image,
            vm.program().clone(),
            RuntimeSupport::default(),
            VmLimits::default(),
            SessionEpoch(74),
            &registry,
        )
        .unwrap();
        while !restore.step(SnapshotBudget { units: 1 }).unwrap().complete {}
        let (mut vm, map) = restore.finish().unwrap();
        let task = map.task(task).unwrap();
        match cancel {
            Some(true) => vm.cancel_task(task).unwrap(),
            Some(false) => vm.cancel_cooperatively(task).unwrap(),
            None => {}
        }
        if cancel == Some(true) {
            loop {
                match vm.run_slice(task, SliceBudget::default(), || 0) {
                    Ok(RunOutcome::BudgetYield(_)) => {}
                    Err(VmError::Idle) => break,
                    other => panic!("unexpected hard-cancel result {other:?}"),
                }
            }
        } else {
            assert_eq!(
                finish(&mut vm, task),
                cancel.map_or(Ok(42), |_| Err(FaultKind::Cancelled))
            );
        }
    }
}

#[test]
fn a_panicking_clock_sees_the_same_committed_cursor_after_unwind() {
    let (mut vm, task) = bulk_vm(true);
    let mut clocks = 0;
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        vm.run_slice(
            task,
            SliceBudget {
                deadline_ns: Some(1),
                ..SliceBudget::default()
            },
            || {
                clocks += 1;
                assert!(clocks < 2, "clock unwind after the first field");
                0
            },
        )
    }));
    assert!(result.is_err());
    let Some(Frame::Script(frame)) = vm.active.frames.data.last() else {
        unreachable!()
    };
    assert_eq!(frame.pc, Pc(1));
    assert_eq!(vm.value(frame.regs, 1).unwrap().as_int(), Some(42));
    assert_eq!(finish(&mut vm, task), Ok(42));
}
