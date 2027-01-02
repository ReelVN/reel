//! Generator execution uses ordinary tasks, GC and instruction budgets.
use super::review_tests::{collect, gc, retry, tiny};
use super::*;

fn op(code: Opcode, a: u32, b: u32, c: u32) -> Instruction {
    Instruction::new(code, a, b, c)
}

fn package(body: Vec<Instruction>, regions: Vec<ExceptionRegion>) -> BytecodePackage {
    let mut p = fixtures::helper_native();
    p.natives.clear();
    p.capabilities.clear();
    p.signatures.truncate(1);
    p.signatures[0].parameters.clear();
    p.signatures[0].return_type = TypeId(0);
    let mut signature = p.signatures[0].clone();
    signature.parameters.push(Parameter {
        name: SymbolId(4),
        ty: TypeId(0),
        mutable: false,
        default: None,
    });
    p.signatures.push(signature);
    let mut main = p.functions[0].clone();
    main.signature = SignatureId(0);
    main.bindings.clear();
    main.source_map.clear();
    main.register_count = 4;
    main.code = vec![op(Opcode::Call, 0, 0, 0), op(Opcode::Return, 0, 0, 0)];
    main.descriptors = vec![Descriptor::Call(CallDesc {
        contract: None,
        target: CallTarget::Function(FunctionId(1)),
        arguments: Arguments::Window(RegWindow {
            start: Reg(0),
            len: 0,
        }),
        names: vec![],
    })];
    let mut generator = main.clone();
    generator.name = SymbolId(2);
    generator.kind = FunctionKind::Generator;
    generator.context = Context::NoWait;
    generator.code = vec![op(Opcode::GeneratorReady, 0, 0, 0)];
    generator.code.extend(body);
    generator.descriptors.clear();
    generator.regions = regions;
    let mut next = main.clone();
    next.name = SymbolId(7);
    next.signature = SignatureId(1);
    next.descriptors.clear();
    next.code = vec![op(Opcode::IterNext, 1, 0, 0), op(Opcode::Return, 1, 0, 0)];
    let mut close = next.clone();
    close.name = SymbolId(8);
    close.code = vec![
        op(Opcode::IterClose, 0, 0, 0),
        op(Opcode::LoadConst, 1, 0, 0),
        op(Opcode::Return, 1, 0, 0),
    ];
    p.functions = vec![main, generator, next, close];
    p
}

fn load(p: BytecodePackage) -> Vm {
    Vm::load(
        verify(p, Limits::default()).unwrap(),
        RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(97),
    )
    .unwrap()
}

fn run(vm: &mut Vm, task: TaskId) -> RunOutcome {
    let mut budget = tiny();
    for _ in 0..50000 {
        let out = vm.run_slice(task, budget, || 0).unwrap();
        gc(vm);
        match out {
            RunOutcome::BudgetYield(usage) => retry(&mut budget, usage),
            other => return other,
        }
    }
    panic!("generator did not terminate within the bounded driver");
}

fn returned(vm: &mut Vm, task: TaskId) -> Value {
    let RunOutcome::Returned(delivery) = run(vm, task) else {
        panic!("expected returned value")
    };
    let value = vm.delivery_value(delivery).unwrap();
    vm.discard_delivery(delivery).unwrap();
    value
}

fn call(vm: &mut Vm, function: u32, args: &[Value]) -> Value {
    let task = vm
        .start(FunctionId(function), args, RootOwner(9), Context::Ordinary)
        .unwrap();
    returned(vm, task)
}

fn pair(vm: &mut Vm, generator: Value) -> (bool, Value) {
    let value = call(vm, 2, &[generator]);
    (
        vm.heap.sequence_get(value, 0).unwrap().as_bool().unwrap(),
        vm.heap.sequence_get(value, 1).unwrap(),
    )
}

fn simple() -> BytecodePackage {
    package(
        vec![
            op(Opcode::LoadConst, 0, 0, 0),
            op(Opcode::Yield, 1, 0, 0),
            op(Opcode::LoadConst, 0, 1, 0),
            op(Opcode::Yield, 1, 0, 0),
            op(Opcode::LoadConst, 0, 2, 0),
            op(Opcode::Return, 0, 0, 0),
        ],
        vec![],
    )
}

#[test]
fn escaped_fault_keeps_its_origin_and_closes_the_generator() {
    let mut p = simple();
    p.functions[1].code[3] = op(Opcode::Throw, 0, 0, 0);
    let mut vm = load(p);
    let generator = call(&mut vm, 0, &[]);
    let root = vm
        .heap
        .add_root(RootOwner(9), RootKind::Host, generator)
        .unwrap();
    pair(&mut vm, generator);
    let task = vm
        .start(FunctionId(2), &[generator], RootOwner(9), Context::Ordinary)
        .unwrap();
    let RunOutcome::Fault(delivery) = run(&mut vm, task) else {
        panic!("expected generator fault")
    };
    let info = vm.delivery_fault(delivery).unwrap().unwrap();
    assert_eq!(info.location.code.function, FunctionId(1));
    assert_eq!(
        info.location.pc,
        test_pc(&vm, info.location.code.function.0, 3)
    );
    vm.discard_delivery(delivery).unwrap();
    let (done, value) = pair(&mut vm, generator);
    assert!(done && value.same_bits(Value::NULL));
    vm.heap.release_root(root).unwrap();
}

#[test]
fn suspended_and_budget_paused_generators_preserve_cursors_and_gc_roots() {
    for pause_copy in [false, true] {
        let mut vm = load(simple());
        let generator = call(&mut vm, 0, &[]);
        let root = vm
            .heap
            .add_root(RootOwner(9), RootKind::Host, generator)
            .unwrap();
        assert!(!pair(&mut vm, generator).0);
        let task = if pause_copy {
            let task = vm
                .start(FunctionId(2), &[generator], RootOwner(9), Context::Ordinary)
                .unwrap();
            super::review_tests::reach(
                &mut vm,
                task,
                |vm| matches!(vm.active.frames.data.last(), Some(Frame::Script(s)) if matches!(s.pending(), Some(Pending::GeneratorRestore { part: 1, index: 1, .. }))),
            );
            Some(task)
        } else {
            None
        };
        collect(&mut vm);
        if let Some(task) = task {
            let value = returned(&mut vm, task);
            assert_eq!(vm.heap.sequence_get(value, 1).unwrap().as_int(), Some(41));
        } else {
            assert_eq!(pair(&mut vm, generator).1.as_int(), Some(41));
        }
        assert_eq!(pair(&mut vm, generator).1.as_int(), Some(1));
        vm.heap.release_root(root).unwrap();
    }
}

#[test]
fn reentry_and_dynamic_helper_await_fail_at_the_actual_instruction() {
    for reentry in [false, true] {
        let mut p = simple();
        p.constants.push(Const::Int(0));
        if reentry {
            p.functions[1].signature = SignatureId(1);
            p.functions[0].signature = SignatureId(1);
            let Descriptor::Call(desc) = &mut p.functions[0].descriptors[0] else {
                unreachable!()
            };
            desc.arguments = Arguments::Window(RegWindow {
                start: Reg(0),
                len: 1,
            });
            p.functions[1].code = vec![
                op(Opcode::GeneratorReady, 0, 0, 0),
                op(Opcode::LoadConst, 2, 3, 0),
                op(Opcode::IndexGet, 1, 0, 2),
                op(Opcode::IterNext, 3, 1, 0),
                op(Opcode::Return, 3, 0, 0),
            ];
        } else {
            let mut helper = p.functions[0].clone();
            helper.name = SymbolId(9);
            helper.code = vec![
                op(Opcode::LoadConst, 0, 0, 0),
                op(Opcode::Await, 1, 0, 0),
                op(Opcode::Return, 1, 0, 0),
            ];
            helper.descriptors.clear();
            p.functions.push(helper);
            p.functions[1].descriptors = vec![Descriptor::Call(CallDesc {
                contract: None,
                target: CallTarget::Function(FunctionId(4)),
                arguments: Arguments::Window(RegWindow {
                    start: Reg(0),
                    len: 0,
                }),
                names: vec![],
            })];
            p.functions[1].code = vec![
                op(Opcode::GeneratorReady, 0, 0, 0),
                op(Opcode::Call, 0, 0, 0),
                op(Opcode::Return, 0, 0, 0),
            ];
        }
        let mut vm = load(p);
        let self_box = vm.heap.alloc_array(&[Value::NULL]).unwrap();
        let generator = if reentry {
            call(&mut vm, 1, &[self_box])
        } else {
            call(&mut vm, 0, &[])
        };
        vm.heap.set_field(self_box, 0, generator).unwrap();
        let root = vm
            .heap
            .add_root(RootOwner(9), RootKind::Host, generator)
            .unwrap();
        let task = vm
            .start(FunctionId(2), &[generator], RootOwner(9), Context::Ordinary)
            .unwrap();
        let RunOutcome::Fault(delivery) = run(&mut vm, task) else {
            panic!("expected restricted execution fault")
        };
        let info = vm.delivery_fault(delivery).unwrap().unwrap();
        assert_eq!(
            info.kind,
            if reentry {
                FaultKind::InvalidState
            } else {
                FaultKind::Effect
            }
        );
        assert_eq!(
            info.location.code.function,
            FunctionId(if reentry { 1 } else { 4 })
        );
        assert_eq!(
            info.location.pc,
            test_pc(
                &vm,
                info.location.code.function.0,
                if reentry { 3 } else { 1 }
            )
        );
        vm.discard_delivery(delivery).unwrap();
        assert!(pair(&mut vm, generator).0);
        vm.heap.release_root(root).unwrap();
    }
}

fn yield_in_catch() -> Vm {
    load(package(
        vec![
            op(Opcode::LoadConst, 0, 1, 0),
            op(Opcode::Throw, 0, 0, 0),
            op(Opcode::Yield, 1, 0, 0),
            op(Opcode::Rethrow, 0, 0, 0),
            op(Opcode::Return, 0, 0, 0),
        ],
        vec![ExceptionRegion {
            protected: PcRange {
                start: Pc(1),
                end: Pc(3),
            },
            catch: Some(CatchRegion {
                range: PcRange {
                    start: Pc(3),
                    end: Pc(5),
                },
                exception: Reg(0),
            }),
            finally: None,
        }],
    ))
}

#[test]
fn catch_rethrow_survives_yield_and_gc_with_original_fault_identity() {
    let mut vm = yield_in_catch();
    let generator = call(&mut vm, 0, &[]);
    let root = vm
        .heap
        .add_root(RootOwner(9), RootKind::Host, generator)
        .unwrap();
    assert_eq!(pair(&mut vm, generator).1.as_int(), Some(41));
    assert!(vm.active.caught.data.is_empty());
    collect(&mut vm);
    let task = vm
        .start(FunctionId(2), &[generator], RootOwner(9), Context::Ordinary)
        .unwrap();
    let RunOutcome::Fault(delivery) = run(&mut vm, task) else {
        panic!("expected rethrow")
    };
    let info = vm.delivery_fault(delivery).unwrap().unwrap();
    assert_eq!(info.location.code.function, FunctionId(1));
    assert_eq!(
        info.location.pc,
        test_pc(&vm, info.location.code.function.0, 2)
    );
    assert_eq!(vm.delivery_value(delivery).unwrap().as_int(), Some(41));
    vm.heap.release_root(root).unwrap();
}

#[test]
fn generator_finally_runs_only_on_cooperative_exit_after_entry() {
    let mut p = package(
        vec![
            op(Opcode::LoadConst, 1, 2, 0),
            op(Opcode::LoadConst, 2, 3, 0),
            op(Opcode::Yield, 3, 1, 0),
            op(Opcode::Jump, 4, 0, 0),
            op(Opcode::LoadConst, 1, 2, 0),
            op(Opcode::LoadConst, 2, 3, 0),
            op(Opcode::IndexSet, 0, 2, 1),
            op(Opcode::EndFinally, 0, 0, 0),
            op(Opcode::Return, 1, 0, 0),
        ],
        vec![ExceptionRegion {
            protected: PcRange {
                start: Pc(1),
                end: Pc(5),
            },
            catch: None,
            finally: Some(PcRange {
                start: Pc(5),
                end: Pc(9),
            }),
        }],
    );
    p.constants.push(Const::Int(0));
    p.functions[1].signature = SignatureId(1);
    p.functions[0].signature = SignatureId(1);
    let Descriptor::Call(desc) = &mut p.functions[0].descriptors[0] else {
        unreachable!()
    };
    desc.arguments = Arguments::Window(RegWindow {
        start: Reg(0),
        len: 1,
    });
    let mut vm = load(p);
    let log = vm.heap.alloc_array(&[Value::int(0)]).unwrap();
    let log_root = vm.heap.add_root(RootOwner(9), RootKind::Host, log).unwrap();
    let creating = vm
        .start(FunctionId(1), &[log], RootOwner(9), Context::Ordinary)
        .unwrap();
    super::review_tests::reach(
        &mut vm,
        creating,
        |v| matches!(v.active.frames.data.last(),Some(Frame::Script(s)) if matches!(s.pending(),Some(Pending::GeneratorCapture{created:true,..}))),
    );
    vm.cancel_cooperatively(creating).unwrap();
    let RunOutcome::Fault(d) = run(&mut vm, creating) else {
        panic!()
    };
    assert_eq!(
        vm.delivery_fault(d).unwrap().unwrap().kind,
        FaultKind::Cancelled
    );
    vm.discard_delivery(d).unwrap();
    collect(&mut vm);
    assert_eq!(vm.heap.sequence_get(log, 0).unwrap().as_int(), Some(0));
    let generator = call(&mut vm, 1, &[log]);
    let root = vm
        .heap
        .add_root(RootOwner(9), RootKind::Host, generator)
        .unwrap();
    assert_eq!(pair(&mut vm, generator).1.as_int(), Some(1));
    let task = vm
        .start(FunctionId(2), &[generator], RootOwner(9), Context::Ordinary)
        .unwrap();
    super::review_tests::reach(
        &mut vm,
        task,
        |vm| matches!(vm.active.frames.data.last(), Some(Frame::Script(s)) if s.generator && s.pc == test_pc(vm, s.code.function.0, 4) && s.pending().is_none()),
    );
    vm.cancel_task(task).unwrap();
    for _ in 0..2000 {
        match vm.run_slice(task, SliceBudget::default(), || 0) {
            Ok(RunOutcome::BudgetYield(_)) => (),
            Err(VmError::Idle | VmError::UnknownTask) => break,
            other => panic!("unexpected cancellation outcome: {other:?}"),
        }
    }
    assert_eq!(vm.heap.sequence_get(log, 0).unwrap().as_int(), Some(0));
    assert!(pair(&mut vm, generator).0);
    vm.heap.release_root(root).unwrap();
    let abandoned = call(&mut vm, 1, &[log]);
    assert_eq!(pair(&mut vm, abandoned).1.as_int(), Some(1));
    collect(&mut vm);
    assert!(vm.heap.info(abandoned).is_err());
    assert_eq!(vm.heap.sequence_get(log, 0).unwrap().as_int(), Some(0));
    for entered in [false, true] {
        let generator = call(&mut vm, 1, &[log]);
        if entered {
            assert_eq!(pair(&mut vm, generator).1.as_int(), Some(1));
        }
        let task = vm
            .start(FunctionId(2), &[generator], RootOwner(9), Context::Ordinary)
            .unwrap();
        super::review_tests::reach(
            &mut vm,
            task,
            |v| matches!(v.active.frames.data.last(),Some(Frame::Script(s)) if matches!(s.pending(),Some(Pending::GeneratorRestore{part:0,index:0,..}))),
        );
        vm.cancel_cooperatively(task).unwrap();
        let RunOutcome::Fault(d) = run(&mut vm, task) else {
            panic!()
        };
        assert_eq!(
            vm.delivery_fault(d).unwrap().unwrap().kind,
            FaultKind::Cancelled
        );
        assert_eq!(
            vm.heap.sequence_get(log, 0).unwrap().as_int(),
            Some(i64::from(entered))
        );
        vm.discard_delivery(d).unwrap();
    }
    vm.heap.release_root(log_root).unwrap();
}
