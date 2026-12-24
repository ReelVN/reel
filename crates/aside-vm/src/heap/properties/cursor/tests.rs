use super::*;
#[test]
fn configuration_index_handles_branch_writes_split_at_each_byte_limit() {
    for bytes in [1, 3, 4, 5, 12, 4096] {
        let mut heap = Heap::new(
            SessionEpoch(1),
            HeapLimits {
                max_mutation_bytes: bytes,
                ..Default::default()
            },
        )
        .unwrap();
        let source = host(&mut heap, 0);
        let reference = heap.alloc_property_ref(source, true).unwrap();
        let mut followers = Vec::new();
        for _ in 0..64 {
            let follower = host(&mut heap, 0);
            heap.bind_host_property(follower, reference).unwrap();
            followers.push(follower);
        }
        let plan = heap.begin_property_batch(true).unwrap();
        let writes = [(source, Value::int(7))];
        loop {
            let allowance = heap.property_batch_required_work(plan).unwrap().max(32);
            if let PropertyBatchProgress::Prepared {
                required_commit_work,
                ..
            } = heap.step_property_batch(plan, &writes, allowance).unwrap()
            {
                heap.commit_property_batch(plan, &writes, required_commit_work)
                    .unwrap();
                break;
            }
        }
        assert_eq!(heap.host_property(source).unwrap().as_int(), Some(7));
        for follower in followers {
            assert_eq!(heap.host_property(follower).unwrap().as_int(), Some(7));
        }
    }
}

pub(super) fn host(heap: &mut Heap, value: i64) -> PropertyId {
    let fields = heap.alloc_dict().unwrap();
    heap.dict_store(fields, 0, Value::int(0), Value::int(value))
        .unwrap();
    let host = heap.alloc_host(fields, &[], None).unwrap();
    heap.observe_host_properties(host, 1, 0).unwrap();
    PropertyId { host, field: 0 }
}

#[test]
fn rebind_publishes_to_the_subscriber_without_writing_the_animation_source() {
    for path in 0..3 {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let source = host(&mut heap, 7);
        let target = host(&mut heap, 0);
        let sibling = host(&mut heap, 0);
        let reference = heap.alloc_property_ref(source, true).unwrap();
        heap.bind_host_property(sibling, reference).unwrap();
        heap.track_host_writes(source.host).unwrap();
        heap.track_host_writes(target.host).unwrap();
        heap.track_host_writes(sibling.host).unwrap();
        let writes = [(target, reference)];
        match path {
            0 => heap.write_host_properties(&writes, true).unwrap(),
            1 => assert!(matches!(
                heap.try_write_host_properties(&writes, true, u64::MAX)
                    .unwrap(),
                PropertyBatchProgress::Committed { .. }
            )),
            _ => {
                let plan = heap.begin_property_batch(true).unwrap();
                loop {
                    if let PropertyBatchProgress::Prepared {
                        required_commit_work,
                        ..
                    } = heap.step_property_batch(plan, &writes, u64::MAX).unwrap()
                    {
                        heap.commit_property_batch(plan, &writes, required_commit_work)
                            .unwrap();
                        break;
                    }
                }
            }
        }
        assert_eq!(heap.host_write_version(source.host, 0).unwrap(), 0);
        assert_eq!(heap.host_write_version(sibling.host, 0).unwrap(), 0);
        assert_eq!(heap.host_write_version(target.host, 0).unwrap(), 1);
        assert_eq!(heap.host_property(target).unwrap().as_int(), Some(7));
        heap.write_host_property(source, Value::int(9), false)
            .unwrap();
        assert_eq!(heap.host_property(target).unwrap().as_int(), Some(9));
        assert_eq!(heap.host_property(sibling).unwrap().as_int(), Some(9));
    }
}

#[test]
fn per_call_plans_interleave_with_unrelated_writes_and_survive_incremental_gc() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let first = host(&mut heap, 0);
    let second = host(&mut heap, 0);
    let unrelated = host(&mut heap, 0);
    let roots = heap
        .alloc_array(&[first.host, second.host, unrelated.host])
        .unwrap();
    let root = heap.add_root(RootOwner(1), RootKind::Host, roots).unwrap();
    let reference = heap.alloc_property_ref(first, true).unwrap();
    for _ in 0..100 {
        let follower = host(&mut heap, 0);
        heap.bind_host_property(follower, reference).unwrap();
        heap.array_push(roots, follower.host).unwrap();
    }
    heap.binding_revision = 1 << 53;
    let a = heap.begin_property_batch(true).unwrap();
    let b = heap.begin_property_batch(true).unwrap();
    heap.array_push(roots, a.value()).unwrap();
    heap.array_push(roots, b.value()).unwrap();
    let first_writes = [(first, Value::int(10))];
    let second_writes = [(second, Value::int(20))];
    let mut a_done = false;
    let mut b_done = false;
    for tick in 0..10_000 {
        heap.write_host_property(unrelated, Value::int(tick), true)
            .unwrap();
        for (plan, writes, done) in [
            (a, &first_writes, &mut a_done),
            (b, &second_writes, &mut b_done),
        ] {
            if *done {
                continue;
            }
            if let PropertyBatchProgress::Prepared {
                required_commit_work,
                ..
            } = heap
                .step_property_batch(
                    plan,
                    writes,
                    heap.property_batch_required_work(plan).unwrap().max(32),
                )
                .unwrap()
            {
                assert_eq!(
                    heap.commit_property_batch(plan, writes, required_commit_work - 1)
                        .unwrap(),
                    PropertyBatchProgress::Prepared {
                        work: 0,
                        required_commit_work
                    }
                );
                *done = matches!(
                    heap.commit_property_batch(plan, writes, required_commit_work)
                        .unwrap(),
                    PropertyBatchProgress::Committed { .. }
                );
            }
        }
        if a_done && b_done {
            break;
        }
        if heap.phase() == GcPhase::Idle {
            heap.begin_collection().unwrap();
        }
        heap.gc_step(crate::GcBudget {
            units: 1,
            ..Default::default()
        })
        .unwrap();
    }
    assert!(a_done && b_done, "independent plans must make progress");
    assert_eq!(heap.host_property(first).unwrap().as_int(), Some(10));
    assert_eq!(heap.host_property(second).unwrap().as_int(), Some(20));
    heap.release_root(root).unwrap();
}
#[test]
fn writeback_required_after_preparation_blocks_a_readonly_rebind() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let source = host(&mut heap, 7);
    let target = host(&mut heap, 1);
    let writes = [(target, heap.alloc_property_ref(source, false).unwrap())];
    let plan = heap.begin_property_batch(true).unwrap();
    let required = loop {
        if let PropertyBatchProgress::Prepared {
            required_commit_work,
            ..
        } = heap.step_property_batch(plan, &writes, u64::MAX).unwrap()
        {
            break required_commit_work;
        }
    };

    heap.require_writable_property(target).unwrap();
    assert_eq!(
        heap.commit_property_batch(plan, &writes, required - 1)
            .unwrap(),
        PropertyBatchProgress::Prepared {
            work: 0,
            required_commit_work: required
        }
    );
    let progress = heap.commit_property_batch(plan, &writes, required).unwrap();
    assert!(
        matches!(progress, PropertyBatchProgress::Preparing { work, .. } if work <= required),
        "expected a restart under the new writeback constraint, got {progress:?}"
    );
    assert_eq!(
        heap.step_property_batch(plan, &writes, u64::MAX),
        Err(HeapError::ReadOnly)
    );
    assert!(
        heap.property_binding(target)
            .unwrap()
            .same_bits(Value::NULL)
    );
    assert_eq!(heap.host_property(target).unwrap().as_int(), Some(1));
}

#[test]
fn changed_read_host_restarts_before_publication_and_cancellation_leaves_bindings_alone() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let property = host(&mut heap, 1);
    let plan = heap.begin_property_batch(true).unwrap();
    let writes = [(property, Value::int(2))];
    loop {
        if matches!(
            heap.step_property_batch(
                plan,
                &writes,
                heap.property_batch_required_work(plan).unwrap().max(32)
            )
            .unwrap(),
            PropertyBatchProgress::Prepared { .. }
        ) {
            break;
        }
    }
    heap.write_host_property(property, Value::int(9), true)
        .unwrap();
    assert!(matches!(
        heap.commit_property_batch(plan, &writes, u64::MAX).unwrap(),
        PropertyBatchProgress::Preparing { .. }
    ));
    assert_eq!(heap.host_property(property).unwrap().as_int(), Some(9));
    assert!(
        heap.property_binding(property)
            .unwrap()
            .same_bits(Value::NULL)
    );

    let source = host(&mut heap, 4);
    let reference = heap.alloc_property_ref(source, true).unwrap();
    let binding = [(property, reference)];
    let plan = heap.begin_property_batch(true).unwrap();
    while !matches!(
        heap.step_property_batch(plan, &binding, u64::MAX).unwrap(),
        PropertyBatchProgress::Prepared { .. }
    ) {}
    heap.write_host_property(source, Value::int(5), false)
        .unwrap();
    assert!(matches!(
        heap.commit_property_batch(plan, &binding, u64::MAX)
            .unwrap(),
        PropertyBatchProgress::Preparing { .. }
    ));
    assert!(
        heap.property_binding(property)
            .unwrap()
            .same_bits(Value::NULL)
    );
}
