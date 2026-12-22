use super::*;

static SELECTION: HostPropertyValidator =
    HostPropertyValidator::new("test.selection", 1, selection);

fn selection(view: &PropertyRead<'_>, host: Value, _: u32, _: Value) -> Result<(), HeapError> {
    let length = view.read(PropertyId { host, field: 0 })?.as_int().unwrap();
    let caret = view.read(PropertyId { host, field: 1 })?.as_int().unwrap();
    if 0 <= caret && caret <= length {
        Ok(())
    } else {
        Err(HeapError::TypeMismatch)
    }
}

fn service(heap: &mut Heap) -> Value {
    let fields = heap.alloc_table().unwrap();
    for field in 0..2 {
        heap.table_store(fields, field, Value::int(field.into()), Value::int(0))
            .unwrap();
    }
    let host = heap.alloc_host(fields, &[], Some(&SELECTION)).unwrap();
    heap.observe_host_properties(host, 0, 2).unwrap();
    host
}

fn writes(host: Value, length: i64, caret: i64) -> [(PropertyId, Value); 2] {
    [
        (PropertyId { host, field: 0 }, Value::int(length)),
        (PropertyId { host, field: 1 }, Value::int(caret)),
    ]
}

fn values(heap: &Heap, host: Value) -> [i64; 2] {
    std::array::from_fn(|field| {
        heap.host_property(PropertyId {
            host,
            field: field as u32,
        })
        .unwrap()
        .as_int()
        .unwrap()
    })
}

fn prepare(
    heap: &mut Heap,
    plan: PropertyBatch,
    writes: &dyn PropertyWrites,
) -> Result<(u64, u64), HeapError> {
    let mut slices = 0;
    loop {
        slices += 1;
        assert!(slices < 100_000);
        let allowance = heap.property_batch_required_work(plan)?.max(32);
        match heap.step_property_batch(plan, writes, allowance)? {
            PropertyBatchProgress::Preparing { work, .. } => assert!(work <= allowance),
            PropertyBatchProgress::Prepared {
                work,
                required_commit_work,
            } => {
                assert!(work <= allowance);
                return Ok((required_commit_work, slices));
            }
            PropertyBatchProgress::Committed { .. } => panic!("preparation published values"),
        }
    }
}

#[test]
fn property_validator_reads_recheck_a_peer_before_single_field_publication() {
    static LIMIT: HostPropertyValidator =
        HostPropertyValidator::new("test.limit", 1, |view, host, _, value| {
            let limit = view.read(PropertyId {
                host: view.host_payload(host, 0)?,
                field: 0,
            })?;
            if value.as_int().unwrap() > limit.as_int().unwrap() {
                return Err(HeapError::TypeMismatch);
            }
            Ok(())
        });
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let peer = super::tests::host(&mut heap, 10);
    let fields = heap.alloc_table().unwrap();
    heap.table_store(fields, 0, Value::int(0), Value::int(1))
        .unwrap();
    let host = heap.alloc_host(fields, &[peer.host], Some(&LIMIT)).unwrap();
    heap.observe_host_properties(host, 0, 1).unwrap();
    let target = PropertyId { host, field: 0 };
    let writes = [(target, Value::int(5))];
    let plan = heap.begin_host_publication().unwrap();
    let (required, _) = prepare(&mut heap, plan, &writes).unwrap();
    heap.write_host_property(peer, Value::int(3), false)
        .unwrap();
    assert_eq!(
        heap.commit_property_batch(plan, &writes, required),
        Err(HeapError::TypeMismatch)
    );
    assert!(heap.property_configuration_work() <= required);
    assert_eq!(heap.host_property(target).unwrap().as_int(), Some(1));
}

#[test]
fn numeric_bindings_map_each_edge_before_atomic_publication() {
    for path in 0..3 {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let source = super::tests::host(&mut heap, 2);
        let first = super::tests::host(&mut heap, 0);
        let second = super::tests::host(&mut heap, 0);
        let mirror = heap
            .alloc_numeric_property_ref(source, Value::int(-2), Value::int(4))
            .unwrap();
        let shift = heap
            .alloc_numeric_property_ref(first, Value::float(0.5), Value::int(1))
            .unwrap();
        let writes = [(second, shift), (first, mirror), (source, Value::int(3))];
        let update = [(source, Value::int(5))];
        for writes in [&writes as &dyn PropertyWrites, &update] {
            match path {
                0 => heap.write_host_properties(writes, false).unwrap(),
                1 => assert!(matches!(
                    heap.try_write_host_properties(writes, false, u64::MAX)
                        .unwrap(),
                    PropertyBatchProgress::Committed { .. }
                )),
                _ => {
                    let plan = heap.begin_property_batch(false).unwrap();
                    let (required, _) = prepare(&mut heap, plan, writes).unwrap();
                    heap.commit_property_batch(plan, writes, required).unwrap();
                }
            }
            let x = heap.host_property(source).unwrap().as_int().unwrap() as f64;
            assert_eq!(
                heap.host_property(first).unwrap().as_float(),
                Some(4. - 2. * x)
            );
            assert_eq!(heap.host_property(second).unwrap().as_float(), Some(3. - x));
        }
        assert_eq!(
            heap.write_host_property(second, Value::int(7), true),
            Err(HeapError::ReadOnly)
        );
        assert_eq!(
            heap.publish_host_property(second, Value::int(7)),
            Err(HeapError::ReadOnly)
        );
        assert_eq!(
            heap.publish_host_properties(&[(second, Value::int(7))]),
            Err(HeapError::ReadOnly)
        );
        assert!(
            heap.write_host_property(source, Value::float(f64::MAX), true)
                .is_err()
        );
        assert_eq!(heap.host_property(source).unwrap().as_int(), Some(5));
        let before = heap.stats();
        for value in 0..120 {
            heap.write_host_property(source, Value::int(value), false)
                .unwrap();
        }
        assert_eq!(heap.stats().chunk_allocations, before.chunk_allocations);
        assert_eq!(heap.host_property(second).unwrap().as_float(), Some(-116.));
    }
}

#[test]
fn publication_slices_readonly_fanout_and_commits_connected_values_together() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let source = service(&mut heap);
    let reference = heap
        .alloc_property_ref(
            PropertyId {
                host: source,
                field: 1,
            },
            false,
        )
        .unwrap();
    let mut followers = Vec::new();
    for _ in 0..256 {
        let follower = super::tests::host(&mut heap, 0);
        heap.bind_host_property(follower, reference).unwrap();
        followers.push(follower);
    }
    let update = writes(source, 12, 10);
    let plan = heap.begin_host_publication().unwrap();
    let (required, slices) = prepare(&mut heap, plan, &update).unwrap();
    assert!(slices > 256);
    assert_eq!(values(&heap, source), [0, 0]);
    assert!(matches!(
        heap.commit_property_batch(plan, &update, required - 1)
            .unwrap(),
        PropertyBatchProgress::Prepared { work: 0, .. }
    ));
    assert_eq!(values(&heap, source), [0, 0]);
    for &follower in &followers {
        assert_eq!(heap.host_property(follower).unwrap().as_int(), Some(0));
    }
    assert!(
        matches!(heap.commit_property_batch(plan, &update, required).unwrap(), PropertyBatchProgress::Committed { work } if work <= required)
    );
    assert_eq!(values(&heap, source), [12, 10]);
    for follower in followers {
        assert_eq!(heap.host_property(follower).unwrap().as_int(), Some(10));
    }
    eprintln!(
        "authoritative publication: followers=256 preparation_slices={slices} required_commit_work={required}"
    );
}

#[test]
fn publication_preserves_validation_and_binding_permissions_across_restarts() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let source = service(&mut heap);
    for script in [false, true] {
        let ordinary = heap.begin_property_batch(script).unwrap();
        assert_eq!(
            prepare(&mut heap, ordinary, &writes(source, 12, 10)),
            Err(HeapError::ReadOnly)
        );
    }
    let invalid = heap.begin_host_publication().unwrap();
    assert_eq!(
        prepare(&mut heap, invalid, &writes(source, 5, 9)),
        Err(HeapError::TypeMismatch)
    );
    assert_eq!(values(&heap, source), [0, 0]);

    let other = super::tests::host(&mut heap, 3);
    let reference = heap.alloc_property_ref(other, true).unwrap();
    let rebound = heap.begin_host_publication().unwrap();
    assert_eq!(
        prepare(
            &mut heap,
            rebound,
            &[(
                PropertyId {
                    host: source,
                    field: 0
                },
                reference
            )]
        ),
        Err(HeapError::ReadOnly)
    );
    let plan = heap.begin_host_publication().unwrap();
    let update = writes(source, 12, 10);
    let (required, _) = prepare(&mut heap, plan, &update).unwrap();
    heap.publish_host_properties(&writes(source, 2, 1)).unwrap();
    assert!(matches!(
        heap.commit_property_batch(plan, &update, required).unwrap(),
        PropertyBatchProgress::Preparing { .. }
    ));
    assert_eq!(values(&heap, source), [2, 1]);
    let (required, _) = prepare(&mut heap, plan, &update).unwrap();
    heap.commit_property_batch(plan, &update, required).unwrap();
    assert_eq!(values(&heap, source), [12, 10]);
}

#[test]
fn publication_permission_and_original_inputs_survive_gc_and_snapshot() {
    use crate::heap::snapshot::test_support::{frame_slots, roundtrip_heap};
    use crate::snapshot::SnapshotRegistry;
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let slots = frame_slots(&mut heap);
    let source = service(&mut heap);
    let follower = super::tests::host(&mut heap, 0);
    let mapped = heap
        .alloc_numeric_property_ref(
            PropertyId {
                host: source,
                field: 1,
            },
            Value::int(-2),
            Value::int(1),
        )
        .unwrap();
    heap.bind_host_property(follower, mapped).unwrap();
    let update = writes(source, 12, 10);
    let plan = heap.begin_host_publication().unwrap();
    let roots = heap
        .alloc_array(&[source, plan.value(), follower.host])
        .unwrap();
    heap.add_root(RootOwner(1), RootKind::Host, roots).unwrap();
    for _ in 0..9 {
        let allowance = heap.property_batch_required_work(plan).unwrap().max(32);
        heap.step_property_batch(plan, &update, allowance).unwrap();
        if heap.phase() == GcPhase::Idle {
            heap.begin_collection().unwrap();
        }
        heap.gc_step(crate::GcBudget {
            units: 1,
            ..Default::default()
        })
        .unwrap();
    }
    while heap.phase() != GcPhase::Idle {
        heap.gc_step(crate::GcBudget::default()).unwrap();
    }
    let mut registry = SnapshotRegistry::default();
    registry.register_validator(&SELECTION).unwrap();
    let (mut restored, _restored_slots, map) = roundtrip_heap(&heap, &slots, &registry);
    let source = map.value(source).unwrap();
    let mapped = map.value(mapped).unwrap();
    let follower = PropertyId {
        host: map.value(follower.host).unwrap(),
        field: 0,
    };
    assert_eq!(
        restored.property_argument(mapped).unwrap().as_float(),
        Some(1.)
    );
    let plan = PropertyBatch::from_value(map.value(plan.value()).unwrap());
    let update = writes(source, 12, 10);
    assert_eq!(values(&restored, source), [0, 0]);
    let (required, _) = prepare(&mut restored, plan, &update).unwrap();
    restored
        .commit_property_batch(plan, &update, required)
        .unwrap();
    assert_eq!(values(&restored, source), [12, 10]);
    assert_eq!(
        restored.host_property(follower).unwrap().as_float(),
        Some(-19.)
    );
    assert!(!restored.property_source(follower).unwrap().1);
}
