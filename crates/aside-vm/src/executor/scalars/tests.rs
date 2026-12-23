//! Exercise scalar execution across budget, code page, and restoration boundaries.
use super::*;
use crate::snapshot::{SnapshotBudget, SnapshotRegistry, VmSnapshot};

fn op(opcode: Opcode, a: u32, b: u32, c: u32) -> Instruction {
    Instruction::new(opcode, a, b, c)
}

fn package(case: u8) -> BytecodePackage {
    let mut p = fixtures::helper_native();
    p.natives.clear();
    p.capabilities.clear();
    p.signatures.truncate(1);
    p.signatures[0].parameters.clear();
    p.signatures[0].return_type = TypeId(0);
    p.functions.truncate(1);
    p.constants = vec![Const::Int(0), Const::Int(1), Const::Int(37), Const::Null];
    let mut code = match case {
        1 => vec![
            op(Opcode::LoadConst, 0, 0, 0),
            op(Opcode::LoadConst, 1, 1, 0),
            op(Opcode::LoadConst, 2, 2, 0),
            op(Opcode::Add, 0, 0, 1),
            op(Opcode::Lt, 3, 0, 2),
            op(Opcode::BranchBool, 3, 3, 6),
            op(Opcode::LoadConst, 4, 3, 0),
            op(Opcode::BranchNull, 4, 9, 8),
            op(Opcode::Return, 1, 0, 0),
            op(Opcode::Jump, 10, 0, 0),
            op(Opcode::Return, 0, 0, 0),
        ],
        2 => vec![op(Opcode::Move, 0, 1, 0), op(Opcode::Return, 0, 0, 0)],
        3 => vec![
            op(Opcode::LoadConst, 0, 1, 0),
            op(Opcode::LoadConst, 1, 0, 0),
            op(Opcode::Div, 0, 0, 1),
            op(Opcode::Return, 0, 0, 0),
        ],
        4 => vec![
            op(Opcode::LoadConst, 0, 1, 0),
            op(Opcode::BranchBool, 0, 2, 2),
            op(Opcode::Return, 0, 0, 0),
        ],
        5 => {
            p.constants.push(Const::Utf8("rooted text".repeat(100)));
            vec![
                op(Opcode::LoadConst, 0, 4, 0),
                op(Opcode::Move, 1, 0, 0),
                op(Opcode::Clear, 0, 0, 0),
                op(Opcode::Return, 1, 0, 0),
            ]
        }
        6 => {
            let mut code = vec![
                op(Opcode::LoadConst, 0, 2, 0),
                op(Opcode::LoadConst, 1, 0, 0),
            ];
            for _ in 0..48 {
                code.extend([
                    op(Opcode::Add, 2, 0, 1),
                    op(Opcode::Clear2, 0, 1, 0),
                    op(Opcode::Move, 0, 2, 0),
                    op(Opcode::Clear, 2, 0, 0),
                    op(Opcode::LoadConst, 1, 0, 0),
                ]);
            }
            code.push(op(Opcode::Return, 0, 0, 0));
            code
        }
        7 => vec![
            op(Opcode::LoadConst, 2, 2, 0),
            op(Opcode::Move, 0, 2, 0),
            op(Opcode::Clear, 2, 0, 0),
            op(Opcode::Return, 0, 0, 0),
        ],
        8 => vec![
            op(Opcode::LoadConst, 0, 2, 0),
            op(Opcode::LoadConst, 1, 0, 0),
            op(Opcode::Add, 2, 0, 1),
            op(Opcode::Clear3, 2, 0, 1),
            op(Opcode::LoadConst, 0, 2, 0),
            op(Opcode::Return, 0, 0, 0),
        ],
        9 => vec![
            op(Opcode::LoadConst, 0, 2, 0),
            op(Opcode::LoadConst, 1, 0, 0),
            op(Opcode::Div, 2, 0, 1),
            op(Opcode::Clear2, 0, 1, 0),
            op(Opcode::Move, 0, 2, 0),
            op(Opcode::Clear, 2, 0, 0),
            op(Opcode::Return, 0, 0, 0),
        ],
        10 => {
            let mut code = vec![
                op(Opcode::LoadConst, 0, 2, 0),
                op(Opcode::LoadConst, 1, 0, 0),
            ];
            let words = CompactCode::from_ordinal(&code).unwrap().0.end_pc();
            code.resize(
                code.len() + crate::bytecode::PAGE_WORDS - 3 - words,
                op(Opcode::Clear, 5, 0, 0),
            );
            code.extend([
                op(Opcode::Add, 2, 0, 1),
                op(Opcode::Clear2, 0, 1, 0),
                op(Opcode::Move, 0, 2, 0),
                op(Opcode::Clear, 2, 0, 0),
                op(Opcode::Return, 0, 0, 0),
            ]);
            code
        }
        // The first advance yields 37. The second must report exhaustion.
        11 => vec![
            op(Opcode::LoadConst, 0, 2, 0),
            op(Opcode::MakeRangeInclusive, 1, 0, 0),
            op(Opcode::IterInit, 2, 1, 0),
            op(Opcode::IterAdvance, 3, 2, 4),
            op(Opcode::IterAdvance, 3, 2, 5),
            op(Opcode::BranchBool, 3, 6, 7),
            op(Opcode::Return, 4, 0, 0),
            op(Opcode::Return, 5, 0, 0),
        ],
        _ => vec![
            op(Opcode::LoadConst, 0, 2, 0),
            op(Opcode::LoadConst, 1, 1, 0),
        ],
    };
    if case == 0 {
        for _ in 0..48 {
            code.extend([
                op(Opcode::Add, 2, 0, 1),
                op(Opcode::Neg, 3, 2, 0),
                op(Opcode::Mul, 4, 2, 1),
                op(Opcode::BitOr, 5, 3, 4),
                op(Opcode::Clear3, 2, 3, 4),
            ]);
        }
        code.push(op(Opcode::Return, 0, 0, 0));
    }
    let f = &mut p.functions[0];
    f.signature = SignatureId(0);
    f.register_count = 6;
    f.bindings.clear();
    f.descriptors.clear();
    f.regions.clear();
    f.source_map = (0..code.len())
        .map(|pc| SourceMapEntry {
            pc: Pc(pc as u32),
            span: SourceSpan {
                file: SourceId(0),
                start: 0,
                end: 1,
            },
        })
        .collect();
    f.code = code;
    p
}

fn load(case: u8, encoded: bool) -> Vm {
    let program = verify(package(case), Limits::default()).unwrap();
    let program = if encoded {
        VerifiedProgram::decode(
            program.encode(Limits::default()).unwrap().as_bytes(),
            Limits::default(),
        )
        .unwrap()
    } else {
        program
    };
    Vm::load(
        program,
        RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(56),
    )
    .unwrap()
}

fn exercise_scalar(case: u8, encoded: bool, work: u64, instructions: u32, deadline: bool) {
    let mut vm = load(case, encoded);
    let task = vm
        .start(FunctionId(0), &[], RootOwner(1), Context::Ordinary)
        .unwrap();
    let mut budget = SliceBudget {
        instructions,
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
                review_tests::gc(&mut vm);
            }
            RunOutcome::Returned(delivery) => {
                let value = vm.delivery_value(delivery).unwrap();
                if case == 5 {
                    assert_eq!(vm.heap.info(value).unwrap().len, 1100);
                } else {
                    assert_eq!(value.as_int(), Some(37));
                }
                return;
            }
            RunOutcome::Fault(delivery) => {
                let kind = vm.delivery_fault(delivery).unwrap().unwrap().kind;
                assert_eq!(
                    kind,
                    match case {
                        2 => FaultKind::Uninitialized,
                        3 | 9 => FaultKind::DivisionByZero,
                        4 => FaultKind::Type,
                        _ => panic!("unexpected fault {kind:?}"),
                    }
                );
                return;
            }
            other => panic!("unexpected scalar outcome {other:?}"),
        }
    }
    panic!("scalar trace did not progress");
}

#[test]
fn borrowed_blocks_preserve_each_budget_clock_and_fault_boundary() {
    for encoded in [false, true] {
        for case in 0..10 {
            for work in [1, 3, 7, 31, 32, 64, 4096] {
                for instructions in [1, 7, 64] {
                    for deadline in [false, true] {
                        exercise_scalar(case, encoded, work, instructions, deadline);
                    }
                }
            }
        }
    }
}

#[test]
fn rejected_iterator_advance_preserves_the_element_and_instruction_location() {
    let mut vm = load(11, true);
    let task = vm
        .start(FunctionId(0), &[], RootOwner(1), Context::Ordinary)
        .unwrap();
    let setup = SliceBudget {
        instructions: 3,
        ..Default::default()
    };
    let RunOutcome::BudgetYield(usage) = vm.run_slice(task, setup, || 0).unwrap() else {
        panic!("expected the instruction budget to stop at IterAdvance");
    };
    assert_eq!(usage.required_work, 5);
    let pc = vm.task_location(task).unwrap().unwrap().pc;
    let short = SliceBudget {
        instructions: 1,
        work: 4,
        allocation_bytes: 0,
        deadline_ns: None,
    };
    let RunOutcome::BudgetYield(usage) = vm.run_slice(task, short, || 0).unwrap() else {
        panic!("expected the work budget to stop at the same IterAdvance");
    };
    assert_eq!(
        usage,
        SliceUsage {
            required_work: 5,
            ..Default::default()
        }
    );
    assert_eq!(vm.task_location(task).unwrap().unwrap().pc, pc);
    review_tests::gc(&mut vm);
    let RunOutcome::Returned(delivery) = vm.run_slice(task, SliceBudget::default(), || 0).unwrap()
    else {
        panic!("expected both advances to complete after admission");
    };
    assert_eq!(vm.delivery_value(delivery).unwrap().as_int(), Some(37));
}

#[test]
fn borrowed_block_resumes_across_code_pages() {
    for encoded in [false, true] {
        for deadline in [false, true] {
            exercise_scalar(10, encoded, 512, 128, deadline);
        }
    }
}

#[test]
fn published_block_cursor_restores_and_observes_cancellation() {
    for cancel in [false, true] {
        let mut vm = load(1, true);
        let task = vm
            .start(FunctionId(0), &[], RootOwner(1), Context::Ordinary)
            .unwrap();
        let budget = SliceBudget {
            instructions: 7,
            work: 512,
            allocation_bytes: 64 << 10,
            deadline_ns: None,
        };
        for _ in 0..100 {
            assert!(matches!(
                vm.run_slice(task, budget, || 0).unwrap(),
                RunOutcome::BudgetYield(_)
            ));
            if matches!(vm.active.frames.data.last(), Some(Frame::Script(f)) if matches!(f.phase, ScriptPhase::Body) && f.pc.0 != 0)
            {
                break;
            }
        }
        let registry = SnapshotRegistry::default();
        let mut capture = vm.snapshot_begin(&registry).unwrap();
        while !capture.step(SnapshotBudget { units: 1 }).unwrap().complete {}
        let image = VmSnapshot::decode(&capture.finish().unwrap().encode().unwrap()).unwrap();
        let mut restore = Vm::restore_begin(
            &image,
            vm.program().clone(),
            RuntimeSupport::default(),
            VmLimits::default(),
            SessionEpoch(57),
            &registry,
        )
        .unwrap();
        while !restore.step(SnapshotBudget { units: 1 }).unwrap().complete {}
        let (mut vm, map) = restore.finish().unwrap();
        let task = map.task(task).unwrap();
        if cancel {
            vm.cancel_cooperatively(task).unwrap();
        }
        loop {
            match vm.run_slice(task, budget, || 0).unwrap() {
                RunOutcome::BudgetYield(_) => {}
                RunOutcome::Returned(delivery) => {
                    assert!(!cancel);
                    assert_eq!(vm.delivery_value(delivery).unwrap().as_int(), Some(37));
                    break;
                }
                RunOutcome::Fault(delivery) => {
                    assert!(cancel);
                    assert_eq!(
                        vm.delivery_fault(delivery).unwrap().unwrap().kind,
                        FaultKind::Cancelled
                    );
                    break;
                }
                other => panic!("unexpected restored scalar outcome {other:?}"),
            }
        }
    }
}
