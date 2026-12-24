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
fn cached_script_method_reads_hit_in_scalar_blocks_and_keep_admission_and_effect_bounds() {
    use crate::class::{ClassSlot, State};
    for missing_allocate in [false, true] {
        let mut p = fixtures::helper_native();
        p.natives.clear();
        p.capabilities.clear();
        p.signatures.truncate(1);
        p.signatures[0].parameters.clear();
        p.signatures[0].return_type = TypeId(0);
        p.functions.truncate(1);
        let sym = p.symbols.len() as u32;
        p.symbols.push("m".into());
        p.constants = vec![Const::Int(0)];
        let code = vec![
            op(Opcode::MemberGet, 1, 0, sym),
            op(Opcode::MemberGet, 2, 0, sym),
            op(Opcode::Return, 2, 0, 0),
        ];
        p.functions[0].signature = SignatureId(0);
        p.functions[0].register_count = 3;
        p.functions[0].bindings.clear();
        p.functions[0].descriptors.clear();
        p.functions[0].regions.clear();
        p.functions[0].source_map = (0..code.len())
            .map(|pc| SourceMapEntry {
                pc: Pc(pc as u32),
                span: SourceSpan {
                    file: SourceId(0),
                    start: 0,
                    end: 1,
                },
            })
            .collect();
        p.functions[0].code = code;
        let program = verify(p, Limits::default()).unwrap();
        let mut vm = Vm::load(
            program,
            RuntimeSupport::default(),
            VmLimits::default(),
            SessionEpoch(1),
        )
        .unwrap();
        let closure = vm
            .heap
            .alloc_record(
                ObjectKind::Closure,
                &[Value::int(0), Value::int(1), Value::int(0)],
            )
            .unwrap();
        let closures = vm.heap.alloc_array(&[closure]).unwrap();
        let class = vm
            .heap
            .alloc_record(ObjectKind::Class, &[Value::NULL; 9])
            .unwrap();
        let member = vm
            .heap
            .alloc_tuple(&[
                Value::int(i64::from(sym) * 2),
                class,
                Value::int(0),
                Value::int(0),
                Value::bool(true),
            ])
            .unwrap();
        let members = vm.heap.alloc_array(&[member]).unwrap();
        let fields = vm.heap.alloc_array(&[]).unwrap();
        for (slot, value) in [
            (ClassSlot::Members, members),
            (ClassSlot::Fields, fields),
            (ClassSlot::Statics, fields),
            (ClassSlot::Closures, closures),
            (ClassSlot::State, Value::int(State::Ready as i64)),
        ] {
            vm.heap.set_field(class, slot as u32, value).unwrap();
        }
        let instance = vm
            .heap
            .alloc_record(
                ObjectKind::Instance,
                &[class, Value::int(State::Ready as i64), Value::NULL],
            )
            .unwrap();
        let task = vm
            .start(FunctionId(0), &[], RootOwner(1), Context::Ordinary)
            .unwrap();
        let Frame::Script(mut frame) = *vm.active.frames.data.last().unwrap() else {
            unreachable!()
        };
        frame.phase = ScriptPhase::Body;
        vm.put(frame.regs, 0, instance).unwrap();
        *vm.active.frames.data.last_mut().unwrap() = Frame::Script(frame);

        // First MemberGet misses and populates the cache (rooting the bound method in reg 1).
        let one = SliceBudget {
            instructions: 1,
            work: u64::MAX,
            allocation_bytes: u64::MAX,
            deadline_ns: None,
        };
        assert!(matches!(
            vm.run_slice(task, one, || 0).unwrap(),
            RunOutcome::BudgetYield(_)
        ));
        assert_eq!(vm.script_binding_misses, 1);
        assert_eq!(vm.script_binding_hits, 0);
        let Frame::Script(mut frame) = *vm.active.frames.data.last().unwrap() else {
            unreachable!()
        };
        let first = vm.value(frame.regs, 1).unwrap();
        if missing_allocate {
            frame.effects = Effects(frame.effects.0 & !Effects::ALLOCATE);
            *vm.active.frames.data.last_mut().unwrap() = Frame::Script(frame);
            let RunOutcome::Fault(delivery) =
                vm.run_slice(task, SliceBudget::default(), || 0).unwrap()
            else {
                panic!("expected Effect fault when ALLOCATE is missing");
            };
            assert_eq!(
                vm.delivery_fault(delivery).unwrap().unwrap().kind,
                FaultKind::Effect
            );
            assert_eq!(vm.script_binding_hits, 0);
            continue;
        }

        let second_pc = vm.task_location(task).unwrap().unwrap().pc;
        let blocked_work = SliceBudget {
            instructions: 1,
            work: 1,
            allocation_bytes: u64::MAX,
            deadline_ns: None,
        };
        let RunOutcome::BudgetYield(usage) = vm.run_slice(task, blocked_work, || 0).unwrap() else {
            panic!("expected BudgetYield on short work for cached method read");
        };
        assert_eq!(usage.required_work, 12);
        assert_eq!(usage.required_allocation, 0);
        assert_eq!(vm.task_location(task).unwrap().unwrap().pc, second_pc);
        assert_eq!(vm.script_binding_hits, 0);

        let no_allocation = SliceBudget {
            allocation_bytes: 0,
            ..SliceBudget::default()
        };
        let RunOutcome::Returned(delivery) = vm.run_slice(task, no_allocation, || 0).unwrap()
        else {
            panic!("expected cached method read to succeed");
        };
        let second = vm.delivery_value(delivery).unwrap();
        assert_eq!(vm.heap.info(second).unwrap().kind, ObjectKind::BoundScript);
        assert!(first.same_bits(second));
        assert_eq!(vm.script_binding_misses, 1);
        assert_eq!(vm.script_binding_hits, 1);
    }
}

#[test]
fn synchronous_member_set_updates_initialized_fields_and_preserves_fault_and_budget_bounds() {
    use crate::class::{ClassSlot, State};
    for case in ["mutable", "readonly", "missing_write"] {
        let mut p = fixtures::helper_native();
        p.natives.clear();
        p.capabilities.clear();
        p.signatures.truncate(1);
        p.signatures[0].parameters.clear();
        p.signatures[0].return_type = TypeId(0);
        p.functions.truncate(1);
        let sym = p.symbols.len() as u32;
        p.symbols.push("f".into());
        p.constants = vec![Const::Int(99)];
        let code = vec![
            op(Opcode::MemberSet, 0, 1, sym),
            op(Opcode::MemberGet, 2, 0, sym),
            op(Opcode::Return, 2, 0, 0),
        ];
        p.functions[0].signature = SignatureId(0);
        p.functions[0].register_count = 3;
        p.functions[0].bindings.clear();
        p.functions[0].descriptors.clear();
        p.functions[0].regions.clear();
        p.functions[0].source_map = (0..code.len())
            .map(|pc| SourceMapEntry {
                pc: Pc(pc as u32),
                span: SourceSpan {
                    file: SourceId(0),
                    start: 0,
                    end: 1,
                },
            })
            .collect();
        p.functions[0].code = code;
        let program = verify(p, Limits::default()).unwrap();
        let mut vm = Vm::load(
            program,
            RuntimeSupport::default(),
            VmLimits::default(),
            SessionEpoch(1),
        )
        .unwrap();
        let contract = if case == "readonly" {
            crate::CellContract {
                mutable: false,
                ..crate::CellContract::untyped_mutable()
            }
        } else {
            crate::CellContract::untyped_mutable()
        };
        let cell = vm.heap.alloc_language_cell(contract).unwrap();
        vm.heap.cell_initialize(cell, Value::int(7)).unwrap();
        let class = vm
            .heap
            .alloc_record(ObjectKind::Class, &[Value::NULL; 9])
            .unwrap();
        vm.heap
            .set_class_fields(class, vec![contract].into_boxed_slice(), false)
            .unwrap();
        let member = vm
            .heap
            .alloc_tuple(&[
                Value::int(i64::from(sym) * 2),
                class,
                Value::int(0),
                Value::int(0),
                Value::bool(false),
            ])
            .unwrap();
        let members = vm.heap.alloc_array(&[member]).unwrap();
        let fields = vm.heap.alloc_array(&[cell]).unwrap();
        let empty = vm.heap.alloc_array(&[]).unwrap();
        for (slot, value) in [
            (ClassSlot::Members, members),
            (ClassSlot::Fields, fields),
            (ClassSlot::Statics, fields),
            (ClassSlot::Closures, empty),
            (ClassSlot::State, Value::int(State::Ready as i64)),
        ] {
            vm.heap.set_field(class, slot as u32, value).unwrap();
        }
        let instance = vm
            .heap
            .alloc_record(
                ObjectKind::Instance,
                &[
                    class,
                    Value::int(State::Ready as i64),
                    Value::NULL,
                    Value::int(7),
                ],
            )
            .unwrap();
        let task = vm
            .start(FunctionId(0), &[], RootOwner(1), Context::Ordinary)
            .unwrap();
        let Frame::Script(mut frame) = *vm.active.frames.data.last().unwrap() else {
            unreachable!()
        };
        frame.phase = ScriptPhase::Body;
        if case == "missing_write" {
            frame.effects = Effects(frame.effects.0 & !Effects::WRITE);
        }
        vm.put(frame.regs, 0, instance).unwrap();
        vm.put(frame.regs, 1, Value::int(99)).unwrap();
        *vm.active.frames.data.last_mut().unwrap() = Frame::Script(frame);

        if case == "mutable" {
            // Keep code residency outside the MemberSet retry window being checked.
            vm.program.package().functions[0]
                .code
                .fetch_budgeted(0, &mut vm.code_window, &mut |_, _| true)
                .unwrap()
                .unwrap();
            let pc = vm.task_location(task).unwrap().unwrap().pc;
            let short = SliceBudget {
                instructions: 1,
                work: 1,
                allocation_bytes: u64::MAX,
                deadline_ns: None,
            };
            let RunOutcome::BudgetYield(usage) = vm.run_slice(task, short, || 0).unwrap() else {
                panic!("expected BudgetYield on short work for MemberSet");
            };
            assert_eq!(usage.required_work, 12);
            assert_eq!(vm.task_location(task).unwrap().unwrap().pc, pc);
            assert_eq!(
                vm.heap.instance_field_value(instance, 0).unwrap().as_int(),
                Some(7)
            );
            let RunOutcome::Returned(delivery) =
                vm.run_slice(task, SliceBudget::default(), || 0).unwrap()
            else {
                panic!("expected MemberSet to succeed");
            };
            assert_eq!(vm.delivery_value(delivery).unwrap().as_int(), Some(99));
            assert_eq!(
                vm.heap.instance_field_value(instance, 0).unwrap().as_int(),
                Some(99)
            );
        } else {
            let RunOutcome::Fault(delivery) =
                vm.run_slice(task, SliceBudget::default(), || 0).unwrap()
            else {
                panic!("expected fault for {case}");
            };
            assert_eq!(
                vm.delivery_fault(delivery).unwrap().unwrap().kind,
                if case == "readonly" {
                    FaultKind::ReadOnly
                } else {
                    FaultKind::Effect
                }
            );
            assert_eq!(vm.heap.cell_read(cell).unwrap().as_int(), Some(7));
        }
    }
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

#[test]
fn synchronous_object_eq_global_read_and_sequence_indexing_preserve_semantics_and_budgets() {
    let mut p = fixtures::helper_native();
    p.natives.clear();
    p.capabilities.clear();
    p.signatures.truncate(1);
    p.signatures[0].parameters.clear();
    p.signatures[0].return_type = TypeId(0);
    p.functions.truncate(1);
    p.modules[0].globals.push(GlobalDef {
        name: SymbolId(0),
        ty: TypeId(0),
        mutable: false,
        linked_function: None,
    });
    p.constants = vec![
        Const::Int(0),
        Const::Int(1),
        Const::Int(99),
        Const::Utf8("red".into()),
        Const::Utf8("red".into()),
        Const::Utf8("blue".into()),
        Const::Utf8("".into()),
        Const::Bytes(vec![7, 8, 9]),
    ];
    let code = vec![
        // r0 = global[0] (array [10, 20])
        op(Opcode::GlobalRead, 0, 0, 0),
        // r1 = r0[0] == 10
        op(Opcode::LoadConst, 2, 0, 0),
        op(Opcode::IndexGet, 1, 0, 2),
        // r0[1] = 99
        op(Opcode::LoadConst, 3, 1, 0),
        op(Opcode::LoadConst, 4, 2, 0),
        op(Opcode::IndexSet, 0, 3, 4),
        // r5 = r0[1] == 99
        op(Opcode::IndexGet, 5, 0, 3),
        // r6 = bytes[1] == 8
        op(Opcode::LoadConst, 7, 7, 0),
        op(Opcode::IndexGet, 6, 7, 3),
        // Short string equality: equal, diff-same-len, diff-len, empty, object-vs-int
        op(Opcode::LoadConst, 8, 3, 0),
        op(Opcode::LoadConst, 9, 4, 0),
        op(Opcode::Eq, 10, 8, 9),
        op(Opcode::LoadConst, 11, 5, 0),
        op(Opcode::Ne, 12, 8, 11),
        op(Opcode::LoadConst, 13, 6, 0),
        op(Opcode::Eq, 14, 13, 13),
        op(Opcode::Eq, 15, 8, 13),
        op(Opcode::Ne, 16, 8, 2),
        op(Opcode::Eq, 17, 0, 0),
        op(Opcode::Add, 1, 1, 5),
        op(Opcode::Add, 1, 1, 6),
        op(Opcode::BranchBool, 10, 22, 29),
        op(Opcode::BranchBool, 12, 23, 29),
        op(Opcode::BranchBool, 14, 24, 29),
        op(Opcode::BranchBool, 15, 29, 25),
        op(Opcode::BranchBool, 16, 26, 29),
        op(Opcode::BranchBool, 17, 27, 29),
        op(Opcode::Return, 1, 0, 0),
        op(Opcode::LoadConst, 1, 0, 0),
        op(Opcode::Return, 1, 0, 0),
    ];
    let span = SourceSpan {
        file: SourceId(0),
        start: 0,
        end: 1,
    };
    p.functions[0].signature = SignatureId(0);
    p.functions[0].register_count = 18;
    p.functions[0].bindings.clear();
    p.functions[0].descriptors = vec![Descriptor::Global {
        module: ModuleId(0),
        global: GlobalId(0),
    }];
    p.functions[0].regions.clear();
    p.functions[0].source_map = (0..code.len())
        .map(|pc| SourceMapEntry {
            pc: Pc(pc as u32),
            span,
        })
        .collect();
    p.functions[0].code = code;
    let program = verify(p, Limits::default()).unwrap();
    let mut vm = Vm::load(
        program,
        RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(12),
    )
    .unwrap();
    let array = vm
        .heap
        .alloc_array(&[Value::int(10), Value::int(20)])
        .unwrap();
    let global_cell = vm.slots.read(at(vm.globals, 0)).unwrap();
    vm.heap.cell_initialize(global_cell, array).unwrap();
    let task = vm
        .start(FunctionId(0), &[], RootOwner(1), Context::Ordinary)
        .unwrap();
    // Tight deadline exercises clock-step fallback on fused string Eq/Ne.
    let mut now = 0u64;
    let mut work = 256u64;
    let mut delivery = None;
    for _ in 0..1000 {
        let deadline = now + 500;
        match vm
            .run_slice(
                task,
                SliceBudget {
                    instructions: 5,
                    work,
                    allocation_bytes: 64 << 10,
                    deadline_ns: Some(deadline),
                },
                || {
                    now += 1;
                    now
                },
            )
            .unwrap()
        {
            RunOutcome::BudgetYield(usage) => {
                work = work.max(usage.required_work);
            }
            RunOutcome::Returned(result) => {
                delivery = Some(result);
                break;
            }
            other => panic!("unexpected outcome {other:?}"),
        }
    }
    let delivery = delivery.expect("scalar test did not complete within bounded retries");
    assert_eq!(vm.delivery_value(delivery).unwrap().as_int(), Some(117));
    assert_eq!(vm.heap.get_field(array, 1).unwrap().as_int(), Some(99));
}
