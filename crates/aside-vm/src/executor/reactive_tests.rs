//! Regression tests for reactive invalidation and derived commit metering.
use super::*;

fn op(opcode: Opcode, a: u32, b: u32, c: u32) -> Instruction {
    Instruction::new(opcode, a, b, c)
}

fn param(symbol: u32) -> Parameter {
    Parameter {
        name: SymbolId(symbol),
        ty: TypeId(0),
        mutable: false,
        default: None,
    }
}

fn package_with_params(
    params: usize,
    constants: Vec<Const>,
    symbols: Vec<String>,
    code: Vec<Instruction>,
    registers: u32,
) -> BytecodePackage {
    let mut p = fixtures::helper_native();
    p.natives.clear();
    p.capabilities.clear();
    p.symbols.extend(symbols);
    let sym_base = p.symbols.len() as u32;
    for i in 0..params {
        p.symbols.push(format!("p{i}"));
    }
    p.signatures.truncate(1);
    p.signatures[0].parameters = (0..params as u32).map(|i| param(sym_base + i)).collect();
    p.signatures[0].return_type = TypeId(0);
    p.functions.truncate(1);
    p.constants = constants;
    let f = &mut p.functions[0];
    f.signature = SignatureId(0);
    f.register_count = registers;
    f.descriptors.clear();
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

fn load_pkg(p: BytecodePackage) -> Vm {
    Vm::load(
        verify(p, Limits::default()).unwrap(),
        RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(91),
    )
    .unwrap()
}

fn attach_subscribers(
    heap: &mut Heap,
    target: Value,
    field: Option<u32>,
    count: usize,
) -> Vec<RootToken> {
    let mut roots = Vec::with_capacity(count);
    for _ in 0..count {
        let output = heap.alloc_derived(Value::NULL).unwrap();
        let token = heap
            .add_root(RootOwner(99), RootKind::Host, output)
            .unwrap();
        heap.begin_derived(output).unwrap();
        heap.observe_read(target, field).unwrap();
        heap.commit_derived(output, Value::int(0)).unwrap();
        roots.push(token);
    }
    roots
}

#[test]
fn observable_dict_write_meters_fanout_and_yields_atomically() {
    // fn(dict, key, value) { dict[key] = value; return dict[key]; }
    let p = package_with_params(
        3,
        vec![],
        vec![],
        vec![
            op(Opcode::IndexSet, 0, 1, 2),
            op(Opcode::IndexGet, 3, 0, 1),
            op(Opcode::Return, 3, 0, 0),
        ],
        4,
    );
    let mut vm = load_pkg(p);
    let dict = vm.heap.alloc_dict().unwrap();
    let key = vm.heap.alloc_string("x").unwrap();
    vm.heap.dict_store(dict, 0, key, Value::int(10)).unwrap();
    vm.heap.observe_model_object(dict).unwrap();
    let _subs = attach_subscribers(&mut vm.heap, dict, Some(0), 64);

    let task = vm
        .start(
            FunctionId(0),
            &[dict, key, Value::int(42)],
            RootOwner(1),
            Context::Ordinary,
        )
        .unwrap();

    // Run until dict_step hits the invalidation budget yield.
    let mut yielded = None;
    for _ in 0..16 {
        let out = vm
            .run_slice(
                task,
                SliceBudget {
                    instructions: 10,
                    work: 32,
                    allocation_bytes: 1 << 20,
                    deadline_ns: None,
                },
                || 0,
            )
            .unwrap();
        if let RunOutcome::BudgetYield(usage) = out
            && usage.required_work >= 64 * 8
        {
            yielded = Some(usage);
            break;
        }
        assert!(matches!(out, RunOutcome::BudgetYield(_)), "{out:?}");
    }
    let usage = yielded.expect("expected BudgetYield with required_work >= 64 * 8");
    // Atomic mutation semantics: dict entry must still hold the old value 10.
    assert_eq!(vm.heap.dict_entry(dict, 0).unwrap().1.as_int(), Some(10));

    // Retrying with sufficient work commits the write and charges proportional work.
    let out = vm
        .run_slice(
            task,
            SliceBudget {
                instructions: 100,
                work: usage.required_work + 64,
                allocation_bytes: 1 << 20,
                deadline_ns: None,
            },
            || 0,
        )
        .unwrap();
    let RunOutcome::Returned(delivery) = out else {
        panic!("expected Returned, got {out:?}");
    };
    assert_eq!(vm.delivery_value(delivery).unwrap().as_int(), Some(42));
    assert!(
        vm.last_usage.work >= 64 * 8,
        "expected charged work >= {}, got {}",
        64 * 8,
        vm.last_usage.work
    );
    assert_eq!(vm.heap.dict_entry(dict, 0).unwrap().1.as_int(), Some(42));
}

#[test]
fn observable_array_write_meters_fanout_and_yields_atomically() {
    // fn(arr, idx, value) { arr[idx] = value; return arr[idx]; }
    let p = package_with_params(
        3,
        vec![],
        vec![],
        vec![
            op(Opcode::IndexSet, 0, 1, 2),
            op(Opcode::IndexGet, 3, 0, 1),
            op(Opcode::Return, 3, 0, 0),
        ],
        4,
    );
    let mut vm = load_pkg(p);
    let arr = vm.heap.alloc_array(&[Value::int(5)]).unwrap();
    vm.heap.observe_model_object(arr).unwrap();
    let _subs = attach_subscribers(&mut vm.heap, arr, None, 64);

    let task = vm
        .start(
            FunctionId(0),
            &[arr, Value::int(0), Value::int(99)],
            RootOwner(1),
            Context::Ordinary,
        )
        .unwrap();

    let out = vm
        .run_slice(
            task,
            SliceBudget {
                instructions: 10,
                work: 32,
                allocation_bytes: 1 << 20,
                deadline_ns: None,
            },
            || 0,
        )
        .unwrap();
    let RunOutcome::BudgetYield(usage) = out else {
        panic!("expected BudgetYield, got {out:?}");
    };
    assert!(usage.required_work >= 64 * 8, "{usage:?}");
    assert_eq!(vm.heap.sequence_get(arr, 0).unwrap().as_int(), Some(5));

    let out = vm
        .run_slice(
            task,
            SliceBudget {
                instructions: 100,
                work: usage.required_work + 64,
                allocation_bytes: 1 << 20,
                deadline_ns: None,
            },
            || 0,
        )
        .unwrap();
    let RunOutcome::Returned(delivery) = out else {
        panic!("expected Returned, got {out:?}");
    };
    assert_eq!(vm.delivery_value(delivery).unwrap().as_int(), Some(99));
    assert!(vm.last_usage.work >= 64 * 8, "{:?}", vm.last_usage);
    assert_eq!(vm.heap.sequence_get(arr, 0).unwrap().as_int(), Some(99));
}

#[test]
fn observable_cell_write_meters_fanout_and_yields_atomically() {
    // fn(cell, value) { cell_write(cell, value); return cell_read(cell); }
    let p = package_with_params(
        2,
        vec![],
        vec![],
        vec![
            op(Opcode::CellWrite, 0, 1, 0),
            op(Opcode::CellRead, 2, 0, 0),
            op(Opcode::Return, 2, 0, 0),
        ],
        3,
    );
    let mut vm = load_pkg(p);
    let cell = vm.heap.alloc_cell(Value::int(7)).unwrap();
    vm.heap.observe_model_object(cell).unwrap();
    let _subs = attach_subscribers(&mut vm.heap, cell, Some(0), 64);

    let task = vm
        .start(
            FunctionId(0),
            &[cell, Value::int(123)],
            RootOwner(1),
            Context::Ordinary,
        )
        .unwrap();

    let out = vm
        .run_slice(
            task,
            SliceBudget {
                instructions: 10,
                work: 32,
                allocation_bytes: 1 << 20,
                deadline_ns: None,
            },
            || 0,
        )
        .unwrap();
    let RunOutcome::BudgetYield(usage) = out else {
        panic!("expected BudgetYield, got {out:?}");
    };
    assert!(usage.required_work >= 64 * 8, "{usage:?}");
    assert_eq!(vm.heap.cell_read(cell).unwrap().as_int(), Some(7));

    let out = vm
        .run_slice(
            task,
            SliceBudget {
                instructions: 100,
                work: usage.required_work + 64,
                allocation_bytes: 1 << 20,
                deadline_ns: None,
            },
            || 0,
        )
        .unwrap();
    let RunOutcome::Returned(delivery) = out else {
        panic!("expected Returned, got {out:?}");
    };
    assert_eq!(vm.delivery_value(delivery).unwrap().as_int(), Some(123));
    assert!(vm.last_usage.work >= 64 * 8, "{:?}", vm.last_usage);
    assert_eq!(vm.heap.cell_read(cell).unwrap().as_int(), Some(123));
}

#[test]
fn deep_derived_commit_records_cycle_check_work_and_returns_it_from_respond_derive() {
    // Function 0(prop_ref):
    //   r0 is bound to BindingId(0) (Storage::Register(Reg(0))).
    //   MakeClosure r1 = closure(Function 1, captures=[Binding(0)])
    //   Call r2 = NativeId(0)(r1)
    //   Return r2
    // Function 1():
    //   CaptureRead r0 = capture(0) (prop_ref)
    //   GetFieldIC r1 = r0.value
    //   Return r1
    let mut p = fixtures::helper_native();
    let value_sym = p.symbols.len() as u32;
    p.symbols.push("value".into());
    let prop_sym = p.symbols.len() as u32;
    p.symbols.push("prop".into());
    p.constants = vec![Const::Utf8("value".into())];
    p.signatures[0].parameters[0].ty = TypeId(0);
    p.signatures[0].return_type = TypeId(0);
    p.functions[1].bindings[0].ty = TypeId(0);
    let sig_entry = SignatureId(p.signatures.len() as u32);
    p.signatures.push(Signature {
        parameters: vec![param(prop_sym)],
        return_type: TypeId(0),
        ..p.signatures[0].clone()
    });
    let sig_cb = SignatureId(p.signatures.len() as u32);
    p.signatures.push(Signature {
        parameters: vec![],
        return_type: TypeId(0),
        ..p.signatures[0].clone()
    });
    p.functions[0].signature = sig_entry;
    p.functions[0].register_count = 3;
    p.functions[0].bindings = vec![BindingDef {
        name: SymbolId(prop_sym),
        storage: BindingStorage::Value(Reg(0)),
        ty: TypeId(0),
        mutable: false,
        initialization: BindingInitialization::Parameter(0),
    }];
    let cb_id = FunctionId(p.functions.len() as u32);
    p.functions[0].descriptors = vec![
        Descriptor::Closure {
            function: cb_id,
            captures: vec![CaptureSource::Binding(BindingId(0))],
        },
        Descriptor::Call(CallDesc {
            target: CallTarget::Native(NativeId(0)),
            arguments: Arguments::Window(RegWindow {
                start: Reg(1),
                len: 1,
            }),
            names: vec![],
            contract: None,
        }),
    ];
    p.functions[0].code = vec![
        op(Opcode::MakeClosure, 1, 0, 0),
        op(Opcode::Call, 2, 1, 0),
        op(Opcode::Return, 2, 0, 0),
    ];
    p.functions[0].source_map = (0..3)
        .map(|pc| SourceMapEntry {
            pc: Pc(pc),
            span: SourceSpan {
                file: SourceId(0),
                start: 0,
                end: 1,
            },
        })
        .collect();

    let mut cb = p.functions[0].clone();
    cb.signature = sig_cb;
    cb.register_count = 2;
    cb.bindings.clear();
    cb.captures = vec![CaptureKind::Value];
    cb.descriptors.clear();
    cb.code = vec![
        op(Opcode::CaptureRead, 0, 0, 0),
        op(Opcode::GetFieldIC, 1, 0, value_sym),
        op(Opcode::Return, 1, 0, 0),
    ];
    cb.source_map = (0..3)
        .map(|pc| SourceMapEntry {
            pc: Pc(pc),
            span: SourceSpan {
                file: SourceId(0),
                start: 0,
                end: 1,
            },
        })
        .collect();
    p.functions.push(cb);
    let mut native_fn = p.functions[1].clone();
    native_fn.kind = FunctionKind::Native(NativeId(0));
    native_fn.signature = SignatureId(0);
    native_fn.register_count = 0;
    native_fn.bindings.clear();
    native_fn.captures.clear();
    native_fn.descriptors.clear();
    native_fn.code.clear();
    native_fn.source_map.clear();
    p.functions.push(native_fn);

    let mut registry = review_tests::echo_registry();
    registry.natives[0].signature = p.signatures[0].clone();
    let mut vm = Vm::load(
        verify(p, Limits::default()).unwrap(),
        registry,
        VmLimits::default(),
        SessionEpoch(91),
    )
    .unwrap();

    // Build a deep chain of 32 derived outputs: source -> d0 -> d1 -> ... -> d31.
    let source = vm.heap.alloc_dict().unwrap();
    let k = vm.heap.alloc_string("v").unwrap();
    vm.heap.dict_store(source, 0, k, Value::int(7)).unwrap();
    vm.heap.observe_model_object(source).unwrap();

    let mut prev = source;
    let mut chain_roots = Vec::new();
    for _ in 0..32 {
        let d = vm.heap.alloc_derived(Value::NULL).unwrap();
        chain_roots.push(
            vm.heap
                .add_root(RootOwner(50), RootKind::Host, d)
                .unwrap(),
        );
        vm.heap.begin_derived(d).unwrap();
        vm.heap.observe_read(prev, Some(0)).unwrap();
        vm.heap.commit_derived(d, Value::int(7)).unwrap();
        prev = d;
    }

    // Create a PropertyRef to the tail of the 32-deep derived chain.
    let tail_ref = vm
        .heap
        .alloc_property_ref(
            PropertyId {
                host: prev,
                field: 0,
            },
            false,
        )
        .unwrap();

    let task = vm
        .start(FunctionId(0), &[tail_ref], RootOwner(1), Context::Ordinary)
        .unwrap();

    let mut commit_work = 0u32;
    loop {
        let out = vm
            .run_slice(task, SliceBudget::default(), || 0)
            .unwrap();
        match out {
            RunOutcome::HostCall(ticket) => {
                let w = vm.respond_derive(ticket).unwrap();
                if matches!(ticket.input, NativeInput::CallbackReturned) {
                    commit_work = w;
                }
            }
            RunOutcome::Returned(delivery) => {
                let _ = vm.delivery_value(delivery).unwrap();
                break;
            }
            RunOutcome::BudgetYield(_) => {}
            other => panic!("unexpected outcome: {other:?}"),
        }
    }

    // 32 upstream nodes * (8 node + 4 edge) = 384+ traversal work units.
    assert!(
        commit_work >= 32 * 8,
        "expected respond_derive commit work >= {}, got {commit_work}",
        32 * 8
    );
}
