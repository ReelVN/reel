//! Exercise byte equality, bounded yields, and resumable cursors.
use super::*;
use crate::snapshot::{SnapshotBudget, SnapshotRegistry, VmSnapshot};

fn comparison(left: Const, right: Const, negated: bool) -> BytecodePackage {
    package(
        vec![left, right],
        vec![
            op(Opcode::LoadConst, 0, 0, 0),
            op(Opcode::LoadConst, 1, 1, 0),
            op(if negated { Opcode::Ne } else { Opcode::Eq }, 2, 0, 1),
            op(Opcode::Return, 2, 0, 0),
        ],
        vec![],
        3,
    )
}

#[test]
fn a_32_byte_comparison_checks_the_deadline_before_return() {
    let value = Const::Bytes(vec![42; 32]);
    let mut vm = load(comparison(value.clone(), value, false));
    let task = vm
        .start(FunctionId(0), &[], RootOwner(9), Context::Ordinary)
        .unwrap();
    let setup = SliceBudget {
        instructions: 2,
        ..Default::default()
    };
    assert!(matches!(
        vm.run_slice(task, setup, || 0).unwrap(),
        RunOutcome::BudgetYield(_)
    ));
    let timed = SliceBudget {
        deadline_ns: Some(1),
        ..Default::default()
    };
    let mut tick = 0;
    let RunOutcome::BudgetYield(usage) = vm
        .run_slice(task, timed, || {
            tick += 1;
            tick - 1
        })
        .unwrap()
    else {
        panic!("return crossed the deadline")
    };
    assert_eq!((usage.instructions, usage.work), (1, 32));
    assert_eq!(
        vm.task_location(task).unwrap().unwrap().pc,
        test_pc(&vm, 0, 3)
    );
    assert!(matches!(
        vm.run_slice(task, SliceBudget::default(), || 0).unwrap(),
        RunOutcome::Returned(_)
    ));
}

fn exercise_comparison(
    p: &BytecodePackage,
    encoded: bool,
    work: u64,
    deadline: bool,
    expected: bool,
) {
    let program = verify(p.clone(), Limits::default()).unwrap();
    let program = if encoded {
        VerifiedProgram::decode(
            program.encode(Limits::default()).unwrap().as_bytes(),
            Limits::default(),
        )
        .unwrap()
    } else {
        program
    };
    let mut vm = Vm::load(
        program,
        RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(81),
    )
    .unwrap();
    let task = vm
        .start(FunctionId(0), &[], RootOwner(9), Context::Ordinary)
        .unwrap();
    let mut budget = SliceBudget {
        instructions: 1,
        work,
        allocation_bytes: 0,
        deadline_ns: deadline.then_some(1),
    };
    for _ in 0..10000 {
        let mut clock_calls = 0;
        let outcome = vm
            .run_slice(task, budget, || {
                let now = u64::from(clock_calls != 0);
                clock_calls += 1;
                now
            })
            .unwrap();
        assert!(vm.last_usage.instructions <= budget.instructions);
        assert!(vm.last_usage.work <= budget.work);
        assert!(vm.last_usage.allocation_bytes <= budget.allocation_bytes);
        assert_eq!(clock_calls != 0, deadline);
        match outcome {
            RunOutcome::BudgetYield(usage) => {
                budget.work = work.max(usage.required_work);
                budget.allocation_bytes = usage.required_allocation;
                gc(&mut vm);
            }
            RunOutcome::Returned(delivery) => {
                assert_eq!(
                    vm.delivery_value(delivery).unwrap().as_bool(),
                    Some(expected)
                );
                assert!(vm.active.equality_cursors.data.is_empty());
                return;
            }
            other => panic!("unexpected comparison outcome {other:?}"),
        }
    }
    panic!("comparison did not make bounded progress");
}

#[test]
fn byte_batches_preserve_cursors_roots_work_and_clock_yields() {
    let text = "中文🙂".repeat(12);
    let mut cases = vec![
        (Const::Utf8(text.clone()), Const::Utf8(text.clone()), true),
        (Const::Bytes(vec![]), Const::Bytes(vec![]), true),
        (
            Const::Utf8(text.clone()),
            Const::Utf8("short".into()),
            false,
        ),
    ];
    for mismatch in [0, 1, 30, 31, 32, 63, text.len() - 1] {
        let mut different = text.clone().into_bytes();
        different[mismatch] ^= 1;
        cases.push((
            Const::Bytes(text.as_bytes().into()),
            Const::Bytes(different),
            false,
        ));
    }
    for (left, right, equal) in cases {
        for negated in [false, true] {
            let p = comparison(left.clone(), right.clone(), negated);
            for encoded in [false, true] {
                for work in [1, 7, 31, 32, 64, 4096] {
                    for deadline in [false, true] {
                        exercise_comparison(&p, encoded, work, deadline, equal != negated);
                    }
                }
            }
        }
    }
    // The same tuple still traverses its children; nested NaN remains unequal.
    let mut p = comparison(Const::Utf8(text.clone()), Const::Utf8(text), false);
    p.constants.extend([
        Const::FloatBits(f64::NAN.to_bits()),
        Const::Tuple(vec![ConstId(0), ConstId(2)]),
        Const::Tuple(vec![ConstId(1), ConstId(2)]),
    ]);
    p.functions[0].code[0].operands[1] = 3;
    p.functions[0].code[1].operands[1] = 4;
    for deadline in [false, true] {
        exercise_comparison(&p, true, 31, deadline, false);
    }
}

fn pause(vm: &mut Vm, task: TaskId) -> ScriptFrame {
    for _ in 0..10000 {
        if let Some(Frame::Script(frame)) = vm.active.frames.data.last().copied()
            && matches!(frame.pending, Some(Pending::Equality { .. }))
            && vm
                .active
                .equality_cursors
                .data
                .first()
                .copied()
                .unwrap_or(0)
                > 0
        {
            return frame;
        }
        assert!(matches!(tick(vm, task), RunOutcome::BudgetYield(_)));
    }
    panic!("long comparison must yield with a retained cursor");
}

#[test]
fn partial_byte_comparison_restores_its_existing_snapshot_cursor() {
    for bytes in [false, true] {
        let text = "中文🙂".repeat(256);
        let value = if bytes {
            Const::Bytes(text.into_bytes())
        } else {
            Const::Utf8(text)
        };
        let mut vm = load(comparison(value.clone(), value, false));
        let task = vm
            .start(FunctionId(0), &[], RootOwner(9), Context::Ordinary)
            .unwrap();
        pause(&mut vm, task);
        let cursor = vm.active.equality_cursors.data.clone();
        let registry = SnapshotRegistry::default();
        let mut capture = vm.snapshot_begin(&registry).unwrap();
        while !capture.step(SnapshotBudget { units: 1 }).unwrap().complete {}
        let image = VmSnapshot::decode(&capture.finish().unwrap().encode().unwrap()).unwrap();
        let mut restore = Vm::restore_begin(
            &image,
            vm.program().clone(),
            RuntimeSupport::default(),
            VmLimits::default(),
            SessionEpoch(82),
            &registry,
        )
        .unwrap();
        while !restore.step(SnapshotBudget { units: 1 }).unwrap().complete {}
        let (mut restored, map) = restore.finish().unwrap();
        assert_eq!(restored.active.equality_cursors.data, cursor);
        assert_eq!(
            returned(&mut restored, map.task(task).unwrap()).as_bool(),
            Some(true)
        );
    }
}
