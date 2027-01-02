use super::*;
use crate::GcBudget;

#[test]
fn projection_watermark_covers_value_writes_private_payload_and_collection() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let dict = heap.alloc_dict().unwrap();
    let name = heap.alloc_string("value").unwrap();
    heap.dict_store(dict, 0, name, Value::int(1)).unwrap();
    let host = heap.alloc_host(dict, &[Value::NULL], None).unwrap();
    heap.observe_host_properties(host, 1, 0).unwrap();
    let array = heap.alloc_array(&[Value::int(1)]).unwrap();
    let cell = heap.alloc_cell(Value::int(1)).unwrap();
    let buffer = heap.alloc_byte_buffer(b"a").unwrap();
    let mut changed = |edit: &mut dyn FnMut(&mut Heap) -> Result<(), HeapError>| {
        let before = heap.mutation_revision();
        edit(&mut heap).unwrap();
        assert_ne!(heap.mutation_revision(), before);
    };
    changed(&mut |h| h.dict_store(dict, 0, name, Value::int(2)));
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
    assert_eq!(heap.dict_entry(dict, 0).unwrap().1.as_int(), Some(3));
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
fn cell_allocation_and_heap_drop_refund_only_owned_storage() {
    let limits = HeapLimits {
        max_objects: 3,
        ..HeapLimits::default()
    };
    let mut observation = None;
    let allocation = allocation_counter::measure(|| {
        let mut h = Heap::new(SessionEpoch(1), limits).unwrap();
        observation = Some(h.budget_usage());
        let cell = h.alloc_cell(Value::int(42)).unwrap();
        assert_eq!(h.cell_read(cell).unwrap().as_int(), Some(42));
        collect(&mut h);
        assert_eq!(h.stats().live_objects, 0);
        assert_eq!(h.stats().charged_bytes, h.stats().reserved_bytes);
        h.alloc_cell(Value::int(7)).unwrap();
        assert_eq!(h.stats().payload_bytes, crate::cell::CELL_BYTES);
        drop(h);
    });
    assert_eq!(observation.unwrap().charged_bytes(), BOOK_BYTES);
    assert_eq!(
        allocation.bytes_current as u64, BOOK_BYTES,
        "only the retained budget observer remains allocated"
    );
}

#[test]
fn last_generation_retires_object_and_root_slots() {
    let mut h = Heap::new(
        SessionEpoch(1),
        HeapLimits {
            max_objects: 5,
            max_roots: 1,
            ..HeapLimits::default()
        },
    )
    .unwrap();
    let mut first = None;
    // Slotmap assigns the odd generations, including the actual u16::MAX.
    for generation in (1..=u16::MAX).step_by(2) {
        let value = h.alloc_array(&[]).unwrap();
        let handle = h.handle(value).unwrap();
        for _ in 0..3 {
            h.alloc_array(&[]).unwrap();
        }
        let token = h.add_root(RootOwner(0), RootKind::Host, value).unwrap();
        assert_eq!(handle.key >> 32, u64::from(generation));
        if let Some((old, root)) = first {
            assert_eq!(h.import_handle(old).unwrap_err(), HeapError::InvalidHandle);
            assert_eq!(h.root_value(root).unwrap_err(), HeapError::InvalidRoot);
        }
        first.get_or_insert((handle, token));
        h.release_root(token).unwrap();
        collect(&mut h);
    }
    assert_eq!(h.stats().retired_objects, 4);
    assert_eq!(h.stats().retired_roots, 1);
    // Retired slots no longer leak max_objects / max_roots capacity: all 5 live
    // object slots and 1 live root slot remain available, while stale handles stay invalid.
    let (old_handle, old_root) = first.unwrap();
    assert_eq!(h.import_handle(old_handle).unwrap_err(), HeapError::InvalidHandle);
    assert_eq!(h.root_value(old_root).unwrap_err(), HeapError::InvalidRoot);
    let mut live = Vec::new();
    for _ in 0..5 {
        live.push(h.int(i64::MAX).unwrap());
    }
    assert_eq!(h.int(i64::MIN).unwrap_err(), HeapError::ObjectCapacity);
    assert_eq!(h.as_int(live[0]), Some(i64::MAX));
    assert_eq!(h.int(42).unwrap().as_int(), Some(42));
    let root = h.add_root(RootOwner(0), RootKind::Host, live[0]).unwrap();
    assert_eq!(
        h.add_root(RootOwner(0), RootKind::Host, Value::NULL)
            .unwrap_err(),
        HeapError::RootCapacity
    );
    h.release_root(root).unwrap();
}

#[test]
fn observe_readonly_collection_rejects_stale_and_wrong_kind_handles() {
    let mut h = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let array = h.alloc_array(&[]).unwrap();
    collect(&mut h);
    assert_eq!(
        h.observe_readonly_collection(array).unwrap_err(),
        HeapError::InvalidHandle
    );
    let string = h.alloc_string("not a collection").unwrap();
    assert_eq!(
        h.observe_readonly_collection(string).unwrap_err(),
        HeapError::WrongKind
    );
}
