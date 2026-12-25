use aside_vm::{bytecode::*, executor::*, *};
const OWNER: RootOwner = RootOwner(17);
fn support(p: &BytecodePackage) -> RuntimeSupport {
    if p.natives.is_empty() {
        return RuntimeSupport::default();
    }
    // This fixture adapter is declared independently of package native metadata.
    // Its fixed fixture symbol/type table is Any=0, Int=1, x=4.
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
fn vm(p: BytecodePackage) -> Vm {
    let registry = support(&p);
    Vm::load(
        verify(p, Limits::default()).unwrap(),
        registry,
        VmLimits::default(),
        SessionEpoch(4),
    )
    .unwrap()
}
fn gc(vm: &mut Vm) {
    if vm.heap().phase() == GcPhase::Idle {
        vm.begin_collection().unwrap();
    }
    vm.gc_step(GcBudget {
        units: 1,
        ..vm.heap().gc_budget()
    })
    .unwrap();
}
fn collect(vm: &mut Vm) {
    while vm.heap().phase() != GcPhase::Idle {
        gc(vm);
    }
    vm.begin_collection().unwrap();
    while vm.heap().phase() != GcPhase::Idle {
        gc(vm);
    }
}
fn slice(vm: &mut Vm) -> RunOutcome {
    vm.run_slice(
        vm.task_id().unwrap(),
        SliceBudget {
            instructions: 1,
            ..SliceBudget::default()
        },
        || 0,
    )
    .unwrap()
}
fn finish(vm: &mut Vm) -> DeliveryId {
    for _ in 0..10000 {
        let out = slice(vm);
        gc(vm);
        match out {
            RunOutcome::Returned(id) => return id,
            RunOutcome::BudgetYield(_) => {}
            other => panic!("{other:?}"),
        }
    }
    panic!("did not finish")
}

#[test]
fn same_shared_helper_fixture_ready_pending_with_budget_one_and_gc() {
    for completion in fixtures::ECHO_COMPLETIONS {
        let mut v = vm(fixtures::helper_native());
        v.start(fixtures::ENTRY, &[], OWNER, Context::Ordinary)
            .unwrap();
        let mut entries = 0;
        let mut wait = None;
        let result = loop {
            let out = slice(&mut v);
            gc(&mut v);
            match out {
                RunOutcome::BudgetYield(_) => {}
                RunOutcome::HostCall(t) => {
                    entries += 1;
                    assert_eq!(
                        v.host_arguments(t).unwrap()[0].as_int(),
                        Some(fixtures::ECHO_ARGUMENT)
                    );
                    if completion == fixtures::EchoCompletion::Ready {
                        v.respond(t, HostResponse::Ready(Value::int(fixtures::ECHO_RESULT)))
                            .unwrap();
                    } else {
                        let w = t.wait_id();
                        v.respond(t, HostResponse::Pending(w)).unwrap();
                        wait = Some(w);
                    }
                    assert!(matches!(
                        v.respond(t, HostResponse::Ready(Value::NULL)),
                        Err(VmError::InvalidTicket)
                    ));
                }
                RunOutcome::Waiting(w) => {
                    assert_eq!(wait, Some(w));
                    for _ in 0..3 {
                        collect(&mut v);
                    }
                    v.complete(w, Completion::Ready(Value::int(fixtures::ECHO_RESULT)))
                        .unwrap();
                    assert!(matches!(
                        v.complete(w, Completion::Ready(Value::NULL)),
                        Err(VmError::InvalidWait)
                    ));
                }
                RunOutcome::Returned(id) => break id,
                other => panic!("{other:?}"),
            }
        };
        assert_eq!(
            v.delivery_value(result).unwrap().as_int(),
            Some(fixtures::ECHO_RESULT)
        );
        assert_eq!(entries, 1);
        assert_eq!(v.stats().native_entries, 1);
        assert_eq!(v.stats().frames, 0);
        v.discard_delivery(result).unwrap();
        assert!(matches!(
            v.delivery_value(result),
            Err(VmError::InvalidDelivery)
        ));
    }
}

#[test]
fn bare_delivery_stays_rooted_and_wait_arguments_survive_collections() {
    let mut p = fixtures::helper_native();
    p.signatures[0].parameters[0].ty = TypeId(0);
    p.signatures[0].return_type = TypeId(0);
    p.signatures[1].return_type = TypeId(0);
    p.functions[1].bindings[0].ty = TypeId(0);
    p.constants[1] = Const::Utf8("rooted argument".into());
    let mut adapter = support(&p);
    // This separate host adapter explicitly accepts/returns Any for rooting tests.
    adapter.natives[0].signature.parameters[0].ty = TypeId(0);
    adapter.natives[0].signature.return_type = TypeId(0);
    let mut v = Vm::load(
        verify(p, Limits::default()).unwrap(),
        adapter,
        VmLimits::default(),
        SessionEpoch(4),
    )
    .unwrap();
    v.start(fixtures::ENTRY, &[], OWNER, Context::Ordinary)
        .unwrap();
    let (ticket, arg) = loop {
        match slice(&mut v) {
            RunOutcome::BudgetYield(_) => {}
            RunOutcome::HostCall(t) => break (t, v.host_arguments(t).unwrap()[0]),
            other => panic!("{other:?}"),
        }
    };
    let handle = v.heap().handle(arg).unwrap();
    v.respond(ticket, HostResponse::Pending(ticket.wait_id()))
        .unwrap();
    for _ in 0..3 {
        collect(&mut v);
    }
    assert!(v.heap().import_handle(handle).is_ok());
    v.complete(ticket.wait_id(), Completion::Ready(arg))
        .unwrap();
    let result = finish(&mut v);
    let raw = v.delivery_value(result).unwrap();
    for _ in 0..3 {
        collect(&mut v);
    }
    assert!(v.heap().info(raw).is_ok());
    v.discard_delivery(result).unwrap();
    // Constant storage remains rooted for the program lifetime. Check a fresh host result instead.
    v.start(fixtures::ENTRY, &[], OWNER, Context::Ordinary)
        .unwrap();
    let ticket = loop {
        match slice(&mut v) {
            RunOutcome::HostCall(t) => break t,
            RunOutcome::BudgetYield(_) => {}
            o => panic!("{o:?}"),
        }
    };
    let result = v.heap_mut().alloc_array(&[Value::int(7)]).unwrap();
    v.respond(ticket, HostResponse::Ready(result)).unwrap();
    let id = finish(&mut v);
    let raw = v.delivery_value(id).unwrap();
    collect(&mut v);
    assert_eq!(v.heap().get_field(raw, 0).unwrap().as_int(), Some(7));
    v.discard_delivery(id).unwrap();
    collect(&mut v);
    assert!(v.heap().info(raw).is_err());
}

fn with_callback(mut p: BytecodePackage, throw: bool) -> BytecodePackage {
    let mut callback = fixtures::exception_regions().functions.remove(0);
    callback.regions.clear();
    callback.source_map.clear();
    callback.code = vec![
        Instruction::new(Opcode::LoadConst, 0, 1, 0),
        Instruction::new(if throw { Opcode::Throw } else { Opcode::Return }, 0, 0, 0),
    ];
    callback.signature = SignatureId(1);
    let callback_id = FunctionId(p.functions.len() as u32 + 1);
    let mut factory = callback.clone();
    factory.code = vec![
        Instruction::new(Opcode::MakeClosure, 0, 0, 0),
        Instruction::new(Opcode::Return, 0, 0, 0),
    ];
    factory.descriptors = vec![Descriptor::Closure {
        function: callback_id,
        captures: vec![],
    }];
    factory.signature = SignatureId(p.signatures.len() as u32);
    p.signatures.push(Signature {
        parameters: vec![],
        rest: None,
        return_type: TypeId(0),
        effects: Effects::ALL,
        property_bag_tail: None,
    });
    p.functions.push(factory);
    p.functions.push(callback);
    p
}

fn loop_program(iterations: i64) -> BytecodePackage {
    let mut p = fixtures::exception_regions();
    let f = &mut p.functions[0];
    f.regions.clear();
    f.source_map.clear();
    f.register_count = 4;
    p.constants = vec![Const::Int(0), Const::Int(1), Const::Int(iterations)];
    f.code = vec![
        Instruction::new(Opcode::LoadConst, 0, 0, 0),
        Instruction::new(Opcode::LoadConst, 1, 1, 0),
        Instruction::new(Opcode::LoadConst, 2, 2, 0),
        Instruction::new(Opcode::Add, 0, 0, 1),
        Instruction::new(Opcode::Ge, 3, 0, 2),
        Instruction::new(Opcode::BranchBool, 3, 3, 0),
        Instruction::new(Opcode::Return, 0, 0, 0),
    ];
    p
}

fn finally_program(nested_in_cleanup: bool) -> BytecodePackage {
    let mut p = fixtures::exception_regions();
    p.constants.push(Const::Int(0));
    p.modules[0].globals.push(GlobalDef {
        name: SymbolId(9),
        ty: TypeId(1),
        mutable: true,
        linked_function: None,
    });
    let f = &mut p.functions[0];
    f.register_count = 3;
    f.source_map.clear();
    f.descriptors = vec![Descriptor::Global {
        module: ModuleId(0),
        global: GlobalId(0),
    }];
    let i = Instruction::new;
    f.code = vec![
        i(Opcode::LoadConst, 0, 3, 0),
        i(Opcode::GlobalInit, 0, 0, 0),
        i(Opcode::LoadConst, 1, 2, 0),
        i(Opcode::LoadConst, 2, 1, 0),
        i(Opcode::Throw, 2, 0, 0),
        i(Opcode::GlobalRead, 0, 0, 0),
        i(Opcode::Add, 0, 0, 1),
        i(Opcode::GlobalWrite, 0, 0, 0),
        i(Opcode::EndFinally, 0, 0, 0),
        i(Opcode::GlobalRead, 0, 0, 0),
        i(Opcode::Add, 0, 0, 1),
        i(Opcode::GlobalWrite, 0, 0, 0),
        i(Opcode::EndFinally, 1, 0, 0),
        i(Opcode::Return, 0, 0, 0),
    ];
    f.regions = vec![
        ExceptionRegion {
            protected: PcRange {
                start: Pc(3),
                end: Pc(5),
            },
            catch: None,
            finally: Some(PcRange {
                start: Pc(5),
                end: Pc(9),
            }),
        },
        ExceptionRegion {
            protected: PcRange {
                start: Pc(0),
                end: Pc(9),
            },
            catch: None,
            finally: Some(PcRange {
                start: Pc(9),
                end: Pc(13),
            }),
        },
    ];
    if nested_in_cleanup {
        // Leave from a try nested INSIDE outer finally must preserve the pending throw.
        f.code = vec![
            i(Opcode::LoadConst, 0, 3, 0),
            i(Opcode::GlobalInit, 0, 0, 0),
            i(Opcode::LoadConst, 1, 2, 0),
            i(Opcode::LoadConst, 2, 1, 0),
            i(Opcode::Throw, 2, 0, 0),
            i(Opcode::Leave, 10, 0, 0),
            i(Opcode::GlobalRead, 0, 0, 0),
            i(Opcode::Add, 0, 0, 1),
            i(Opcode::GlobalWrite, 0, 0, 0),
            i(Opcode::EndFinally, 0, 0, 0),
            i(Opcode::GlobalRead, 0, 0, 0),
            i(Opcode::Add, 0, 0, 1),
            i(Opcode::GlobalWrite, 0, 0, 0),
            i(Opcode::EndFinally, 1, 0, 0),
            i(Opcode::Return, 0, 0, 0),
        ];
        f.regions = vec![
            ExceptionRegion {
                protected: PcRange {
                    start: Pc(5),
                    end: Pc(6),
                },
                catch: None,
                finally: Some(PcRange {
                    start: Pc(6),
                    end: Pc(10),
                }),
            },
            ExceptionRegion {
                protected: PcRange {
                    start: Pc(0),
                    end: Pc(5),
                },
                catch: None,
                finally: Some(PcRange {
                    start: Pc(5),
                    end: Pc(14),
                }),
            },
        ];
    }
    let mut observer = f.clone();
    observer.regions.clear();
    observer.code = vec![i(Opcode::GlobalRead, 0, 0, 0), i(Opcode::Return, 0, 0, 0)];
    p.functions.push(observer);
    p
}

fn binary_program(op: Opcode) -> BytecodePackage {
    let mut p = fixtures::exception_regions();
    p.signatures[0].parameters = vec![
        Parameter {
            name: SymbolId(4),
            ty: TypeId(0),
            mutable: false,
            default: None,
        },
        Parameter {
            name: SymbolId(9),
            ty: TypeId(0),
            mutable: false,
            default: None,
        },
    ];
    let f = &mut p.functions[0];
    f.regions.clear();
    f.source_map.clear();
    f.register_count = 3;
    f.code = vec![
        Instruction::new(op, 2, 0, 1),
        Instruction::new(Opcode::Return, 2, 0, 0),
    ];
    p
}
#[test]
fn exact_mixed_numbers_nan_strict_bool_and_checked_overflow() {
    for (op, a, b, expected) in [
        (
            Opcode::Eq,
            Const::Int(9_007_199_254_740_993),
            Value::float(9_007_199_254_740_992.0),
            Some(false),
        ),
        (
            Opcode::Gt,
            Const::Int(i64::MAX),
            Value::float(9_223_372_036_854_775_808.0),
            Some(false),
        ),
        (Opcode::Eq, Const::Int(0), Value::float(-0.0), Some(true)),
        (
            Opcode::Eq,
            Const::FloatBits(f64::NAN.to_bits()),
            Value::float(f64::NAN),
            Some(false),
        ),
        (Opcode::Eq, Const::Bool(true), Value::int(1), Some(false)),
        (Opcode::Add, Const::Int(i64::MAX), Value::int(1), None),
        (Opcode::Div, Const::Int(i64::MIN), Value::int(-1), None),
    ] {
        let mut v = vm(binary_program(op));
        let a = match a {
            Const::Int(n) => v.heap_mut().int(n).unwrap(),
            Const::FloatBits(bits) => Value::float(f64::from_bits(bits)),
            Const::Bool(b) => Value::bool(b),
            _ => unreachable!(),
        };
        v.start(fixtures::ENTRY, &[a, b], OWNER, Context::Ordinary)
            .unwrap();
        loop {
            match slice(&mut v) {
                RunOutcome::BudgetYield(_) => {}
                RunOutcome::Returned(id) => {
                    assert_eq!(
                        v.delivery_value(id).unwrap().as_bool(),
                        Some(expected.unwrap())
                    );
                    break;
                }
                RunOutcome::Fault(id) => {
                    assert!(expected.is_none());
                    assert_eq!(
                        v.delivery_fault(id).unwrap().unwrap().kind,
                        FaultKind::Overflow
                    );
                    break;
                }
                o => panic!("{o:?}"),
            }
        }
    }
    let mut p = binary_program(Opcode::Eq);
    p.functions[0].code = vec![
        Instruction::new(Opcode::BranchBool, 0, 1, 0),
        Instruction::new(Opcode::Return, 0, 0, 0),
    ];
    let mut v = vm(p);
    v.start(
        fixtures::ENTRY,
        &[Value::int(1), Value::NULL],
        OWNER,
        Context::Ordinary,
    )
    .unwrap();
    loop {
        match slice(&mut v) {
            RunOutcome::BudgetYield(_) => {}
            RunOutcome::Fault(id) => {
                assert_eq!(v.delivery_fault(id).unwrap().unwrap().kind, FaultKind::Type);
                break;
            }
            o => panic!("{o:?}"),
        }
    }
}

fn task_slice(v: &mut Vm, task: TaskId) -> RunOutcome {
    let out = v
        .run_slice(
            task,
            SliceBudget {
                instructions: 1,
                ..SliceBudget::default()
            },
            || 0,
        )
        .unwrap();
    gc(v);
    out
}
fn task_finish(v: &mut Vm, task: TaskId) -> DeliveryId {
    for _ in 0..10000 {
        match task_slice(v, task) {
            RunOutcome::BudgetYield(_) => {}
            RunOutcome::Returned(id) | RunOutcome::Fault(id) => return id,
            other => panic!("{other:?}"),
        }
    }
    panic!("task did not finish")
}
fn task_ticket(v: &mut Vm, task: TaskId) -> HostTicket {
    for _ in 0..10000 {
        match task_slice(v, task) {
            RunOutcome::BudgetYield(_) => {}
            RunOutcome::HostCall(t) => return t,
            other => panic!("{other:?}"),
        }
    }
    panic!("no ticket")
}

fn inner_fault_in_finally(pending_throw: bool, fault: u8) -> BytecodePackage {
    let mut p = with_callback(fixtures::helper_native(), true);
    let i = Instruction::new;
    let f = &mut p.functions[0];
    f.source_map.clear();
    f.register_count = 3;
    f.descriptors = vec![Descriptor::Call(CallDesc {
        contract: None,
        target: CallTarget::Native(NativeId(0)),
        arguments: Arguments::Window(RegWindow {
            start: Reg(1),
            len: 1,
        }),
        names: vec![],
    })];
    f.code = vec![
        i(Opcode::LoadConst, 0, 1, 0),
        i(
            if pending_throw {
                Opcode::Throw
            } else {
                Opcode::Return
            },
            0,
            0,
            0,
        ),
        i(Opcode::LoadConst, 1, 2, 0),
        i(Opcode::LoadConst, 2, 0, 0),
        match fault {
            0 => i(Opcode::Throw, 1, 0, 0),
            1 => i(Opcode::Add, 2, 1, 2),
            _ => i(Opcode::Call, 2, 0, 0),
        },
        i(Opcode::Leave, 8, 0, 0),
        i(Opcode::LoadConst, 1, 2, 0),
        i(Opcode::Leave, 8, 0, 0),
        i(Opcode::EndFinally, 0, 0, 0),
        i(Opcode::Return, 0, 0, 0),
    ];
    f.regions = vec![
        ExceptionRegion {
            protected: PcRange {
                start: Pc(0),
                end: Pc(2),
            },
            catch: None,
            finally: Some(PcRange {
                start: Pc(2),
                end: Pc(9),
            }),
        },
        ExceptionRegion {
            protected: PcRange {
                start: Pc(2),
                end: Pc(6),
            },
            catch: Some(CatchRegion {
                range: PcRange {
                    start: Pc(6),
                    end: Pc(8),
                },
                exception: Reg(2),
            }),
            finally: None,
        },
    ];
    p
}

fn continue_at(stage: u64, faults: FaultRetention<'_>) -> Continuation<'_> {
    Continuation {
        version: 1,
        stage,
        values: &[],
        faults,
    }
}

fn add_native_callable(p: &mut BytecodePackage) -> FunctionId {
    let id = FunctionId(p.functions.len() as u32);
    p.functions.push(FunctionDef {
        module: ModuleId(0),
        name: p.natives[0].symbol,
        kind: FunctionKind::Native(NativeId(0)),
        signature: p.natives[0].signature,
        context: Context::Ordinary,
        register_count: 0,
        captures: vec![],
        bindings: vec![],
        descriptors: vec![],
        code: vec![],
        regions: vec![],
        source_map: vec![],
    });
    id
}
mod faults;
mod native;
mod scheduling;

fn assert_instruction(vm: &Vm, location: Location, ordinal: usize) {
    let code = &vm.program().package().functions[location.code.function.index()].code;
    let (pc, _) = code.indexed_iter().nth(ordinal).unwrap();
    assert_eq!(location.pc, Pc(pc as u32));
}
