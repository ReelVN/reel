use super::*;

fn literal(count: u32) -> BytecodePackage {
    let mut constants = Vec::new();
    let mut code = Vec::new();
    let mut fields = Vec::new();
    for (i, key) in (0..count).chain([7]).enumerate() {
        let register = i as u32 * 2;
        constants.push(Const::Utf8(format!("pose {key}").into()));
        constants.push(Const::Int(i as i64));
        code.push(op(Opcode::LoadConst, register, register, 0));
        code.push(op(Opcode::LoadConst, register + 1, register + 1, 0));
        fields.push([Reg(register as u8), Reg((register + 1) as u8)]);
    }
    let result = constants.len() as u32;
    code.push(op(Opcode::MakeDict, result, 0, 0));
    code.push(op(Opcode::Return, result, 0, 0));
    package(constants, code, vec![Descriptor::Dict(fields)], result + 1)
}

fn execute(count: u32, collect: bool) -> u64 {
    let mut vm = load(literal(count));
    let task = vm
        .start(FunctionId(0), &[], RootOwner(1), Context::Ordinary)
        .unwrap();
    let mut total_work = 0;
    let result = loop {
        let out = vm
            .run_slice(
                task,
                SliceBudget {
                    instructions: 100_000,
                    work: 4096.max(vm.last_usage.required_work),
                    allocation_bytes: (16 << 20).max(vm.last_usage.required_allocation),
                    deadline_ns: None,
                },
                || 0,
            )
            .unwrap();
        total_work += vm.last_usage.work;
        if let RunOutcome::Returned(delivery) = out {
            break vm.delivery_value(delivery).unwrap();
        }
        assert!(matches!(out, RunOutcome::BudgetYield(_)), "{out:?}");
        if collect {
            gc(&mut vm);
        }
    };
    assert_eq!(vm.heap.dict_len(result).unwrap(), count);
    for i in 0..count {
        let (_, value) = vm.heap.dict_entry(result, i).unwrap();
        assert_eq!(
            value.as_int(),
            Some(if i == 7 { count as i64 } else { i as i64 })
        );
    }
    total_work
}

#[test]
fn indexed_literals_keep_subquadratic_work_across_budget_yields() {
    let indexed_work = execute(63, false);
    let larger_work = execute(126, true);
    assert!(
        larger_work * 2 < indexed_work * 5,
        "{indexed_work} -> {larger_work}"
    );
}

fn colliding_16_byte_key(w0: u64) -> Vec<u8> {
    const OLD_FX_K: u64 = 0x517c_c1b7_2722_0a95;
    let h0 = ((2u64.wrapping_mul(OLD_FX_K) ^ 16).rotate_left(5) ^ w0).wrapping_mul(OLD_FX_K);
    let w1 = h0.rotate_left(5) ^ 0x1234_5678_9abc_def0;
    let mut out = Vec::with_capacity(16);
    out.extend_from_slice(&w0.to_le_bytes());
    out.extend_from_slice(&w1.to_le_bytes());
    out
}

#[test]
fn crafted_colliding_keys_have_deterministic_linear_work() {
    let run = |count: u32| -> u64 {
        let mut constants = Vec::new();
        let mut code = Vec::new();
        // r0 = {} (empty dict via MakeDict descriptor 0)
        code.push(op(Opcode::MakeDict, 0, 0, 0));
        for i in 0..count {
            let k_idx = constants.len() as u32;
            constants.push(Const::Bytes(colliding_16_byte_key(u64::from(i)).into()));
            let v_idx = constants.len() as u32;
            constants.push(Const::Int(i64::from(i)));
            code.push(op(Opcode::LoadConst, 1, k_idx, 0));
            code.push(op(Opcode::LoadConst, 2, v_idx, 0));
            code.push(op(Opcode::IndexSet, 0, 1, 2));
            code.push(op(Opcode::IndexGet, 3, 0, 1));
        }
        code.push(op(Opcode::Return, 0, 0, 0));
        let pkg = package(constants, code, vec![Descriptor::Dict(vec![])], 4);
        let mut vm = load(pkg);
        let task = vm
            .start(FunctionId(0), &[], RootOwner(1), Context::Ordinary)
            .unwrap();
        let mut total_work = 0;
        let dict = loop {
            let out = vm
                .run_slice(
                    task,
                    SliceBudget {
                        instructions: 100_000,
                        work: 4096.max(vm.last_usage.required_work),
                        allocation_bytes: (16 << 20).max(vm.last_usage.required_allocation),
                        deadline_ns: None,
                    },
                    || 0,
                )
                .unwrap();
            total_work += vm.last_usage.work;
            if let RunOutcome::Returned(delivery) = out {
                break vm.delivery_value(delivery).unwrap();
            }
            assert!(matches!(out, RunOutcome::BudgetYield(_)), "{out:?}");
        };
        assert_eq!(vm.heap.dict_len(dict).unwrap(), count);
        total_work
    };

    let w64_first = run(64);
    let w64_second = run(64);
    assert_eq!(
        w64_first, w64_second,
        "identical SessionEpoch must produce deterministic SliceUsage::work"
    );
    let w128 = run(128);
    assert!(
        w128 * 2 < w64_first * 5,
        "colliding keys must stay subquadratic: {w64_first} -> {w128}"
    );
}

#[test]
fn tight_budget_yields_during_dict_probes_and_rehash_before_mutation() {
    // Function(dict, key, value):
    //   0: IndexSet dict[key] = value
    //   1: IndexGet r3 = dict[key]
    //   2: Return r3
    let mut p = package(
        vec![],
        vec![
            op(Opcode::IndexSet, 0, 1, 2),
            op(Opcode::IndexGet, 3, 0, 1),
            op(Opcode::Return, 3, 0, 0),
        ],
        vec![],
        4,
    );
    let base = p.symbols.len() as u32;
    p.symbols.extend(["d".into(), "k".into(), "v".into()]);
    p.signatures[0].parameters = (0..3)
        .map(|i| Parameter {
            name: SymbolId(base + i),
            ty: TypeId(0),
            mutable: false,
            default: None,
        })
        .collect();
    let mut vm = load(p);

    // Populate dict until it has a hash index AND the next append triggers a rehash.
    let dict = vm.heap.alloc_dict().unwrap();
    let mut initial_len = 0u32;
    loop {
        if initial_len >= 8 && vm.heap.dict_rehash_work(dict, true).unwrap() > 0 {
            break;
        }
        let k = vm.heap.alloc_string(&format!("k{initial_len}")).unwrap();
        vm.heap
            .dict_store(dict, initial_len, k, Value::int(i64::from(initial_len)))
            .unwrap();
        initial_len += 1;
    }
    let expected_rehash = vm.heap.dict_rehash_work(dict, true).unwrap();
    assert!(expected_rehash >= u64::from(initial_len));
    let key_next = vm.heap.alloc_string(&format!("k{initial_len}")).unwrap();
    let task = vm
        .start(
            FunctionId(0),
            &[dict, key_next, Value::int(77)],
            RootOwner(2),
            Context::Ordinary,
        )
        .unwrap();

    // Tight work budget (8) cannot cover IndexSet's work + probe + rehash (>= 15):
    // must yield BEFORE dict_store runs, leaving dict_len == initial_len.
    let mut yielded = None;
    for _ in 0..8 {
        let out = vm
            .run_slice(
                task,
                SliceBudget {
                    instructions: 10,
                    work: 8,
                    allocation_bytes: 1 << 20,
                    deadline_ns: None,
                },
                || 0,
            )
            .unwrap();
        let RunOutcome::BudgetYield(usage) = out else {
            panic!("expected BudgetYield on rehash, got {out:?}");
        };
        if usage.required_work > expected_rehash {
            yielded = Some(usage);
            break;
        }
    }
    let usage = yielded.unwrap_or_else(|| {
        panic!(
            "expected BudgetYield with required_work >= {}, last={:?} (dict_len={})",
            1 + expected_rehash,
            vm.last_usage,
            vm.heap.dict_len(dict).unwrap()
        )
    });
    assert_eq!(
        vm.heap.dict_len(dict).unwrap(),
        initial_len,
        "dict must remain unmodified when rehash budget yields"
    );

    // Granting required_work completes IndexSet, then tight budget=1 yields on IndexGet probe.
    let out2 = vm
        .run_slice(
            task,
            SliceBudget {
                instructions: 1,
                work: usage.required_work,
                allocation_bytes: (1 << 20).max(usage.required_allocation),
                deadline_ns: None,
            },
            || 0,
        )
        .unwrap();
    assert!(matches!(out2, RunOutcome::BudgetYield(_)), "{out2:?}");
    assert_eq!(vm.heap.dict_len(dict).unwrap(), initial_len + 1);

    // IndexGet on key_next with work=1 passes admits(1,1,0) then probe_work>=1 needs total_work>=2 -> yields.
    let out3 = vm
        .run_slice(
            task,
            SliceBudget {
                instructions: 10,
                work: 1,
                allocation_bytes: 1 << 20,
                deadline_ns: None,
            },
            || 0,
        )
        .unwrap();
    let RunOutcome::BudgetYield(probe_usage) = out3 else {
        panic!("expected BudgetYield on dict probe, got {out3:?}");
    };
    assert!(
        probe_usage.required_work >= 2,
        "expected probe required_work >= 2, got {}",
        probe_usage.required_work
    );

    // Finishing with sufficient budget returns 77.
    let out4 = vm
        .run_slice(
            task,
            SliceBudget {
                instructions: 10,
                work: probe_usage.required_work + 10,
                allocation_bytes: 1 << 20,
                deadline_ns: None,
            },
            || 0,
        )
        .unwrap();
    let RunOutcome::Returned(delivery) = out4 else {
        panic!("expected Returned, got {out4:?}");
    };
    assert_eq!(vm.delivery_value(delivery).unwrap().as_int(), Some(77));
}

#[test]
fn denied_probe_stays_within_its_slice_and_retries_the_same_instruction() {
    let mut p = package(
        vec![],
        vec![op(Opcode::IndexGet, 2, 0, 1), op(Opcode::Return, 2, 0, 0)],
        vec![],
        3,
    );
    let base = p.symbols.len() as u32;
    p.symbols.extend(["d".into(), "k".into()]);
    p.signatures[0].parameters = (0..2)
        .map(|i| Parameter {
            name: SymbolId(base + i),
            ty: TypeId(0),
            mutable: false,
            default: None,
        })
        .collect();
    let mut vm = load(p);
    let dict = vm.heap.alloc_dict().unwrap();
    for i in 0..7 {
        vm.heap
            .dict_store(dict, i, Value::int(i.into()), Value::int(42))
            .unwrap();
    }
    let task = vm
        .start(
            FunctionId(0),
            &[dict, Value::int(6)],
            RootOwner(2),
            Context::Ordinary,
        )
        .unwrap();
    let mut grant = 1;
    let mut retried = false;
    for _ in 0..32 {
        let outcome = vm
            .run_slice(
                task,
                SliceBudget {
                    work: grant,
                    ..Default::default()
                },
                || 0,
            )
            .unwrap();
        assert!(
            vm.last_usage.work <= grant,
            "grant {grant}, usage {:?}",
            vm.last_usage
        );
        match outcome {
            RunOutcome::BudgetYield(usage) => {
                retried |= usage.required_work >= 8;
                grant = usage.required_work.max(1);
            }
            RunOutcome::Returned(id) => {
                assert_eq!(vm.delivery_value(id).unwrap().as_int(), Some(42));
                assert!(retried);
                return;
            }
            other => panic!("{other:?}"),
        }
    }
    panic!("probe failed to resume");
}

#[test]
fn committed_work_is_paid_by_its_own_task_before_another_instruction() {
    let mut vm = load(literal(8));
    let first = vm
        .start(FunctionId(0), &[], RootOwner(1), Context::Ordinary)
        .unwrap();
    let other = vm
        .start(FunctionId(0), &[], RootOwner(2), Context::Ordinary)
        .unwrap();
    vm.select_task(first).unwrap();
    let grant = SliceBudget {
        work: 3,
        ..Default::default()
    };
    let mut meter = super::super::Meter::new(grant);
    meter.charge_extra_work(8);
    assert_eq!(meter.usage.work, 3);
    vm.active.deferred_work = meter.deferred_work;
    assert!(matches!(
        vm.run_slice(other, SliceBudget::default(), || 0).unwrap(),
        RunOutcome::Returned(_)
    ));
    let RunOutcome::BudgetYield(usage) = vm.run_slice(first, grant, || 0).unwrap() else {
        panic!("task must finish its traversal accounting first");
    };
    assert_eq!(
        (usage.work, usage.instructions, vm.active.deferred_work),
        (3, 0, 2)
    );
    assert!(matches!(
        vm.run_slice(first, SliceBudget::default(), || 0).unwrap(),
        RunOutcome::Returned(_)
    ));
    assert_eq!(vm.active.deferred_work, 0);
}
