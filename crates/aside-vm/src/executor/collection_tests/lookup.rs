//! Incremental collection lookup and shape changes.
use super::*;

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
        crate::HostPropertyValidator::new(|_, _, _, _| Err(HeapError::TypeMismatch));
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
