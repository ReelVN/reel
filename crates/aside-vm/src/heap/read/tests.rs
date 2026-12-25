use super::*;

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
