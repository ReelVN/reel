use super::*;
use crate::GcBudget;
fn heap(limit: u32) -> Heap {
    Heap::new(
        SessionEpoch(1),
        HeapLimits {
            max_mutation_values: limit,
            ..Default::default()
        },
    )
    .unwrap()
}
#[test]
fn prefix_updates_charge_only_allocated_capacity() {
    let mut heap = heap(7);
    let target = heap.alloc_array(&[]).unwrap();
    let data: Vec<_> = (0..7 * 255).map(Value::int).collect();
    let before = heap.stats().payload_bytes;
    let allocations = allocation_counter::measure(|| {
        let mut written = 0;
        while written < data.len() {
            let count = heap
                .array_write(target, written as u32, &data[written..])
                .unwrap();
            assert!((1..=7).contains(&count));
            written += count;
        }
    });
    assert_eq!(
        heap.stats().payload_bytes - before,
        allocations.bytes_current as u64
    );
    for (index, value) in data.iter().enumerate() {
        assert!(
            heap.sequence_get(target, index as u32)
                .unwrap()
                .same_bits(*value)
        );
    }
    let old = heap.info(target).unwrap();
    let before = heap.stats();
    let budget = heap.budget_usage();
    let hold = budget.reserve(budget.remaining_bytes()).unwrap();
    assert!(matches!(
        heap.set_field(target, 29, Value::NULL),
        Err(HeapError::ResourceLimit { .. })
    ));
    assert_eq!(heap.sequence_get(target, 29).unwrap().as_int(), Some(29));
    assert_eq!(
        heap.info(target).unwrap().content_version,
        old.content_version
    );
    drop(hold);
    let capacity = allocation_counter::measure(|| {
        assert_eq!(
            heap.array_write(target, 29, &[Value::int(99); 7]).unwrap(),
            7
        );
    });
    assert_eq!(heap.stats().payload_bytes, before.payload_bytes);
    assert_eq!(
        heap.stats().reserved_bytes - before.reserved_bytes,
        capacity.bytes_current as u64
    );
    assert_eq!(
        heap.info(target).unwrap().structure_version,
        old.structure_version
    );
    assert_eq!(
        heap.info(target).unwrap().content_version,
        old.content_version + 1
    );
    for offset in [0, 7, 8, 31, 32, 95, 96, 160, 161, 1784, 1785] {
        let segment = heap.array_segment(target, offset).unwrap();
        assert!(segment.len() <= 7);
        for (i, value) in segment.iter().enumerate() {
            assert!(
                heap.sequence_get(target, offset + i as u32)
                    .unwrap()
                    .same_bits(*value)
            );
        }
    }
    let version = heap.info(target).unwrap().content_version;
    assert_eq!(heap.array_write(target, 1785, &[]).unwrap(), 0);
    assert_eq!(heap.info(target).unwrap().content_version, version);
}
#[test]
fn validation_and_growth_failure_publish_no_partial_prefix() {
    let mut heap = heap(8);
    let target = heap.alloc_array(&[Value::int(0); 8]).unwrap();
    let stale = Value::object(target.object_key().unwrap() ^ (2 << 32));
    let version = heap.info(target).unwrap().content_version;
    assert_eq!(
        heap.array_write(target, 0, &[Value::int(4), stale]),
        Err(HeapError::InvalidHandle)
    );
    assert_eq!(heap.info(target).unwrap().content_version, version);
    assert_eq!(heap.sequence_get(target, 0).unwrap().as_int(), Some(0));
    assert_eq!(
        heap.array_write(target, 9, &[Value::NULL]),
        Err(HeapError::OutOfBounds)
    );
    let used = heap.budget_usage().charged_bytes();
    let extra = heap.append_growth(target, 1).unwrap();
    let reservation = heap
        .budget_usage()
        .reserve(heap.budget_usage().limit() - used - extra + 1)
        .unwrap();
    let reserved = heap.budget_usage().charged_bytes();
    assert!(heap.array_write(target, 8, &[Value::int(9)]).is_err());
    assert_eq!(heap.info(target).unwrap().len, 8);
    assert_eq!(heap.budget_usage().charged_bytes(), reserved);
    drop(reservation);
    assert_eq!(heap.budget_usage().charged_bytes(), used);
    heap.observe_readonly_collection(target).unwrap();
    assert_eq!(
        heap.array_write(target, 0, &[Value::NULL]),
        Err(HeapError::WrongKind)
    );
    assert_eq!(heap.array_move(target, 0, 1), Err(HeapError::WrongKind));
}

#[test]
fn bounded_moves_keep_edges_alive_across_a_partial_collection() {
    for (from, to) in [(2, 152), (152, 2)] {
        let mut heap = heap(7);
        let target = heap.alloc_array(&[]).unwrap();
        let mut expected = Vec::new();
        for index in 0..160 {
            let child = heap.alloc_array(&[Value::int(index)]).unwrap();
            expected.push(heap.handle(child).unwrap());
            heap.array_push(target, child).unwrap();
        }
        let version = heap.info(target).unwrap().content_version;
        assert_eq!(
            heap.array_move(target, from, 160),
            Err(HeapError::OutOfBounds)
        );
        assert_eq!(heap.array_move(target, from, from).unwrap(), from);
        assert_eq!(heap.info(target).unwrap().content_version, version);

        heap.add_root(RootOwner(1), RootKind::Work, target).unwrap();
        heap.begin_collection().unwrap();
        let key = heap.key(target).unwrap();
        let step = GcBudget {
            units: 1,
            ..Default::default()
        };
        while heap.scan_offset(key) < 33 {
            heap.gc_step(step).unwrap();
        }
        assert_eq!(heap.phase(), GcPhase::Mark);
        let used = heap.budget_usage().charged_bytes();
        let mut position = from;
        while position != to {
            let next = heap.array_move(target, position, to).unwrap();
            assert_eq!(position.abs_diff(next), position.abs_diff(to).min(7));
            position = next;
        }
        assert_eq!(heap.budget_usage().charged_bytes(), used);
        while heap.phase() != GcPhase::Idle {
            heap.gc_step(step).unwrap();
        }
        let moved = expected.remove(from as usize);
        expected.insert(to as usize, moved);
        for (index, handle) in expected.into_iter().enumerate() {
            let actual = heap.sequence_get(target, index as u32).unwrap();
            assert!(heap.import_handle(handle).unwrap().same_bits(actual));
        }
    }
}
#[test]
fn copied_and_repeated_objects_are_shaded_after_the_destination_is_scanned() {
    let mut heap = heap(8);
    let target = heap.alloc_array(&[Value::NULL; 4]).unwrap();
    let child = heap.alloc_array(&[Value::int(9)]).unwrap();
    let handle = heap.handle(child).unwrap();
    let repeated = heap.alloc_array(&[Value::int(12)]).unwrap();
    let repeated_handle = heap.handle(repeated).unwrap();
    heap.add_root(RootOwner(1), RootKind::Work, target).unwrap();
    heap.begin_collection().unwrap();
    let key = heap.key(target).unwrap();
    for _ in 0..1000 {
        if heap.scan_offset(key) == 4 {
            break;
        }
        heap.gc_step(GcBudget {
            units: 1,
            ..Default::default()
        })
        .unwrap();
    }
    assert_eq!(heap.phase(), GcPhase::Mark);
    assert_eq!(heap.scan_offset(key), 4);
    heap.array_write(target, 0, &[child]).unwrap();
    assert_eq!(heap.array_append_repeated(target, repeated, 12).unwrap(), 8);
    while heap.phase() != GcPhase::Idle {
        heap.gc_step(GcBudget {
            units: 1,
            ..Default::default()
        })
        .unwrap();
    }
    assert!(heap.import_handle(handle).unwrap().same_bits(child));
    assert!(heap.sequence_get(target, 0).unwrap().same_bits(child));
    assert!(
        heap.import_handle(repeated_handle)
            .unwrap()
            .same_bits(repeated)
    );
    for index in 4..12 {
        assert!(
            heap.sequence_get(target, index)
                .unwrap()
                .same_bits(repeated)
        );
    }
}
