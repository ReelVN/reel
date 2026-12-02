use super::*;
use crate::GcBudget;

#[test]
fn projection_watermark_covers_value_writes_private_payload_and_collection() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let table = heap.alloc_table().unwrap();
    let name = heap.alloc_string("value").unwrap();
    heap.table_store(table, 0, name, Value::int(1)).unwrap();
    let host = heap.alloc_host(table, &[Value::NULL], None).unwrap();
    heap.observe_host_properties(host, 1, 0).unwrap();
    let array = heap.alloc_array(&[Value::int(1)]).unwrap();
    let cell = heap.alloc_cell(Value::int(1)).unwrap();
    let buffer = heap.alloc_byte_buffer(b"a").unwrap();
    let mut changed = |edit: &mut dyn FnMut(&mut Heap) -> Result<(), HeapError>| {
        let before = heap.mutation_revision();
        edit(&mut heap).unwrap();
        assert_ne!(heap.mutation_revision(), before);
    };
    changed(&mut |h| h.table_store(table, 0, name, Value::int(2)));
    changed(&mut |h| h.observe_host_properties(host, 1, 0));
    changed(&mut |h| h.write_host_property(PropertyId { host, field: 0 }, Value::int(3), true));
    changed(&mut |h| h.set_host_payload(host, 0, Value::int(4)));
    changed(&mut |h| h.set_field(array, 0, Value::int(5)));
    changed(&mut |h| h.array_push(array, Value::int(6)));
    changed(&mut |h| h.array_swap(array, 0, 1));
    changed(&mut |h| h.array_pop(array).map(|_| ()));
    changed(&mut |h| h.clear_collection(array));
    changed(&mut |h| h.cell_write(cell, Value::int(7)));
    changed(&mut |h| h.bytes_append(buffer, b"b"));
    changed(&mut |h| h.seal_bytes(buffer));
    changed(&mut |h| h.observe_readonly_collection(array));
    let before = heap.mutation_revision();
    assert_eq!(heap.table_entry(table, 0).unwrap().1.as_int(), Some(3));
    assert_eq!(heap.host_payload(host, 0).unwrap().as_int(), Some(4));
    assert_eq!(
        heap.mutation_revision(),
        before,
        "reads preserve cached projections"
    );
    let handle = heap.handle(host).unwrap();
    collect(&mut heap);
    assert!(heap.import_handle(handle).is_err());
    assert_ne!(heap.mutation_revision(), before);
    let rebuilt = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    assert_ne!(
        heap.id(),
        rebuilt.id(),
        "new heaps never reuse cached stamps"
    );
}

fn collect(h: &mut Heap) {
    h.begin_collection().unwrap();
    while h.phase() != GcPhase::Idle {
        h.gc_step(GcBudget::default()).unwrap();
    }
}
#[test]
fn entity_page_admission_and_drop_refund_only_owned_storage() {
    let limits = HeapLimits {
        max_objects: 3,
        ..HeapLimits::default()
    };
    let mut probe = Heap::new(SessionEpoch(1), limits).unwrap();
    let initial = probe.stats().reserved_bytes;
    probe.alloc_cell(Value::NULL).unwrap();
    let populated = probe.stats().reserved_bytes;
    assert!(
        populated - initial < 2_048,
        "small host quotas need no full 32-object page"
    );
    drop(probe);
    for extra in [0, 128, populated - initial] {
        let mut observation = None;
        let allocation = allocation_counter::measure(|| {
            let mut h = Heap::new(
                SessionEpoch(1),
                HeapLimits {
                    max_bytes: initial + extra,
                    ..limits
                },
            )
            .unwrap();
            observation = Some(h.budget_usage());
            let result = h.alloc_cell(Value::int(42));
            if extra == populated - initial {
                assert_eq!(h.cell_read(result.unwrap()).unwrap().as_int(), Some(42));
                collect(&mut h);
                assert_eq!(h.stats().live_objects, 0);
                h.alloc_cell(Value::int(7)).unwrap();
            } else {
                assert!(matches!(result, Err(HeapError::ResourceLimit { .. })));
                assert_eq!(h.stats().live_objects, 0);
                if extra != 0 {
                    assert!(
                        h.stats().reserved_bytes > initial,
                        "failed page allocation retains its admitted page directory"
                    );
                }
            }
            assert_eq!(h.stats().charged_bytes, h.stats().reserved_bytes);
            drop(h);
        });
        assert_eq!(observation.unwrap().charged_bytes(), BOOK_BYTES);
        assert_eq!(
            allocation.bytes_current as u64, BOOK_BYTES,
            "only the retained budget observer remains allocated"
        );
    }
}

#[test]
fn retirement_keeps_all_old_object_and_root_handles_invalid() {
    let limits = HeapLimits {
        max_objects: 3,
        max_roots: 3,
        ..HeapLimits::default()
    };
    let mut h = Heap::with_retirement(SessionEpoch(1), limits, 3).unwrap();
    let mut old = Vec::new();
    let mut tokens = Vec::new();
    for _ in 0..6 {
        let a = h.alloc_array(&[]).unwrap();
        let token = h.add_root(RootOwner(0), RootKind::Host, a).unwrap();
        old.push(h.handle(a).unwrap());
        tokens.push(token);
        h.release_root(token).unwrap();
        collect(&mut h);
        for &handle in &old {
            assert_eq!(
                h.import_handle(handle).unwrap_err(),
                HeapError::InvalidHandle
            );
        }
        for &token in &tokens {
            assert_eq!(h.root_value(token).unwrap_err(), HeapError::InvalidRoot);
        }
    }
    assert_eq!(h.stats().retired_objects, 3);
    assert_eq!(h.stats().retired_roots, 3);
    assert_eq!(h.alloc_array(&[]).unwrap_err(), HeapError::ObjectCapacity);
    assert_eq!(
        h.add_root(RootOwner(0), RootKind::Host, Value::NULL)
            .unwrap_err(),
        HeapError::RootCapacity
    );
    assert_eq!(h.stats().charged_bytes, h.stats().reserved_bytes);
}
