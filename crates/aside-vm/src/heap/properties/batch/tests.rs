use super::*;

fn host(
    heap: &mut Heap,
    values: &[i64],
    writable: bool,
    validator: Option<&'static HostPropertyValidator>,
) -> Value {
    let fields = heap.alloc_dict().unwrap();
    for (index, &value) in values.iter().enumerate() {
        heap.dict_store(
            fields,
            index as u32,
            Value::int(index as i64),
            Value::int(value),
        )
        .unwrap();
    }
    let host = heap.alloc_host(fields, &[], validator).unwrap();
    heap.observe_host_properties(
        host,
        if writable { values.len() as u32 } else { 0 },
        if writable { 0 } else { values.len() as u32 },
    )
    .unwrap();
    host
}
fn id(host: Value, field: u32) -> PropertyId {
    PropertyId { host, field }
}
fn get(heap: &Heap, host: Value, field: u32) -> i64 {
    heap.as_int(heap.host_property(id(host, field)).unwrap())
        .unwrap()
}

#[test]
fn invalid_late_field_cannot_publish_an_earlier_assignment() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let target = host(&mut heap, &[1], true, None);
    assert_eq!(
        heap.write_host_properties(
            &[
                (id(target, 0), Value::int(7)),
                (id(target, 1), Value::int(9))
            ],
            true
        ),
        Err(HeapError::OutOfBounds)
    );
    assert_eq!(get(&heap, target, 0), 1);
}

#[test]
fn authoritative_batch_publishes_readonly_values_and_keeps_connected_constraints_atomic() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let source = host(&mut heap, &[0, 10, 5], false, Some(&RANGE));
    let follower = host(&mut heap, &[5], true, None);
    let reference = heap.alloc_property_ref(id(source, 2), false).unwrap();
    heap.bind_host_property(id(follower, 0), reference).unwrap();
    let writes = [
        (id(source, 0), Value::int(10)),
        (id(source, 1), Value::int(20)),
        (id(source, 2), Value::int(15)),
    ];
    for script in [false, true] {
        assert!(matches!(
            heap.write_host_properties(&writes, script),
            Err(HeapError::ReadOnly)
        ));
    }
    heap.publish_host_properties(&writes).unwrap();
    assert_eq!(
        [
            get(&heap, source, 0),
            get(&heap, source, 1),
            get(&heap, source, 2),
            get(&heap, follower, 0)
        ],
        [10, 20, 15, 15]
    );
    let invalid = [
        (id(source, 0), Value::int(11)),
        (id(source, 2), Value::int(30)),
    ];
    assert!(matches!(
        heap.publish_host_properties(&invalid),
        Err(HeapError::TypeMismatch)
    ));
    assert_eq!(
        [
            get(&heap, source, 0),
            get(&heap, source, 1),
            get(&heap, source, 2),
            get(&heap, follower, 0)
        ],
        [10, 20, 15, 15]
    );
    let other = host(&mut heap, &[16], false, None);
    let replacement = heap.alloc_property_ref(id(other, 0), false).unwrap();
    assert!(matches!(
        heap.publish_host_properties(&[(id(source, 2), replacement)]),
        Err(HeapError::ReadOnly)
    ));
}

#[test]
fn authoritative_batch_budget_failure_changes_no_values_and_warm_publication_reuses_storage() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let target = host(&mut heap, &[0, 0], false, None);
    let writes = [
        (id(target, 0), Value::int(1)),
        (id(target, 1), Value::int(2)),
    ];
    let usage = heap.budget_usage();
    let charge = usage.reserve(usage.remaining_bytes()).unwrap();
    assert!(heap.publish_host_properties(&writes).is_err());
    assert_eq!([get(&heap, target, 0), get(&heap, target, 1)], [0, 0]);
    drop(charge);
    heap.publish_host_properties(&writes).unwrap();
    let before = heap.stats();
    for value in 0..120 {
        heap.publish_host_properties(&[
            (id(target, 0), Value::int(value)),
            (id(target, 1), Value::int(value + 1)),
        ])
        .unwrap();
    }
    assert_eq!(heap.stats().chunk_allocations, before.chunk_allocations);
    assert_eq!(get(&heap, target, 1), 120);
}

static RANGE: HostPropertyValidator = HostPropertyValidator::new(range);

fn range(view: &PropertyRead<'_>, host: Value, _: u32, _: Value) -> Result<(), HeapError> {
    let fields = view.host_fields(host)?;
    let low = view
        .dict_entry(fields, 0)?
        .1
        .as_int()
        .ok_or(HeapError::TypeMismatch)?;
    let high = view
        .dict_entry(fields, 1)?
        .1
        .as_int()
        .ok_or(HeapError::TypeMismatch)?;
    let value = view
        .dict_entry(fields, 2)?
        .1
        .as_int()
        .ok_or(HeapError::TypeMismatch)?;
    if low < high && low <= value && value <= high {
        Ok(())
    } else {
        Err(HeapError::TypeMismatch)
    }
}

#[test]
fn joint_configuration_is_order_independent_and_invalid_values_publish_nothing() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    for order in [
        [0, 1, 2],
        [2, 0, 1],
        [1, 2, 0],
        [0, 2, 1],
        [1, 0, 2],
        [2, 1, 0],
    ] {
        let target = host(&mut heap, &[0, 1, 0], true, Some(&RANGE));
        let next = [10, 20, 15];
        let writes = order.map(|field| (id(target, field), Value::int(next[field as usize])));
        heap.write_host_properties(&writes, true).unwrap();
        assert_eq!(
            [
                get(&heap, target, 0),
                get(&heap, target, 1),
                get(&heap, target, 2)
            ],
            next
        );
        assert_eq!(
            heap.write_host_properties(
                &[
                    (id(target, 0), Value::int(100)),
                    (id(target, 2), Value::int(200))
                ],
                true
            ),
            Err(HeapError::TypeMismatch)
        );
        assert_eq!(
            [
                get(&heap, target, 0),
                get(&heap, target, 1),
                get(&heap, target, 2)
            ],
            next
        );
    }
}
#[test]
fn failed_rebinding_retains_old_value_and_subscription_and_valid_rebinding_replaces_them() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let sources = host(&mut heap, &[1, 20], true, None);
    let a = heap.alloc_property_ref(id(sources, 0), true).unwrap();
    let b = heap.alloc_property_ref(id(sources, 1), true).unwrap();
    let target = host(&mut heap, &[0, 10, 1], true, Some(&RANGE));
    heap.bind_host_property(id(target, 2), a).unwrap();
    assert_eq!(
        heap.write_host_properties(&[(id(target, 2), b)], true),
        Err(HeapError::TypeMismatch)
    );
    heap.write_host_property(id(sources, 0), Value::int(3), true)
        .unwrap();
    assert_eq!(get(&heap, target, 2), 3);
    heap.write_host_properties(
        &[
            (id(target, 0), Value::int(10)),
            (id(target, 1), Value::int(30)),
            (id(target, 2), b),
        ],
        true,
    )
    .unwrap();
    assert_eq!(get(&heap, target, 2), 20);
    heap.write_host_property(id(sources, 0), Value::int(4), true)
        .unwrap();
    assert_eq!(get(&heap, target, 2), 20);
    heap.write_host_property(id(sources, 1), Value::int(21), true)
        .unwrap();
    assert_eq!(get(&heap, target, 2), 21);
}
#[test]
fn aliased_endpoints_reject_conflicting_values_and_coalesce_identical_values() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let source = host(&mut heap, &[1], true, None);
    let reference = heap.alloc_property_ref(id(source, 0), true).unwrap();
    let target = host(&mut heap, &[1, 1], true, None);
    heap.bind_host_property(id(target, 0), reference).unwrap();
    heap.bind_host_property(id(target, 1), reference).unwrap();
    assert_eq!(
        heap.write_host_properties(
            &[
                (id(target, 0), Value::int(2)),
                (id(target, 1), Value::int(3))
            ],
            true
        ),
        Err(HeapError::PropertyConflict)
    );
    assert_eq!(
        [
            get(&heap, source, 0),
            get(&heap, target, 0),
            get(&heap, target, 1)
        ],
        [1, 1, 1]
    );
    let a = heap.int(1 << 50).unwrap();
    let b = heap.int(1 << 50).unwrap();
    assert!(!a.same_bits(b));
    heap.write_host_properties(&[(id(target, 1), a), (id(target, 0), b)], true)
        .unwrap();
    assert_eq!(
        [
            get(&heap, source, 0),
            get(&heap, target, 0),
            get(&heap, target, 1)
        ],
        [1 << 50; 3]
    );
}
#[test]
fn derived_dependencies_follow_candidate_and_existing_alias_paths_before_publication() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let target = host(&mut heap, &[1, 1], true, None);
    let tail = heap.alloc_property_ref(id(target, 1), true).unwrap();
    heap.bind_host_property(id(target, 0), tail).unwrap();
    let output = heap.alloc_derived(Value::NULL).unwrap();
    heap.begin_derived(output).unwrap();
    heap.observe_read(target, Some(0)).unwrap();
    heap.commit_derived(output, Value::int(2)).unwrap();
    let reference = heap.alloc_property_ref(id(output, 0), false).unwrap();
    assert_eq!(
        heap.write_host_properties(&[(id(target, 1), reference)], true),
        Err(HeapError::BindingCycle)
    );
    assert_eq!([get(&heap, target, 0), get(&heap, target, 1)], [1, 1]);
    let next = host(&mut heap, &[0, 0], true, None);
    let next_tail = heap.alloc_property_ref(id(next, 1), true).unwrap();
    let computed = heap.alloc_derived(Value::NULL).unwrap();
    heap.begin_derived(computed).unwrap();
    heap.observe_read(next, Some(0)).unwrap();
    heap.commit_derived(computed, Value::int(2)).unwrap();
    let computed_ref = heap.alloc_property_ref(id(computed, 0), false).unwrap();
    assert_eq!(
        heap.write_host_properties(
            &[(id(next, 0), next_tail), (id(next, 1), computed_ref)],
            true
        ),
        Err(HeapError::BindingCycle)
    );
    assert_eq!([get(&heap, next, 0), get(&heap, next, 1)], [0, 0]);
}
#[test]
fn unbinding_the_last_consumer_needs_no_free_heap_space() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let input = host(&mut heap, &[1; 16], true, None);
    let inner = heap.alloc_derived(Value::NULL).unwrap();
    heap.begin_derived(inner).unwrap();
    for field in 0..16 {
        heap.observe_read(input, Some(field)).unwrap();
    }
    heap.commit_derived(inner, Value::int(1)).unwrap();
    let output = heap.alloc_derived(Value::NULL).unwrap();
    heap.begin_derived(output).unwrap();
    heap.observe_read(inner, Some(0)).unwrap();
    heap.commit_derived(output, Value::int(1)).unwrap();
    let source = heap.alloc_property_ref(id(output, 0), false).unwrap();
    let target = id(host(&mut heap, &[0], true, None), 0);
    let reference = heap.alloc_property_ref(target, true).unwrap();
    // Neither replacing an edge with itself nor moving a second consumer
    // should disconnect the inputs or reserve the final traversal stack.
    heap.bind_host_property(target, source).unwrap();
    heap.bind_host_property(target, source).unwrap();
    let sibling = id(host(&mut heap, &[0], true, None), 0);
    heap.bind_host_property(sibling, source).unwrap();
    let replacement = heap.alloc_property_ref(id(input, 0), true).unwrap();
    heap.bind_host_property(sibling, replacement).unwrap();
    heap.write_host_property(id(input, 0), Value::int(3), false)
        .unwrap();
    assert!(heap.derived_is_queued(inner).unwrap());
    let usage = heap.budget_usage();
    let charge = usage.reserve(usage.remaining_bytes()).unwrap();
    assert_eq!(heap.unbind_property(reference).unwrap().as_int(), Some(1));
    assert!(
        heap.property_binding(target)
            .unwrap()
            .same_bits(Value::NULL)
    );
    assert!(!heap.derived_is_queued(inner).unwrap());
    drop(charge);
    heap.publish_host_property(id(output, 0), Value::int(2))
        .unwrap();
    assert_eq!(get(&heap, target.host, 0), 1);
    assert_eq!(heap.host_property(sibling).unwrap().as_int(), Some(3));
}
