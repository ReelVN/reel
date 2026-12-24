//! Shared slice helpers and binding, capture and source regressions.
use super::*;

const OWNER: RootOwner = RootOwner(17);

pub(super) fn echo_registry() -> RuntimeSupport {
    RuntimeSupport {
        host_types: Vec::new(),
        opcodes: vec![],
        capabilities: vec!["host.echo".into()],
        natives: vec![NativeSupport {
            read_only_leaf: None,
            symbol: "host::echo".into(),
            abi_version: 1,
            signature: Signature {
                parameters: vec![Parameter {
                    name: SymbolId(4),
                    ty: TypeId(1),
                    mutable: false,
                    default: None,
                }],
                rest: None,
                return_type: TypeId(1),
                effects: Effects::ALL,
                property_bag_tail: None,
            },
            required_capabilities: vec!["host.echo".into()],
        }],
    }
}

fn default_registry() -> RuntimeSupport {
    // Trusted adapter declaration independent of the package's NativeDef.
    let parameter = |name, mutable, default| Parameter {
        name: SymbolId(name),
        ty: TypeId(1),
        mutable,
        default,
    };
    RuntimeSupport {
        host_types: Vec::new(),
        opcodes: vec![],
        capabilities: vec!["host.parameter_defaults".into()],
        natives: vec![NativeSupport {
            read_only_leaf: None,
            symbol: "host::parameter_defaults".into(),
            abi_version: 1,
            signature: Signature {
                parameters: vec![
                    parameter(4, true, None),
                    parameter(14, false, Some(ParameterDefault::Function(FunctionId(1)))),
                    parameter(15, true, Some(ParameterDefault::Function(FunctionId(2)))),
                ],
                rest: Some(Parameter {
                    name: SymbolId(18),
                    ty: TypeId(0),
                    mutable: true,
                    default: None,
                }),
                return_type: TypeId(0),
                effects: Effects::ALL,
                property_bag_tail: None,
            },
            required_capabilities: vec!["host.parameter_defaults".into()],
        }],
    }
}

fn load(p: BytecodePackage, registry: RuntimeSupport) -> Vm {
    Vm::load(
        verify(p, Limits::default()).unwrap(),
        registry,
        VmLimits::default(),
        SessionEpoch(4),
    )
    .unwrap()
}

pub(super) fn tiny() -> SliceBudget {
    SliceBudget {
        instructions: 1,
        work: 1,
        allocation_bytes: 0,
        deadline_ns: None,
    }
}

pub(super) fn gc(vm: &mut Vm) {
    if vm.heap.phase() == GcPhase::Idle {
        vm.begin_collection().unwrap();
    }
    vm.gc_step(GcBudget {
        units: 1,
        ..GcBudget::default()
    })
    .unwrap();
}

pub(super) fn collect(vm: &mut Vm) {
    while vm.heap.phase() != GcPhase::Idle {
        gc(vm);
    }
    vm.begin_collection().unwrap();
    while vm.heap.phase() != GcPhase::Idle {
        gc(vm);
    }
}

pub(super) fn retry(budget: &mut SliceBudget, usage: SliceUsage) {
    budget.work = usage.required_work.max(1);
    budget.allocation_bytes = usage.required_allocation;
}

pub(super) fn reach(vm: &mut Vm, task: TaskId, goal: impl Fn(&Vm) -> bool) {
    let mut budget = tiny();
    for _ in 0..5000 {
        if goal(vm) {
            return;
        }
        let out = vm.run_slice(task, budget, || 0).unwrap();
        gc(vm);
        match out {
            RunOutcome::BudgetYield(u) => retry(&mut budget, u),
            RunOutcome::HostCall(t) => vm.respond(t, HostResponse::Ready(Value::int(42))).unwrap(),
            other => panic!("stage was not reached: {other:?}"),
        }
    }
    panic!("stage did not make bounded progress");
}

use crate::snapshot::{SnapshotBudget, SnapshotRegistry};

pub(super) fn restore(vm: Vm, task: TaskId, support: RuntimeSupport) -> (Vm, TaskId) {
    let registry = SnapshotRegistry::default();
    let mut capture = vm.snapshot_begin(&registry).unwrap();
    while !capture.step(SnapshotBudget { units: 1 }).unwrap().complete {}
    let image = capture.finish().unwrap();
    let mut restore = Vm::restore_begin(
        &image,
        vm.program().clone(),
        support,
        vm.limits,
        SessionEpoch(2),
        &registry,
    )
    .unwrap();
    while !restore.step(SnapshotBudget { units: 1 }).unwrap().complete {}
    let (vm, map) = restore.finish().unwrap();
    (vm, map.task(task).unwrap())
}

fn bound_call(script: bool) -> (Vm, TaskId, RuntimeSupport) {
    use crate::class::{ClassSlot, State};
    let mut p = fixtures::helper_native();
    p.signatures[0].parameters[0].ty = TypeId(0);
    p.functions[1].bindings[0].ty = TypeId(0);
    let mut support = echo_registry();
    support.natives[0].signature = p.signatures[0].clone();
    let mut native = p.functions[1].clone();
    native.descriptors.clear();
    native.source_map.clear();
    if script {
        native.code = vec![
            Instruction::new(Opcode::LoadConst, 1, 2, 0),
            Instruction::new(Opcode::Return, 1, 0, 0),
        ];
    } else {
        native.kind = FunctionKind::Native(NativeId(0));
        native.register_count = 0;
        native.bindings.clear();
        native.code.clear();
    }
    p.functions.push(native);
    let f = &mut p.functions[1];
    let Descriptor::Call(call) = &mut f.descriptors[0] else {
        unreachable!()
    };
    call.target = CallTarget::Register(Reg(0));
    call.arguments = Arguments::Window(RegWindow {
        start: Reg(1),
        len: 0,
    });
    let mut vm = load(p, support.clone());
    let method = if script {
        let closure = vm
            .heap
            .alloc_record(ObjectKind::Closure, &[Value::int(2)])
            .unwrap();
        let mut layout = [Value::NULL; 9];
        layout[ClassSlot::Fields as usize] = vm.heap.alloc_array(&[]).unwrap();
        let class = vm.heap.alloc_record(ObjectKind::Class, &layout).unwrap();
        let receiver = vm.heap.alloc_instance(class, 0, State::Ready).unwrap();
        vm.heap
            .alloc_record(ObjectKind::BoundScript, &[closure, receiver, Value::NULL])
            .unwrap()
    } else {
        let dict = vm.heap.alloc_dict().unwrap();
        let host = vm.heap.alloc_host(dict, &[], None).unwrap();
        vm.bind_native(host, FunctionId(2)).unwrap()
    };
    let task = vm
        .start(FunctionId(1), &[method], OWNER, Context::Ordinary)
        .unwrap();
    (vm, task, support)
}

#[test]
fn refused_call_rechecks_its_receiver_and_respects_cancellation() {
    for kind in [
        Some(FaultKind::ConstructionFailed),
        Some(FaultKind::Cancelled),
        None,
    ] {
        let (mut vm, task, support) = bound_call(kind == Some(FaultKind::ConstructionFailed));
        reach(
            &mut vm,
            task,
            |vm| matches!(vm.active.frames.data.last(),Some(Frame::Script(s)) if s.pending.is_none() && s.pc==Pc(0)),
        );
        let outcome = vm.run_slice(task, tiny(), || 0).unwrap();
        assert!(matches!(outcome,RunOutcome::BudgetYield(u) if u.instructions==0));
        let (mut vm, task) = restore(vm, task, support);
        if kind == Some(FaultKind::ConstructionFailed) {
            let Frame::Script(s) = *vm.active.frames.data.last().unwrap() else {
                unreachable!()
            };
            let method = vm.value(s.regs, 0).unwrap();
            let receiver = vm.heap.get_field(method, 1).unwrap();
            vm.heap
                .set_instance_state(receiver, crate::class::State::Failed)
                .unwrap();
        } else if kind.is_some() {
            vm.cancel_cooperatively(task).unwrap();
        } else {
            vm.cancel_task(task).unwrap();
        }
        match vm.run_slice(task, SliceBudget::default(), || 0) {
            Err(VmError::Idle) if kind.is_none() => {}
            Ok(RunOutcome::Fault(d)) => {
                let fault = vm.delivery_fault(d).unwrap().unwrap();
                assert_eq!(Some(fault.kind), kind);
                assert_eq!(fault.location.pc, Pc(0));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(vm.native_entries, 0);
    }
}

#[test]
fn interleaved_observers_keep_their_reads_after_restore_and_retirement() {
    let (mut vm, first, registry) = bound_call(false);
    let start = |vm: &mut Vm, task| {
        let RunOutcome::HostCall(ticket) =
            vm.run_slice(task, SliceBudget::default(), || 0).unwrap()
        else {
            panic!()
        };
        assert!(!vm.heap.reactive_evaluating());
        let output = vm.heap.alloc_derived(Value::NULL).unwrap();
        let cell = vm.heap.alloc_cell(Value::int(0)).unwrap();
        vm.heap.observe_model_object(cell).unwrap();
        vm.begin_reactive(
            ticket,
            output,
            false,
            Continuation {
                version: 1,
                stage: 0,
                values: &[output, cell],
                faults: FaultRetention::Preserve,
            },
        )
        .unwrap();
        vm.heap.observe_read(cell, Some(0)).unwrap();
        output
    };
    let outer = start(&mut vm, first);
    let second = vm
        .start(
            FunctionId(2),
            &[Value::int(9)],
            RootOwner(2),
            Context::Ordinary,
        )
        .unwrap();
    start(&mut vm, second);
    assert!(matches!(
        vm.start_derived(outer, OWNER),
        Err(VmError::Heap(HeapError::BindingCycle))
    ));
    collect(&mut vm);
    let (mut vm, first) = restore(vm, first, registry);
    let second = vm.active.identity.unwrap().id;
    vm.cancel_task(first).unwrap();
    assert!(matches!(
        vm.run_slice(first, SliceBudget::default(), || 0),
        Err(VmError::Idle)
    ));
    let RunOutcome::HostCall(ticket) = vm.run_slice(second, SliceBudget::default(), || 0).unwrap()
    else {
        panic!()
    };
    let retained = vm.host_continuation(ticket).unwrap();
    let (output, cell) = (retained[0], retained[1]);
    assert_eq!(
        vm.heap.observe_write(cell, Some(0)),
        Err(HeapError::BindingCycle)
    );
    vm.heap.commit_derived(output, Value::int(1)).unwrap();
    assert!(!vm.heap.derived_pending());
    let field = crate::PropertyId {
        host: output,
        field: 0,
    };
    let source = vm.heap.alloc_property_ref(field, false).unwrap();
    let fields = vm.heap.alloc_dict().unwrap();
    vm.heap
        .dict_store(fields, 0, Value::int(0), Value::int(0))
        .unwrap();
    let host = vm.heap.alloc_host(fields, &[], None).unwrap();
    vm.heap.observe_host_properties(host, 1, 0).unwrap();
    let target = crate::PropertyId { host, field: 0 };
    let binding = vm.heap.alloc_property_ref(target, true).unwrap();
    vm.heap.bind_host_property(target, source).unwrap();
    vm.heap.cell_write(cell, Value::int(2)).unwrap();
    assert!(vm.heap.next_derived().unwrap().unwrap().same_bits(output));

    let refresh = vm.start_derived(output, OWNER).unwrap();
    let RunOutcome::HostCall(entry) = vm.run_slice(refresh, SliceBudget::default(), || 0).unwrap()
    else {
        panic!()
    };
    vm.heap.unbind_property(binding).unwrap();
    let resume = Continuation {
        version: 1,
        stage: 0,
        values: &[output, cell],
        faults: FaultRetention::Preserve,
    };
    let oversized = vec![Value::NULL; vm.limits.max_continuation_values as usize + 1];
    assert!(matches!(
        vm.begin_reactive(
            entry,
            output,
            false,
            Continuation {
                values: &oversized,
                ..resume
            }
        ),
        Err(VmError::Limit)
    ));
    assert!(matches!(
        vm.start_derived(output, OWNER),
        Err(VmError::Heap(HeapError::BindingCycle))
    ));
    vm.begin_reactive(entry, output, false, resume).unwrap();
    vm.heap.observe_read(cell, Some(0)).unwrap();
    vm.heap.commit_derived(output, Value::int(2)).unwrap();
    assert_eq!(vm.heap.host_property(field).unwrap().as_int(), Some(1));
    vm.heap.cell_write(cell, Value::int(3)).unwrap();
    assert!(vm.heap.next_derived().unwrap().is_none());
}

#[test]
fn restore_bound_native_call_while_another_task_is_selected() {
    let (mut vm, task, support) = bound_call(false);
    reach(&mut vm, task, |v| {
        matches!(v.active.frames.data.last(), Some(Frame::Native(_)))
    });
    vm.start(fixtures::ENTRY, &[], RootOwner(2), Context::Ordinary)
        .unwrap();
    collect(&mut vm);
    let (mut vm, task) = restore(vm, task, support);
    let RunOutcome::HostCall(ticket) = vm.run_slice(task, SliceBudget::default(), || 0).unwrap()
    else {
        panic!()
    };
    assert_eq!(ticket.task, task);
    let args = vm.host_arguments(ticket).unwrap();
    assert_eq!(args.len(), 1);
    assert_eq!(vm.heap.info(args[0]).unwrap().kind, ObjectKind::Host);
    vm.respond(ticket, HostResponse::Ready(Value::int(42)))
        .unwrap();
    let RunOutcome::Returned(d) = vm.run_slice(task, SliceBudget::default(), || 0).unwrap() else {
        panic!()
    };
    assert_eq!(vm.delivery_value(d).unwrap().as_int(), Some(42));
}

#[test]
fn named_native_arguments_survive_gc_restore_and_retry_in_source_order() {
    let mut p = fixtures::helper_native();
    let mut signature = p.signatures[0].clone();
    signature.parameters = (0..4)
        .map(|i| Parameter {
            name: SymbolId([4, 12, 13, 9][i]),
            ty: TypeId(0),
            mutable: false,
            default: (i == 1).then_some(ParameterDefault::Constant(ConstId(2))),
        })
        .collect();
    let mut support = echo_registry();
    support.natives[0].signature = signature.clone();
    p.signatures[0] = signature;
    p.functions.truncate(1);
    let f = &mut p.functions[0];
    f.register_count = 4;
    f.source_map.clear();
    f.code = vec![
        Instruction::new(Opcode::LoadConst, 0, 1, 0),
        Instruction::new(Opcode::LoadConst, 1, 0, 0),
        Instruction::new(Opcode::LoadConst, 2, 2, 0),
        Instruction::new(Opcode::Call, 3, 0, 0),
        Instruction::new(Opcode::Return, 3, 0, 0),
    ];
    f.descriptors = vec![Descriptor::Call(CallDesc {
        contract: None,
        target: CallTarget::Native(NativeId(0)),
        arguments: Arguments::Window(RegWindow {
            start: Reg(0),
            len: 3,
        }),
        names: vec![
            NamedArg {
                offset: 1,
                name: SymbolId(9),
            },
            NamedArg {
                offset: 2,
                name: SymbolId(13),
            },
        ],
    })];
    let template = p;
    for uninitialized in [false, true] {
        let mut p = template.clone();
        let mut support = support.clone();
        if uninitialized {
            p.signatures[0].parameters[3].ty = TypeId(1);
            support.natives[0].signature = p.signatures[0].clone();
            p.functions[0].code[2] = Instruction::new(Opcode::Clear, 2, 0, 0);
        }
        let mut vm = load(p, support.clone());
        let task = vm
            .start(fixtures::ENTRY, &[], OWNER, Context::Ordinary)
            .unwrap();
        if uninitialized {
            let RunOutcome::Fault(d) = vm.run_slice(task, SliceBudget::default(), || 0).unwrap()
            else {
                panic!()
            };
            let info = vm.delivery_fault(d).unwrap().unwrap();
            assert_eq!(info.kind, FaultKind::Uninitialized);
            assert_eq!(info.location.pc, test_pc(&vm, 0, 3));
            continue;
        }
        reach(
            &mut vm,
            task,
            |vm| matches!(vm.active.frames.data.last(),Some(Frame::Native(n)) if vm.is_initialized(n.bound,0) && !vm.is_initialized(n.bound,2)),
        );
        collect(&mut vm);
        let (mut vm, task) = restore(vm, task, support);
        let RunOutcome::HostCall(ticket) =
            vm.run_slice(task, SliceBudget::default(), || 0).unwrap()
        else {
            panic!()
        };
        assert_eq!(
            vm.run_slice(task, tiny(), || 0).unwrap(),
            RunOutcome::HostCall(ticket)
        );
        assert_eq!(
            vm.host_arguments(ticket)
                .unwrap()
                .iter()
                .map(|v| v.as_int())
                .collect::<Vec<_>>(),
            [Some(41), Some(1), Some(1), None]
        );
        assert_eq!(
            vm.host_provided_arguments(ticket)
                .unwrap()
                .iter()
                .map(|(i, v)| (i, v.as_int()))
                .collect::<Vec<_>>(),
            [(0, Some(41)), (3, None), (2, Some(1))]
        );
        vm.respond(ticket, HostResponse::Ready(Value::int(42)))
            .unwrap();
        assert!(matches!(
            vm.respond(ticket, HostResponse::Ready(Value::int(99))),
            Err(VmError::InvalidTicket)
        ));
        let RunOutcome::Returned(d) = vm.run_slice(task, SliceBudget::default(), || 0).unwrap()
        else {
            panic!()
        };
        assert_eq!(vm.delivery_value(d).unwrap().as_int(), Some(42));
    }
}

#[test]
fn rejected_iterator_advance_preserves_the_element_and_location() {
    let mut p = fixtures::helper_native();
    p.natives.clear();
    p.capabilities.clear();
    p.signatures.truncate(1);
    p.signatures[0].parameters.clear();
    p.signatures[0].return_type = TypeId(0);
    p.functions.truncate(1);
    p.constants = vec![Const::Int(0), Const::Int(1), Const::Int(37), Const::Null];
    let op = Instruction::new;
    let code = vec![
        op(Opcode::LoadConst, 0, 2, 0),
        op(Opcode::MakeRangeInclusive, 1, 0, 0),
        op(Opcode::IterInit, 2, 1, 0),
        op(Opcode::IterAdvance, 3, 2, 4),
        op(Opcode::IterAdvance, 3, 2, 5),
        op(Opcode::BranchBool, 3, 6, 7),
        op(Opcode::Return, 4, 0, 0),
        op(Opcode::Return, 5, 0, 0),
    ];
    let f = &mut p.functions[0];
    f.signature = SignatureId(0);
    f.register_count = 6;
    f.bindings.clear();
    f.descriptors.clear();
    f.regions.clear();
    f.source_map.clear();
    f.code = code;
    let mut vm = load(p, RuntimeSupport::default());
    let task = vm
        .start(fixtures::ENTRY, &[], OWNER, Context::Ordinary)
        .unwrap();
    let setup = SliceBudget {
        instructions: 3,
        ..Default::default()
    };
    let RunOutcome::BudgetYield(stopped) = vm.run_slice(task, setup, || 0).unwrap() else {
        panic!()
    };
    let pc = vm.task_location(task).unwrap().unwrap().pc;
    let short = SliceBudget {
        work: stopped.required_work - 1,
        ..tiny()
    };
    let RunOutcome::BudgetYield(retry) = vm.run_slice(task, short, || 0).unwrap() else {
        panic!()
    };
    assert_eq!(retry.required_work, stopped.required_work);
    assert_eq!(retry.instructions, 0);
    assert_eq!(vm.task_location(task).unwrap().unwrap().pc, pc);
    collect(&mut vm);
    let RunOutcome::Returned(d) = vm.run_slice(task, SliceBudget::default(), || 0).unwrap() else {
        panic!()
    };
    assert_eq!(vm.delivery_value(d).unwrap().as_int(), Some(37));
}

fn lexical_defaults() -> BytecodePackage {
    let mut p = fixtures::native_parameter_defaults();
    let path = p.symbols.len() as u32;
    p.symbols.push("game::defaults".into());
    p.modules.push(ModuleDef {
        path: SymbolId(path),
        imports: vec![],
        exports: vec![],
        globals: vec![],
        initializer: None,
    });
    for f in &mut p.functions[1..] {
        f.module = ModuleId(1);
    }
    p
}

#[test]
fn cross_module_value_default_fault_has_lexical_code_source_and_stack_module_before_native_entry() {
    let mut p = lexical_defaults();
    let mut registry = default_registry();
    registry.natives[0].signature.parameters[0].mutable = false;
    for signature in [1, 2, 3] {
        p.signatures[signature].parameters[0].mutable = false;
    }
    for function in [1, 2] {
        p.functions[function].bindings[0].mutable = false;
        p.functions[function].bindings[0].storage = BindingStorage::Value(Reg(0));
    }
    p.functions[2].bindings[1].storage = BindingStorage::Value(Reg(1));
    p.functions[3].captures = vec![CaptureKind::Value];
    p.functions[3].code = vec![
        Instruction::new(Opcode::CaptureRead, 0, 0, 0),
        Instruction::new(Opcode::Return, 0, 0, 0),
    ];
    let path = p.symbols.len() as u32;
    p.symbols.push("defaults.aside".into());
    p.sources.push(SourceFile {
        path: SymbolId(path),
        text: "throw 41;".into(),
    });
    p.functions[1].code = vec![
        Instruction::new(Opcode::LoadConst, 1, 1, 0),
        Instruction::new(Opcode::Throw, 1, 0, 0),
    ];
    let source = SourceSpan {
        file: SourceId(1),
        start: 0,
        end: 9,
    };
    p.functions[1].source_map = vec![SourceMapEntry {
        pc: Pc(1),
        span: source,
    }];
    let mut vm = load(p, registry);
    assert!(!vm.native_parameters.data[0].needs_cells);
    let task = vm
        .start(fixtures::ENTRY, &[], OWNER, Context::Ordinary)
        .unwrap();
    let mut budget = tiny();
    let mut delivery = None;
    for _ in 0..5000 {
        let out = vm.run_slice(task, budget, || 0).unwrap();
        gc(&mut vm);
        match out {
            RunOutcome::BudgetYield(u) => retry(&mut budget, u),
            RunOutcome::Fault(d) => {
                delivery = Some(d);
                break;
            }
            other => panic!("{other:?}"),
        }
    }
    let d = delivery.unwrap();
    collect(&mut vm);
    let info = vm.delivery_fault(d).unwrap().unwrap();
    assert_eq!(info.kind, FaultKind::Thrown);
    assert_eq!(info.location.code.function, FunctionId(1));
    assert_eq!(
        info.location.pc,
        test_pc(&vm, info.location.code.function.0, 1)
    );
    assert_eq!(info.location.source, Some(source));
    let mut stack = vm.heap.fault_stack(info.id).unwrap();
    let default = stack.next(&vm.heap).unwrap().unwrap();
    assert_eq!(default.module, ModuleInstanceId(1));
    assert_eq!(default.location, info.location);
    let native = stack.next(&vm.heap).unwrap().unwrap();
    assert_eq!(native.module, ModuleInstanceId(0));
    assert!(matches!(native.kind, StackFrameKind::Native { .. }));
    assert_eq!(
        stack.next(&vm.heap).unwrap().unwrap().module,
        ModuleInstanceId(0)
    );
    assert!(stack.next(&vm.heap).unwrap().is_none());
    assert_eq!(vm.native_entries, 0);
    assert_eq!(vm.delivery_value(d).unwrap().as_int(), Some(41));
    vm.discard_delivery(d).unwrap();
    collect(&mut vm);
    assert_eq!(vm.heap.stats().live_objects, 0);
}

#[test]
fn explicit_local_reusing_a_parameter_starts_uninitialized() {
    let mut p = fixtures::helper_native();
    let Descriptor::Call(call) = &mut p.functions[0].descriptors[0] else {
        unreachable!()
    };
    call.names.push(NamedArg {
        name: SymbolId(4),
        offset: 0,
    });
    let helper = &mut p.functions[1];
    helper.bindings[0].initialization = BindingInitialization::Explicit;
    helper.code[0] = Instruction::new(Opcode::BindRead, 1, 0, 0);
    let mut vm = load(p, echo_registry());
    let task = vm
        .start(fixtures::ENTRY, &[], OWNER, Context::Ordinary)
        .unwrap();
    let RunOutcome::Fault(id) = vm.run_slice(task, SliceBudget::default(), || 0).unwrap() else {
        panic!("exposed a parameter through an uninitialized local");
    };
    assert_eq!(
        vm.delivery_fault(id).unwrap().unwrap().kind,
        FaultKind::Uninitialized
    );
}

#[test]
fn only_unchanged_positional_arguments_share_the_stack_suffix() {
    for (named, overwrite, limit, expected) in [
        (false, false, 10, Some(41)),
        (true, false, 10, None),
        (false, true, 10, None),
        (false, true, 11, Some(41)),
    ] {
        let mut p = fixtures::helper_native();
        let main = &mut p.functions[0];
        main.register_count = 2;
        main.code[0].operands[0] = 1;
        main.code[1].operands[0] = 0;
        let Descriptor::Call(call) = &mut main.descriptors[0] else {
            unreachable!()
        };
        call.arguments = Arguments::Window(RegWindow {
            start: Reg(1),
            len: 1,
        });
        if named {
            call.names.push(NamedArg {
                offset: 0,
                name: SymbolId(4),
            });
        }
        let helper = &mut p.functions[1];
        helper.register_count = 1;
        helper.code = vec![Instruction::new(Opcode::Return, 0, 0, 0)];
        if overwrite {
            helper
                .code
                .insert(0, Instruction::new(Opcode::LoadConst, 0, 2, 0));
        }
        let mut vm = load(p, echo_registry());
        // Six slots in the caller. The callee needs four more with sharing,
        // or five if its register could clobber the caller's argument.
        vm.limits.max_stack_values = limit;
        let task = vm
            .start(fixtures::ENTRY, &[], OWNER, Context::Ordinary)
            .unwrap();
        match (
            expected,
            vm.run_slice(task, SliceBudget::default(), || 0).unwrap(),
        ) {
            (Some(n), RunOutcome::Returned(id)) => {
                assert_eq!(vm.delivery_value(id).unwrap().as_int(), Some(n));
            }
            (None, RunOutcome::Fault(id)) => {
                assert_eq!(
                    vm.delivery_fault(id).unwrap().unwrap().kind,
                    FaultKind::Resource
                );
            }
            other => panic!("{other:?}"),
        }
    }
}

#[test]
fn a_parked_capture_survives_restore_gc_and_owner_exit() {
    for cancel in [false, true] {
        let mut package = fixtures::cell_closures();
        // Return the binding after a second task has called the closure.
        package.functions[0].code[6] = Instruction::new(Opcode::Return, 0, 0, 0);
        let mut vm = load(package, RuntimeSupport::default());
        let owner = vm
            .start(fixtures::ENTRY, &[], OWNER, Context::Ordinary)
            .unwrap();
        reach(&mut vm, owner, |vm| {
            matches!(vm.active.frames.data.last(), Some(Frame::Script(s))
            if vm.is_initialized(s.regs, 2))
        });
        collect(&mut vm);
        let (mut vm, owner) = restore(vm, owner, RuntimeSupport::default());
        let Frame::Script(frame) = vm.active.frames.data[0] else {
            unreachable!()
        };
        let closure = vm.value(frame.regs, 2).unwrap();
        let root = vm
            .heap
            .add_root(RootOwner(18), RootKind::Host, closure)
            .unwrap();
        let run = |vm: &mut Vm, id, expected| {
            let RunOutcome::Returned(delivery) =
                vm.run_slice(id, SliceBudget::default(), || 0).unwrap()
            else {
                panic!("expected a return")
            };
            assert_eq!(
                vm.delivery_value(delivery).unwrap().as_int(),
                Some(expected)
            );
            vm.discard_delivery(delivery).unwrap();
        };
        let call = |vm: &mut Vm, expected| {
            let task = vm
                .start_closure(closure, &[], RootOwner(18), Context::Ordinary)
                .unwrap();
            run(vm, task, expected);
        };
        call(&mut vm, 42);
        collect(&mut vm);
        if cancel {
            vm.cancel_task(owner).unwrap();
            assert!(matches!(
                vm.run_slice(owner, SliceBudget::default(), || 0),
                Err(VmError::Idle)
            ));
        } else {
            run(&mut vm, owner, 42);
        }
        collect(&mut vm);
        call(&mut vm, 43);
        vm.heap.release_root(root).unwrap();
        collect(&mut vm);
        assert_eq!(vm.heap.stats().live_objects, 0);
    }
}

#[test]
fn cross_module_default_keeps_shared_binder_cells_and_lexical_local_cells_in_its_captures() {
    let mut p = lexical_defaults();
    let local_name = p.symbols.len() as u32;
    p.symbols.push("local".into());
    let z = &mut p.functions[2];
    z.bindings.push(BindingDef {
        name: SymbolId(local_name),
        ty: TypeId(1),
        mutable: true,
        storage: BindingStorage::Cell(Reg(2)),
        initialization: BindingInitialization::Explicit,
    });
    z.code.splice(
        4..4,
        [
            Instruction::new(Opcode::CellNew, 2, 0, 0),
            Instruction::new(Opcode::LoadConst, 3, 2, 0),
            Instruction::new(Opcode::BindInit, 2, 3, 0),
        ],
    );
    let Descriptor::Closure { captures, .. } = &mut z.descriptors[0] else {
        panic!()
    };
    captures.push(CaptureSource::Binding(BindingId(2)));
    let read = &mut p.functions[3];
    read.register_count = 4;
    read.captures.push(CaptureKind::Cell);
    read.code = vec![
        Instruction::new(Opcode::CaptureRead, 0, 0, 0),
        Instruction::new(Opcode::CellRead, 1, 0, 0),
        Instruction::new(Opcode::CaptureRead, 2, 1, 0),
        Instruction::new(Opcode::CellRead, 3, 2, 0),
        Instruction::new(Opcode::Add, 1, 1, 3),
        Instruction::new(Opcode::Return, 1, 0, 0),
    ];
    let mut vm = load(p, default_registry());
    let task = vm
        .start(fixtures::ENTRY, &[], OWNER, Context::Ordinary)
        .unwrap();
    reach(
        &mut vm,
        task,
        |v| matches!(v.active.frames.data.last(), Some(Frame::Script(s)) if s.code.function == FunctionId(3) && s.pending.is_none()),
    );
    let Frame::Script(read) = *vm.active.frames.data.last().unwrap() else {
        panic!()
    };
    let Frame::Script(default) = vm.active.frames.data[vm.active.frames.data.len() - 2] else {
        panic!()
    };
    assert_eq!(
        (default.module, default.parameter_module),
        (ModuleInstanceId(1), ModuleInstanceId(0))
    );
    let closure = vm.value(read.env, 0).unwrap();
    assert_eq!(vm.closure_function(closure).unwrap(), read.code.function);
    let shared = vm.heap.get_field(closure, 1).unwrap();
    let local = vm.heap.get_field(closure, 2).unwrap();
    let native = vm
        .active
        .frames
        .data
        .iter()
        .find_map(|f| match f {
            Frame::Native(n) => Some(*n),
            _ => None,
        })
        .unwrap();
    assert!(shared.same_bits(vm.value(native.bindings.unwrap(), 1).unwrap()));
    for (cell, module, expected) in [(shared, ModuleId(0), 42), (local, ModuleId(1), 1)] {
        let info = vm.heap.cell_info(cell).unwrap();
        assert_eq!(info.contract.module, module);
        assert_eq!(
            info.contract.code_version,
            vm.program.package().content_version
        );
        assert_eq!(
            info.contract.module_version,
            vm.program.package().content_version
        );
        assert_eq!(vm.read_upvalue(cell).unwrap().as_int(), Some(expected));
    }
    let mut budget = tiny();
    let mut delivery = None;
    for _ in 0..5000 {
        let out = vm.run_slice(task, budget, || 0).unwrap();
        gc(&mut vm);
        match out {
            RunOutcome::BudgetYield(u) => retry(&mut budget, u),
            RunOutcome::HostCall(t) => {
                let arguments = vm.host_arguments(t).unwrap();
                assert_eq!(
                    arguments[..3]
                        .iter()
                        .map(|v| v.as_int().unwrap())
                        .collect::<Vec<_>>(),
                    [43, 42, 43]
                );
                vm.respond(t, HostResponse::Pending(t.wait_id())).unwrap();
            }
            RunOutcome::Waiting(w) => {
                collect(&mut vm);
                vm.complete(w, Completion::Ready(Value::NULL)).unwrap();
            }
            RunOutcome::Returned(d) => {
                delivery = Some(d);
                break;
            }
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(vm.native_entries, 1);
    vm.discard_delivery(delivery.unwrap()).unwrap();
    collect(&mut vm);
    assert!(vm.heap.cell_info(shared).is_err());
    assert!(vm.heap.cell_info(local).is_err());
    assert_eq!(vm.heap.stats().live_objects, 0);
    assert_eq!(vm.active.stack.len(), 0);
}
