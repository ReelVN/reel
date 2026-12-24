//! Incremental collection lookup and shape changes.
use super::*;

#[test]
fn own_membership_tracks_the_matched_field_and_missing_insertions() {
    let mut package = text_method_package("has_own");
    let remove = SymbolId(package.symbols.len() as u32);
    package.symbols.push("remove".into());
    let mut function = package.functions[0].clone();
    function.code[0].operands[2] = remove.0;
    package.functions.push(function);
    let mut vm = load(package);
    let dict = vm.heap_mut().alloc_dict().unwrap();
    let dict_root = vm
        .heap_mut()
        .add_root(RootOwner(7), RootKind::Host, dict)
        .unwrap();
    let watched = vm.heap_mut().alloc_string("watched").unwrap();
    let other = vm.heap_mut().alloc_string("other").unwrap();
    vm.heap_mut()
        .dict_store(dict, 0, watched, Value::NULL)
        .unwrap();
    vm.heap_mut()
        .dict_store(dict, 1, other, Value::int(0))
        .unwrap();
    vm.heap_mut().observe_model_object(dict).unwrap();
    let output = vm.heap_mut().alloc_derived(Value::NULL).unwrap();
    let output_root = vm
        .heap_mut()
        .add_root(RootOwner(8), RootKind::Host, output)
        .unwrap();
    let evaluate = |vm: &mut Vm, expected| {
        let task = vm
            .start(
                FunctionId(0),
                &[dict, watched],
                RootOwner(9),
                Context::Derived,
            )
            .unwrap();
        vm.heap_mut().begin_derived(output).unwrap();
        let value = returned(vm, task);
        assert_eq!(value.as_bool(), Some(expected));
        vm.heap_mut().commit_derived(output, value).unwrap();
    };
    evaluate(&mut vm, true);
    for value in 1..32 {
        vm.heap_mut()
            .dict_store(dict, 1, other, Value::int(value))
            .unwrap();
        assert!(
            !vm.heap().derived_pending(),
            "unrelated field invalidated own membership"
        );
    }
    let task = vm
        .start(
            FunctionId(1),
            &[dict, watched],
            RootOwner(9),
            Context::Ordinary,
        )
        .unwrap();
    assert!(returned(&mut vm, task).same_bits(Value::NULL));
    assert!(
        vm.heap_mut()
            .next_derived()
            .unwrap()
            .unwrap()
            .same_bits(output)
    );
    evaluate(&mut vm, false);
    vm.heap_mut()
        .dict_store(dict, 1, watched, Value::bool(false))
        .unwrap();
    assert!(
        vm.heap_mut()
            .next_derived()
            .unwrap()
            .unwrap()
            .same_bits(output)
    );
    evaluate(&mut vm, true);
    // Removal changed slot positions. Membership now follows the new stable field.
    vm.heap_mut()
        .dict_store(dict, 0, other, Value::int(100))
        .unwrap();
    assert!(!vm.heap().derived_pending());
    vm.heap_mut().clear_collection(dict).unwrap();
    assert!(
        vm.heap_mut()
            .next_derived()
            .unwrap()
            .unwrap()
            .same_bits(output)
    );
    evaluate(&mut vm, false);
    vm.heap_mut().release_root(output_root).unwrap();
    vm.heap_mut().release_root(dict_root).unwrap();
}

#[test]
fn dict_get_method_observes_only_the_committed_value_or_a_missing_key() {
    let mut vm = load(text_method_package("get"));
    let dict = vm.heap_mut().alloc_dict().unwrap();
    let dict_root = vm
        .heap_mut()
        .add_root(RootOwner(7), RootKind::Host, dict)
        .unwrap();
    let watched = vm.heap_mut().alloc_string("watched").unwrap();
    let other = vm.heap_mut().alloc_string("other").unwrap();
    vm.heap_mut()
        .dict_store(dict, 0, watched, Value::int(42))
        .unwrap();
    vm.heap_mut()
        .dict_store(dict, 1, other, Value::int(0))
        .unwrap();
    vm.heap_mut().observe_model_object(dict).unwrap();
    let output = vm.heap_mut().alloc_derived(Value::NULL).unwrap();
    let output_root = vm
        .heap_mut()
        .add_root(RootOwner(8), RootKind::Host, output)
        .unwrap();
    let evaluate = |vm: &mut Vm, expected: Value| {
        let task = vm
            .start(
                FunctionId(0),
                &[dict, watched],
                RootOwner(9),
                Context::Derived,
            )
            .unwrap();
        vm.heap_mut().begin_derived(output).unwrap();
        let value = returned(vm, task);
        assert!(value.same_bits(expected));
        vm.heap_mut().commit_derived(output, value).unwrap();
    };
    evaluate(&mut vm, Value::int(42));
    vm.heap_mut()
        .dict_store(dict, 1, other, Value::int(9))
        .unwrap();
    assert!(!vm.heap().derived_pending());
    vm.heap_mut()
        .dict_store(dict, 0, watched, Value::int(84))
        .unwrap();
    assert!(
        vm.heap_mut()
            .next_derived()
            .unwrap()
            .unwrap()
            .same_bits(output)
    );
    evaluate(&mut vm, Value::int(84));
    vm.heap_mut().clear_collection(dict).unwrap();
    assert!(
        vm.heap_mut()
            .next_derived()
            .unwrap()
            .unwrap()
            .same_bits(output)
    );
    evaluate(&mut vm, Value::NULL);
    vm.heap_mut()
        .dict_store(dict, 0, watched, Value::bool(false))
        .unwrap();
    assert!(
        vm.heap_mut()
            .next_derived()
            .unwrap()
            .unwrap()
            .same_bits(output)
    );
    evaluate(&mut vm, Value::bool(false));
    vm.heap_mut().release_root(output_root).unwrap();
    vm.heap_mut().release_root(dict_root).unwrap();
}

#[test]
fn dictionary_overwrite_needs_write_but_insertion_also_needs_allocate() {
    for indexed in [false, true] {
        let mut package = point_lookup_package(indexed, true);
        package.signatures[0].effects = Effects(Effects::WRITE);
        let mut vm = load(package);
        let dict = vm.heap.alloc_dict().unwrap();
        let root = vm
            .heap
            .add_root(RootOwner(9), RootKind::Host, dict)
            .unwrap();
        let task = vm
            .start(FunctionId(0), &[dict], RootOwner(9), Context::Ordinary)
            .unwrap();
        fault(&mut vm, task, FaultKind::Effect);
        assert_eq!(vm.heap.dict_len(dict).unwrap(), 0);
        let key = vm.heap.alloc_string("position").unwrap();
        vm.heap.dict_store(dict, 0, key, Value::NULL).unwrap();
        assert_eq!(warm_point_lookup(&mut vm, dict).as_int(), Some(126));
        assert_eq!(vm.heap.dict_entry(dict, 0).unwrap().1.as_int(), Some(126));
        vm.heap.release_root(root).unwrap();
    }
}

#[test]
fn absent_builtin_members_reuse_the_scan_and_recheck_shadowing_and_receivers() {
    let mut p = method_package("has_own");
    p.functions[0].code = vec![p.functions[0].code[0], op(Opcode::Return, 1, 0, 0)];
    p.functions[0].source_map.truncate(2);
    let mut vm = load(p);
    let dict = vm.heap_mut().alloc_dict().unwrap();
    let root = vm
        .heap_mut()
        .add_root(RootOwner(7), RootKind::Host, dict)
        .unwrap();
    for i in 0..64 {
        let key = vm.heap_mut().alloc_string(&format!("field{i}")).unwrap();
        vm.heap_mut()
            .dict_store(dict, i, key, Value::int(i as i64))
            .unwrap();
    }
    let before = vm.stats().cumulative_work;
    assert_eq!(warm_point_lookup(&mut vm, dict).tag(), ValueTag::Object);
    let cold = vm.stats().cumulative_work - before;
    let before = vm.stats().cumulative_work;
    assert_eq!(warm_point_lookup(&mut vm, dict).tag(), ValueTag::Object);
    let warm = vm.stats().cumulative_work - before;
    assert!(warm <= cold, "cold={cold}, warm={warm}");

    let method = vm.heap_mut().alloc_string("has_own").unwrap();
    vm.heap_mut()
        .dict_store(dict, 64, method, Value::NULL)
        .unwrap();
    assert!(warm_point_lookup(&mut vm, dict).same_bits(Value::NULL));
    vm.heap_mut().clear_collection(dict).unwrap();
    // Empty dictionaries finish directly, including when the previous absence had
    // position zero. A cached miss must not loop on that initial scan position.
    for _ in 0..2 {
        assert_eq!(warm_point_lookup(&mut vm, dict).tag(), ValueTag::Object);
    }
    let other = vm.heap_mut().alloc_string("other").unwrap();
    vm.heap_mut()
        .dict_store(dict, 0, other, Value::int(1))
        .unwrap();
    assert_eq!(warm_point_lookup(&mut vm, dict).tag(), ValueTag::Object);
    assert_eq!(warm_point_lookup(&mut vm, dict).tag(), ValueTag::Object);
    let second = vm.heap_mut().alloc_dict().unwrap();
    let method = vm.heap_mut().alloc_string("has_own").unwrap();
    vm.heap_mut()
        .dict_store(second, 0, method, Value::int(42))
        .unwrap();
    assert_eq!(warm_point_lookup(&mut vm, second).as_int(), Some(42));
    assert_eq!(warm_point_lookup(&mut vm, dict).tag(), ValueTag::Object);
    vm.heap_mut().release_root(root).unwrap();
}

#[test]
fn long_dict_keys_wait_for_the_lookup_budget() {
    let key = "k".repeat(16 * 1024);
    let mut program = point_lookup_package(true, false);
    program.constants[0] = Const::Utf8(key.clone());
    let mut vm = load(program);
    let dict = vm.heap.alloc_dict().unwrap();
    let name = vm.heap.alloc_string(&key).unwrap();
    vm.heap.dict_store(dict, 0, name, Value::int(42)).unwrap();
    let task = vm
        .start(FunctionId(0), &[dict], RootOwner(9), Context::Ordinary)
        .unwrap();
    let load = SliceBudget {
        instructions: 1,
        work: u64::MAX,
        allocation_bytes: u64::MAX,
        ..Default::default()
    };
    assert!(matches!(
        vm.run_slice(task, load, || 0).unwrap(),
        RunOutcome::BudgetYield(_)
    ));
    for instructions in [0, 1] {
        let budget = SliceBudget {
            instructions,
            work: 1,
            ..load
        };
        let RunOutcome::BudgetYield(usage) = vm.run_slice(task, budget, || 0).unwrap() else {
            panic!("lookup ran without its byte budget");
        };
        assert_eq!((usage.instructions, usage.work), (0, 0));
        assert!(usage.required_work > 1);
    }
    assert_eq!(returned(&mut vm, task).as_int(), Some(42));
}

#[test]
fn dynamic_queries_reuse_positions_and_observe_value_and_shape_changes() {
    for integer in [false, true] {
        let mut package = point_lookup_package(true, false);
        if integer {
            package.constants[0] = Const::Int(i64::MAX);
        }
        let mut vm = load(package);
        let dict = vm.heap_mut().alloc_dict().unwrap();
        let root = vm
            .heap_mut()
            .add_root(RootOwner(7), RootKind::Host, dict)
            .unwrap();
        let populate = |vm: &mut Vm, position: u32, value: i64| {
            for index in 0..64 {
                let key = if integer {
                    vm.heap_mut()
                        .int(if index == position {
                            i64::MAX
                        } else {
                            i64::from(index)
                        })
                        .unwrap()
                } else {
                    let name = if index == position {
                        "position".to_owned()
                    } else {
                        format!("field{index}")
                    };
                    vm.heap_mut().alloc_string(&name).unwrap()
                };
                vm.heap_mut()
                    .dict_store(dict, index, key, Value::int(value))
                    .unwrap();
            }
        };
        populate(&mut vm, 63, 42);
        let before = vm.stats().cumulative_work;
        assert_eq!(warm_point_lookup(&mut vm, dict).as_int(), Some(42));
        let cold = vm.stats().cumulative_work - before;
        let before = vm.stats().cumulative_work;
        assert_eq!(warm_point_lookup(&mut vm, dict).as_int(), Some(42));
        let warm = vm.stats().cumulative_work - before;
        assert!(warm <= cold, "cold={cold}, warm={warm}");
        let key = vm.heap().dict_key(dict, 63).unwrap();
        vm.heap_mut()
            .dict_store(dict, 63, key, Value::int(84))
            .unwrap();
        assert_eq!(warm_point_lookup(&mut vm, dict).as_int(), Some(84));
        vm.heap_mut().clear_collection(dict).unwrap();
        populate(&mut vm, 0, 126);
        assert_eq!(warm_point_lookup(&mut vm, dict).as_int(), Some(126));
        vm.heap_mut().release_root(root).unwrap();
    }
}

#[test]
fn class_hint_collisions_preserve_warm_dict_work_and_slice_boundaries() {
    let mut vm = load(point_lookup_package(false, false));
    let dict = vm.heap_mut().alloc_dict().unwrap();
    for (index, name) in ["other", "position"].into_iter().enumerate() {
        let key = vm.heap_mut().alloc_string(name).unwrap();
        vm.heap_mut()
            .dict_store(dict, index as u32, key, Value::int(42))
            .unwrap();
    }
    let members = vm.heap_mut().alloc_array(&[]).unwrap();
    let mut run = |collide: bool| {
        if collide {
            // This is the exact dictionary lookup site, so a shared store would
            // replace its proven dictionary position with an unrelated class entry.
            vm.class_member_hints
                .remember(FunctionId(0), Pc(0), 0, members, 0);
        }
        let task = vm
            .start(FunctionId(0), &[dict], RootOwner(9), Context::Ordinary)
            .unwrap();
        let mut trace = Vec::new();
        loop {
            let outcome = vm
                .run_slice(
                    task,
                    SliceBudget {
                        instructions: 1,
                        work: 128,
                        ..SliceBudget::default()
                    },
                    || 0,
                )
                .unwrap();
            trace.push(vm.last_usage);
            match outcome {
                RunOutcome::BudgetYield(_) => {}
                RunOutcome::Returned(delivery) => {
                    assert_eq!(vm.delivery_value(delivery).unwrap().as_int(), Some(42));
                    vm.discard_delivery(delivery).unwrap();
                    return trace;
                }
                other => panic!("dict lookup returned {other:?}"),
            }
        }
    };
    run(false); // Warm the position and all frame/root admission storage.
    let expected = run(false);
    assert_eq!(run(true), expected);
    assert_eq!(run(false), expected);
    assert_eq!(run(true), expected);
}

#[test]
fn host_own_string_lookup_is_bounded_and_does_not_confuse_null_with_missing() {
    let mut vm = load(dict_package(
        vec![Const::Utf8("ab".into()), Const::Utf8("ac".into())],
        vec![Const::Int(1), Const::Null],
    ));
    let task = vm
        .start(FunctionId(0), &[], RootOwner(9), Context::Ordinary)
        .unwrap();
    let dict = returned(&mut vm, task);
    for query in ["ac", "missing"] {
        let mut cursor = vm.heap().dict_own_string_lookup(dict, query).unwrap();
        let zero = vm.heap().dict_own_string_step(&mut cursor, 0).unwrap();
        assert_eq!(zero.work, 0);
        assert!(matches!(zero.status, DictLookupStatus::Pending));
        let mut complete = false;
        for _ in 0..30 {
            let step = vm.heap().dict_own_string_step(&mut cursor, 1).unwrap();
            assert!(step.work <= 1);
            if let DictLookupStatus::Complete(value) = step.status {
                assert_eq!(
                    value.map(Value::tag),
                    if query == "ac" {
                        Some(ValueTag::Null)
                    } else {
                        None
                    }
                );
                complete = true;
                break;
            }
            gc(&mut vm);
        }
        assert!(complete);
    }
    let mut cursor = vm.heap().dict_own_string_lookup(dict, "ab").unwrap();
    vm.heap_mut()
        .dict_store(dict, 0, Value::NULL, Value::int(9))
        .unwrap();
    assert_eq!(
        vm.heap().dict_own_string_step(&mut cursor, 1).unwrap_err(),
        HeapError::ConcurrentModification
    );
}

#[test]
fn member_position_hints_recheck_each_shape_and_host_write_validator() {
    for host in [false, true] {
        for write in [false, true] {
            let mut vm = load(point_lookup_package(false, write));
            for position in [2, 0, 1] {
                let fields = vm.heap_mut().alloc_dict().unwrap();
                for index in 0..3 {
                    let name = if index == position {
                        "position".into()
                    } else {
                        format!("other{index}")
                    };
                    let key = vm.heap_mut().alloc_string(&name).unwrap();
                    vm.heap_mut()
                        .dict_store(fields, index, key, Value::int(42))
                        .unwrap();
                }
                let target = if host {
                    vm.heap_mut().alloc_host(fields, &[], None).unwrap()
                } else {
                    fields
                };
                assert_eq!(
                    warm_point_lookup(&mut vm, target).as_int(),
                    Some(if write { 126 } else { 42 })
                );
                assert_eq!(
                    warm_point_lookup(&mut vm, target).as_int(),
                    Some(if write { 126 } else { 42 })
                );
                let (key, _) = vm.heap().dict_entry(fields, position).unwrap();
                vm.heap_mut()
                    .dict_store(fields, position, key, Value::int(84))
                    .unwrap();
                assert_eq!(
                    warm_point_lookup(&mut vm, target).as_int(),
                    Some(if write { 126 } else { 84 })
                );
            }
        }
    }
    static VALIDATOR: crate::HostPropertyValidator =
        crate::HostPropertyValidator::new("test.point", 1, |_, _, _, _| {
            Err(HeapError::TypeMismatch)
        });
    let mut vm = load(point_lookup_package(false, true));
    let fields = vm.heap_mut().alloc_dict().unwrap();
    let key = vm.heap_mut().alloc_string("position").unwrap();
    vm.heap_mut()
        .dict_store(fields, 0, key, Value::int(42))
        .unwrap();
    let host = vm
        .heap_mut()
        .alloc_host(fields, &[], Some(&VALIDATOR))
        .unwrap();
    let root = vm
        .heap_mut()
        .add_root(RootOwner(8), RootKind::Host, host)
        .unwrap();
    for _ in 0..2 {
        let task = vm
            .start(FunctionId(0), &[host], RootOwner(9), Context::Ordinary)
            .unwrap();
        let RunOutcome::Fault(delivery) = terminal(&mut vm, task) else {
            panic!("write validator was bypassed")
        };
        assert_eq!(
            vm.delivery_fault(delivery).unwrap().unwrap().kind,
            FaultKind::Type
        );
        vm.discard_delivery(delivery).unwrap();
        assert_eq!(
            vm.heap().dict_entry(fields, 0).unwrap().1.as_int(),
            Some(42)
        );
    }
    vm.heap_mut().release_root(root).unwrap();
}

#[test]
fn derived_point_lookup_observes_the_field_read_at_commit() {
    let mut vm = load(point_lookup_package(false, false));
    let dict = vm.heap_mut().alloc_dict().unwrap();
    let position = vm.heap_mut().alloc_string("position").unwrap();
    let repeat = vm.heap_mut().alloc_string("repeat").unwrap();
    vm.heap_mut()
        .dict_store(dict, 0, position, Value::int(42))
        .unwrap();
    vm.heap_mut()
        .dict_store(dict, 1, repeat, Value::bool(false))
        .unwrap();
    vm.heap_mut().observe_model_object(dict).unwrap();
    warm_point_lookup(&mut vm, dict);
    let output = vm.heap_mut().alloc_derived(Value::NULL).unwrap();
    let root = vm
        .heap_mut()
        .add_root(RootOwner(8), RootKind::Host, output)
        .unwrap();
    vm.heap_mut().begin_derived(output).unwrap();
    let task = pause_point_lookup(&mut vm, dict, Context::Derived);
    pause_matched_lookup(&mut vm, task);
    vm.heap_mut()
        .dict_store(dict, 0, position, Value::int(84))
        .unwrap();
    let value = returned(&mut vm, task);
    assert_eq!(value.as_int(), Some(84));
    vm.heap_mut().commit_derived(output, value).unwrap();
    vm.heap_mut()
        .dict_store(dict, 1, repeat, Value::bool(true))
        .unwrap();
    assert!(
        !vm.heap().derived_pending(),
        "an unrelated value became a dependency"
    );
    vm.heap_mut()
        .dict_store(dict, 0, position, Value::int(126))
        .unwrap();
    assert!(
        vm.heap_mut()
            .next_derived()
            .unwrap()
            .unwrap()
            .same_bits(output)
    );
    vm.heap_mut().release_root(root).unwrap();
}

#[test]
fn denied_dependency_growth_leaves_the_field_read_for_retry() {
    let mut vm = load(point_lookup_package(false, false));
    let heap = vm.heap_mut();
    let dict = heap.alloc_dict().unwrap();
    for (field, name) in ["x", "y", "width", "height", "position"].iter().enumerate() {
        let key = heap.alloc_string(name).unwrap();
        heap.dict_store(dict, field as u32, key, Value::int(42))
            .unwrap();
    }
    let host = heap.alloc_host(dict, &[], None).unwrap();
    heap.observe_host_properties(host, 0, 5).unwrap();
    let output = heap.alloc_derived(Value::NULL).unwrap();
    let task = vm
        .start(FunctionId(0), &[host], RootOwner(9), Context::Derived)
        .unwrap();
    // Enter the script before applying the field instruction's allocation grant.
    assert!(matches!(
        vm.run_slice(
            task,
            SliceBudget {
                instructions: 0,
                ..Default::default()
            },
            || 0
        )
        .unwrap(),
        RunOutcome::BudgetYield(_)
    ));
    vm.heap_mut().begin_derived(output).unwrap();
    for field in 0..4 {
        vm.heap_mut().observe_read(host, Some(field)).unwrap();
    }
    let before = vm.heap().stats().charged_bytes;
    let denied = SliceBudget {
        allocation_bytes: 0,
        ..Default::default()
    };
    let RunOutcome::BudgetYield(usage) = vm.run_slice(task, denied, || 0).unwrap() else {
        panic!("read exceeded its allocation grant")
    };
    assert_eq!(usage.instructions, 0);
    assert!(usage.required_allocation > 0);
    assert_eq!(vm.heap().stats().charged_bytes, before);
    let granted = SliceBudget {
        instructions: 1,
        allocation_bytes: usage.required_allocation,
        ..Default::default()
    };
    let result = vm.run_slice(task, granted, || 0).unwrap();
    assert!(
        matches!(result,RunOutcome::BudgetYield(u) if u.instructions==1 && u.allocation_bytes==usage.required_allocation),
        "{usage:?} {result:?}"
    );
    assert_eq!(
        vm.heap().stats().charged_bytes - before,
        usage.required_allocation
    );
    let value = returned(&mut vm, task);
    assert_eq!(value.as_int(), Some(42));
    vm.heap_mut().commit_derived(output, value).unwrap();
}

#[test]
fn denied_host_read_does_not_raise_a_binding_cycle() {
    let mut package = point_lookup_package(false, false);
    let symbol = package.functions[0].code[0].operands[2];
    package.symbols[symbol as usize] = "value".into();
    let mut vm = load(package);
    let output = vm.heap_mut().alloc_derived(Value::NULL).unwrap();
    vm.heap_mut().begin_derived(output).unwrap();
    let task = vm
        .start(FunctionId(0), &[output], RootOwner(9), Context::Derived)
        .unwrap();
    let denied = SliceBudget {
        instructions: 0,
        ..Default::default()
    };
    assert!(matches!(
        vm.run_slice(task, denied, || 0).unwrap(),
        RunOutcome::BudgetYield(_)
    ));
    vm.heap_mut().end_derived(output).unwrap();
    assert!(returned(&mut vm, task).same_bits(Value::NULL));
}

#[test]
fn derived_host_reads_never_use_a_stale_field_position() {
    for indexed in [false, true] {
        for reorder in [false, true] {
            let mut vm = load(point_lookup_package(indexed, false));
            let fields = vm.heap_mut().alloc_dict().unwrap();
            let position = vm.heap_mut().alloc_string("position").unwrap();
            let repeat = vm.heap_mut().alloc_string("repeat").unwrap();
            vm.heap_mut()
                .dict_store(fields, 0, position, Value::int(42))
                .unwrap();
            vm.heap_mut()
                .dict_store(fields, 1, repeat, Value::bool(false))
                .unwrap();
            let host = vm.heap_mut().alloc_host(fields, &[], None).unwrap();
            vm.heap_mut().observe_host_properties(host, 0, 2).unwrap();
            if !indexed {
                warm_point_lookup(&mut vm, host);
            }
            let output = vm.heap_mut().alloc_derived(Value::NULL).unwrap();
            let root = vm
                .heap_mut()
                .add_root(RootOwner(8), RootKind::Host, output)
                .unwrap();
            vm.heap_mut().begin_derived(output).unwrap();
            let task = if indexed {
                let task = pause_point_lookup(&mut vm, host, Context::Derived);
                pause_matched_lookup(&mut vm, task);
                task
            } else {
                // The named read commits in one instruction, before the host regains control.
                let task = vm
                    .start(FunctionId(0), &[host], RootOwner(9), Context::Derived)
                    .unwrap();
                let first = SliceBudget {
                    instructions: 1,
                    ..Default::default()
                };
                assert!(matches!(vm.run_slice(task, first, || 0).unwrap(),
                    RunOutcome::BudgetYield(u) if u.instructions == 1));
                task
            };
            vm.heap_mut().clear_collection(fields).unwrap();
            if reorder {
                vm.heap_mut()
                    .dict_store(fields, 0, repeat, Value::bool(false))
                    .unwrap();
                vm.heap_mut()
                    .dict_store(fields, 1, position, Value::int(42))
                    .unwrap();
            }
            if indexed {
                fault(&mut vm, task, FaultKind::ConcurrentModification);
            } else {
                assert_eq!(returned(&mut vm, task).as_int(), Some(42));
            }
            vm.heap_mut().end_derived(output).unwrap();
            vm.heap_mut().release_root(root).unwrap();
        }
    }
}
