use super::*;
#[test]
fn abandoned_batch_cannot_resume_after_collection_has_claimed_it() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let target = host(&mut heap, 1);
    heap.add_root(RootOwner(1), RootKind::Host, target.host)
        .unwrap();
    let batch = heap.begin_property_batch(true).unwrap();
    heap.begin_collection().unwrap();
    heap.gc_step(crate::GcBudget {
        bytes: 0,
        ..heap.gc_budget()
    })
    .unwrap();
    assert_eq!(
        heap.property_batch_required_work(batch),
        Err(HeapError::InvalidHandle)
    );
    assert_eq!(
        heap.step_property_batch(batch, &[(target, Value::int(2))], u64::MAX),
        Err(HeapError::InvalidHandle)
    );
    while heap.phase() != crate::GcPhase::Idle {
        heap.gc_step(heap.gc_budget()).unwrap();
    }
    assert_eq!(heap.host_property(target).unwrap().as_int(), Some(1));
}

#[test]
fn changing_write_permissions_invalidates_prepared_writes() {
    for (alias, grant) in [(false, 32), (false, u64::MAX), (true, u64::MAX)] {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let fields = heap.alloc_dict().unwrap();
        heap.dict_store(fields, 0, Value::int(0), Value::int(1))
            .unwrap();
        let source = PropertyId {
            host: heap.alloc_host(fields, &[], None).unwrap(),
            field: 0,
        };
        let target = if alias {
            heap.observe_host_properties(source.host, 1, 0).unwrap();
            let target = host(&mut heap, 0);
            let reference = heap.alloc_property_ref(source, true).unwrap();
            heap.bind_host_property(target, reference).unwrap();
            target
        } else {
            source
        };
        let plan = heap.begin_property_batch(true).unwrap();
        let writes = [(target, Value::int(9))];
        heap.step_property_batch(plan, &writes, grant).unwrap();
        heap.observe_host_properties(source.host, 0, 1).unwrap();
        let (pending, progress) = heap
            .configure_host_properties(Some(plan), &writes, u64::MAX)
            .unwrap();
        assert!(pending.is_some());
        assert!(matches!(progress, PropertyBatchProgress::Preparing { .. }));
        assert_eq!(
            heap.step_property_batch(plan, &writes, u64::MAX),
            Err(HeapError::ReadOnly)
        );
        assert_eq!(heap.host_property(source).unwrap().as_int(), Some(1));
    }
}
#[test]
fn paused_publication_keeps_live_followers_when_dead_ones_are_pruned() {
    for grant in (32..=640).step_by(32) {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let source = host(&mut heap, 1);
        let reference = heap.alloc_property_ref(source, true).unwrap();
        let dead = host(&mut heap, 0);
        let live = host(&mut heap, 0);
        heap.bind_host_property(dead, reference).unwrap();
        heap.bind_host_property(live, reference).unwrap();
        heap.add_root(RootOwner(1), RootKind::Host, live.host)
            .unwrap();
        heap.begin_collection().unwrap();
        while heap.phase() != crate::GcPhase::Idle {
            heap.gc_step(crate::GcBudget::default()).unwrap();
        }
        let writes = [(source, Value::int(7))];
        let batch = heap.begin_property_batch(true).unwrap();
        heap.step_property_batch(batch, &writes, grant).unwrap();
        heap.validate_property_write(source, Value::int(3)).unwrap();
        let (_, progress) = heap
            .configure_host_properties(Some(batch), &writes, u64::MAX)
            .unwrap();
        assert!(matches!(progress, PropertyBatchProgress::Committed { .. }));
        assert_eq!(
            heap.host_property(live).unwrap().as_int(),
            Some(7),
            "grant {grant}"
        );
    }
}
#[test]
fn replacing_dependencies_during_a_binding_scan_restarts_with_live_inputs() {
    for grant in (32..=2048).step_by(32) {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let sources = [host(&mut heap, 1), host(&mut heap, 2), host(&mut heap, 3)];
        let output = heap.alloc_derived(Value::NULL).unwrap();
        let refresh = |heap: &mut Heap, inputs: &[PropertyId]| {
            heap.begin_derived(output).unwrap();
            for p in inputs {
                heap.observe_read(p.host, Some(p.field)).unwrap();
            }
            heap.commit_derived(output, Value::int(5)).unwrap();
        };
        refresh(&mut heap, &sources[..2]);
        let reference = heap
            .alloc_property_ref(
                PropertyId {
                    host: output,
                    field: 0,
                },
                false,
            )
            .unwrap();
        let target = host(&mut heap, 0);
        let writes = [(target, reference)];
        let batch = heap.begin_property_batch(true).unwrap();
        heap.step_property_batch(batch, &writes, grant).unwrap();
        refresh(&mut heap, &sources[2..]);
        let mut pending = Some(batch);
        for _ in 0..3 {
            (pending, _) = heap
                .configure_host_properties(pending, &writes, u64::MAX)
                .unwrap();
            if pending.is_none() {
                break;
            }
        }
        assert_eq!(
            heap.host_property(target).unwrap().as_int(),
            Some(5),
            "grant {grant}"
        );
    }
}
#[test]
fn fanout_survives_an_index_resize_with_a_single_step_grant() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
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
            heap.commit_property_batch(plan, required_commit_work)
                .unwrap();
            break;
        }
    }
    assert_eq!(heap.host_property(source).unwrap().as_int(), Some(7));
    for follower in followers {
        assert_eq!(heap.host_property(follower).unwrap().as_int(), Some(7));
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
    heap.write_host_properties(&writes, true).unwrap();
    assert_eq!(heap.host_write_version(source.host, 0).unwrap(), 0);
    assert_eq!(heap.host_write_version(sibling.host, 0).unwrap(), 0);
    assert_eq!(heap.host_write_version(target.host, 0).unwrap(), 1);
    assert_eq!(heap.host_property(target).unwrap().as_int(), Some(7));
    heap.write_host_property(source, Value::int(9), false)
        .unwrap();
    assert_eq!(heap.host_property(target).unwrap().as_int(), Some(9));
    assert_eq!(heap.host_property(sibling).unwrap().as_int(), Some(9));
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
                    heap.commit_property_batch(plan, required_commit_work - 1)
                        .unwrap(),
                    PropertyBatchProgress::Prepared {
                        work: 0,
                        required_commit_work
                    }
                );
                *done = matches!(
                    heap.commit_property_batch(plan, required_commit_work)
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
        heap.commit_property_batch(plan, required - 1).unwrap(),
        PropertyBatchProgress::Prepared {
            work: 0,
            required_commit_work: required
        }
    );
    let progress = heap.commit_property_batch(plan, required).unwrap();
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
        heap.commit_property_batch(plan, u64::MAX).unwrap(),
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
        heap.commit_property_batch(plan, u64::MAX).unwrap(),
        PropertyBatchProgress::Preparing { .. }
    ));
    assert!(
        heap.property_binding(property)
            .unwrap()
            .same_bits(Value::NULL)
    );
}
