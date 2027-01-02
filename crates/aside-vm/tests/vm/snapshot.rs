use aside_vm::*;

fn new_heap() -> Heap {
    Heap::new(SessionEpoch(7), HeapLimits::default()).unwrap()
}

fn finish_gc(heap: &mut Heap) {
    while heap.phase() != GcPhase::Idle {
        heap.gc_step(GcBudget::default()).unwrap();
    }
}

#[test]
fn heap_snapshot_round_trips_objects_roots_handles_and_byte_book() {
    let mut heap = new_heap();
    let owner = RootOwner(1);

    // Allocate a rich graph: strings, bytes, arrays, tuples, ordered dicts, cells,
    // weakrefs, and host objects.
    let s = heap.alloc_string("checkpoint-state").unwrap();
    let b = heap.alloc_bytes(&[1, 2, 3, 4, 5]).unwrap();
    let cell = heap.alloc_cell(Value::int(42)).unwrap();
    let arr = heap.alloc_array(&[s, b, cell, Value::int(99)]).unwrap();
    let tup = heap.alloc_tuple(&[s, Value::bool(true)]).unwrap();
    let k = heap.alloc_string("score").unwrap();
    let dict = heap.alloc_ordered_dict(&[(k, Value::int(100))]).unwrap();
    let host = heap.alloc_host(dict, &[Value::int(55)], None).unwrap();
    let weak = heap.alloc_weakref(dict).unwrap();

    let r_arr = heap.add_root(owner, RootKind::Host, arr).unwrap();
    let r_tup = heap.add_root(owner, RootKind::Host, tup).unwrap();
    let r_dict = heap.add_root(owner, RootKind::Host, dict).unwrap();
    let r_host = heap.add_root(owner, RootKind::Host, host).unwrap();
    let r_weak = heap.add_root(owner, RootKind::Host, weak).unwrap();
    let h_host = heap.handle(host).unwrap();

    let usage = heap.budget_usage();
    let bytes_before = usage.charged_bytes();
    let stats_before = heap.stats();

    // Take off-heap snapshot: must NOT increase live ByteBook charges.
    let snapshot = heap.snapshot().unwrap();
    assert_eq!(usage.charged_bytes(), bytes_before);
    assert!(snapshot.retained_bytes() > 0);
    assert_eq!(snapshot.heap_id(), heap.id());
    assert_eq!(snapshot.epoch(), heap.epoch());

    // Mutate the live heap heavily and run GC.
    heap.cell_write(cell, Value::int(999)).unwrap();
    heap.dict_store(dict, 0, k, Value::int(-1)).unwrap();
    heap.array_push(arr, Value::int(1234)).unwrap();
    for i in 0..256 {
        let _ = heap.alloc_string(&format!("garbage-{i}")).unwrap();
    }
    heap.begin_collection().unwrap();
    finish_gc(&mut heap);
    assert_ne!(heap.cell_read(cell).unwrap().as_int(), Some(42));
    assert_ne!(heap.dict_entry(dict, 0).unwrap().1.as_int(), Some(100));

    // Restore from snapshot: all existing RootTokens and RootHandles must work
    // with zero remapping, and ByteBook accounting must be exact (no drift).
    heap.restore(&snapshot).unwrap();
    let stats_after = heap.stats();
    assert_eq!(
        stats_after.charged_bytes,
        stats_after.reserved_bytes + stats_after.payload_bytes + stats_after.external_bytes
    );
    assert!(stats_after.charged_bytes <= bytes_before);
    assert_eq!(stats_after.live_objects, stats_before.live_objects);
    assert!(heap.root_value(r_arr).unwrap().same_bits(arr));
    assert!(heap.root_value(r_tup).unwrap().same_bits(tup));
    assert!(heap.root_value(r_dict).unwrap().same_bits(dict));
    assert!(heap.root_value(r_host).unwrap().same_bits(host));
    assert!(heap.root_value(r_weak).unwrap().same_bits(weak));
    assert!(heap.import_handle(h_host).unwrap().same_bits(host));

    // Verify restored values match original state.
    assert_eq!(heap.sequence_len(arr).unwrap(), 4);
    assert_eq!(heap.cell_read(cell).unwrap().as_int(), Some(42));
    assert_eq!(heap.dict_entry(dict, 0).unwrap().1.as_int(), Some(100));
    assert_eq!(heap.host_payload(host, 0).unwrap().as_int(), Some(55));
    assert!(heap.upgrade_weakref(weak).unwrap().unwrap().same_bits(dict));
}

#[test]
fn heap_snapshot_rejects_foreign_heap_identity() {
    let mut heap_a = new_heap();
    let mut heap_b = new_heap();
    let _ = heap_a.alloc_string("alpha").unwrap();
    let snap_a = heap_a.snapshot().unwrap();
    assert_eq!(heap_b.restore(&snap_a), Err(HeapError::WrongHeap));
}

#[test]
fn heap_snapshot_preserves_external_reservations_without_double_counting() {
    let mut heap = new_heap();
    let usage = heap.budget_usage();
    let external = usage.reserve(4096).unwrap();
    let s = heap.alloc_string("hello").unwrap();
    let _root = heap.add_root(RootOwner(1), RootKind::Host, s).unwrap();

    let charged_with_external = usage.charged_bytes();
    let snap = heap.snapshot().unwrap();
    assert_eq!(usage.charged_bytes(), charged_with_external);

    // Allocate extra objects on heap, then restore.
    let _extra = heap.alloc_bytes(&vec![0u8; 2048]).unwrap();
    assert!(usage.charged_bytes() > charged_with_external);

    heap.restore(&snap).unwrap();
    let stats = heap.stats();
    assert_eq!(stats.external_bytes, 4096);
    assert_eq!(
        stats.charged_bytes,
        stats.reserved_bytes + stats.payload_bytes + stats.external_bytes
    );
    assert!(stats.charged_bytes <= charged_with_external);

    let after_restore = usage.charged_bytes();
    drop(external);
    assert_eq!(usage.charged_bytes(), after_restore - 4096);
}
