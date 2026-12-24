use super::*;

#[test]
fn reads_check_bounds_kinds_initialization_and_generation() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let array = heap.alloc_array(&[Value::int(7); 130]).unwrap();
    let cell = heap
        .alloc_language_cell(crate::CellContract::untyped_mutable())
        .unwrap();
    let dict = heap.alloc_dict().unwrap();
    let stale = Value::object(array.object_key().unwrap() ^ (2 << 32));
    assert_eq!(
        heap.get_field(stale, 0).unwrap_err(),
        HeapError::InvalidHandle
    );
    assert_eq!(heap.get_field(dict, 0).unwrap_err(), HeapError::WrongKind);
    assert_eq!(
        heap.get_field(cell, 0).unwrap_err(),
        HeapError::UninitializedCell
    );
    assert_eq!(heap.get_field(cell, 1).unwrap_err(), HeapError::OutOfBounds);
    assert_eq!(heap.info(array).unwrap().len, 130);
    assert_eq!(heap.get_field(array, 129).unwrap().as_int(), Some(7));
    assert_eq!(
        heap.get_field(array, u32::MAX).unwrap_err(),
        HeapError::OutOfBounds
    );
}

#[test]
fn reacquiring_after_mutation_or_gc_observes_the_current_storage_and_liveness() {
    let mut heap = Heap::new(SessionEpoch(2), HeapLimits::default()).unwrap();
    let live = heap.alloc_array(&[Value::int(1)]).unwrap();
    heap.add_root(RootOwner(1), RootKind::Host, live).unwrap();
    let dead = heap.alloc_array(&[Value::int(2)]).unwrap();
    assert_eq!(
        heap.read_object(live).unwrap().field(0).unwrap().as_int(),
        Some(1)
    );
    heap.set_field(live, 0, Value::int(8)).unwrap();
    assert_eq!(
        heap.read_object(live).unwrap().field(0).unwrap().as_int(),
        Some(8)
    );
    heap.begin_collection().unwrap();
    while !matches!(heap.phase(), GcPhase::Weak | GcPhase::Sweep) {
        heap.gc_step(crate::GcBudget {
            units: 1,
            ..Default::default()
        })
        .unwrap();
    }
    assert!(matches!(
        heap.get_field(dead, 0),
        Err(HeapError::UnconfirmedLive)
    ));
    while heap.phase() != GcPhase::Idle {
        heap.gc_step(crate::GcBudget::default()).unwrap();
    }
    assert!(matches!(
        heap.get_field(dead, 0),
        Err(HeapError::InvalidHandle)
    ));
}

#[test]
fn host_reads_respect_retirement_and_collection() {
    let mut heap = Heap::new(SessionEpoch(5), HeapLimits::default()).unwrap();
    let fields = heap.alloc_dict().unwrap();
    let host = heap
        .alloc_host(fields, &[Value::int(9); 130], None)
        .unwrap();
    assert!(heap.host_fields(host).unwrap().same_bits(fields));
    assert_eq!(heap.host_payload_len(host), Ok(130));
    assert_eq!(heap.host_payload(host, 129).unwrap().as_int(), Some(9));
    assert_eq!(
        heap.host_payload(host, u32::MAX).unwrap_err(),
        HeapError::OutOfBounds
    );
    assert_eq!(heap.host_call(host), Err(HeapError::WrongKind));
    let call = crate::bytecode::FunctionId(7);
    heap.set_host_call(host, call).unwrap();
    assert_eq!(heap.host_call(host), Ok(call));
    heap.retire_host(host).unwrap();
    assert_eq!(heap.host_call(host), Err(HeapError::RetiredHost));
    assert!(matches!(
        heap.host_fields(host),
        Err(HeapError::RetiredHost)
    ));
    assert!(heap.host_payload(host, 129).unwrap().same_bits(Value::NULL));
    heap.begin_collection().unwrap();
    while !matches!(heap.phase(), GcPhase::Weak | GcPhase::Sweep) {
        heap.gc_step(crate::GcBudget {
            units: 1,
            ..Default::default()
        })
        .unwrap();
    }
    assert_eq!(heap.host_payload_len(host), Err(HeapError::UnconfirmedLive));
    while heap.phase() != GcPhase::Idle {
        heap.gc_step(crate::GcBudget::default()).unwrap();
    }
    assert_eq!(heap.host_payload_len(host), Err(HeapError::InvalidHandle));
}
