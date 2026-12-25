use super::*;
use crate::{GcBudget, HeapLimits, SessionEpoch};

#[test]
fn field_changes_do_not_keep_observed_objects_alive() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let array = heap.alloc_array(&[Value::int(1)]).unwrap();
    let cell = heap.alloc_cell(Value::int(2)).unwrap();
    let dict = heap.alloc_dict().unwrap();
    let name = heap.alloc_string("x").unwrap();
    heap.dict_store(dict, 0, name, Value::int(1)).unwrap();
    let host = heap.alloc_host(dict, &[Value::NULL], None).unwrap();
    heap.observe_host_properties(host, 1, 0).unwrap();
    let buffer = heap.alloc_byte_buffer(b"a").unwrap();
    let values = [array, cell, dict, host, buffer];
    let handles: Vec<_> = values
        .iter()
        .map(|&value| heap.watch_object(value).unwrap())
        .collect();
    heap.array_push(array, Value::int(3)).unwrap();
    heap.cell_write(cell, Value::int(4)).unwrap();
    heap.write_host_property(crate::PropertyId { host, field: 0 }, Value::int(5), true)
        .unwrap();
    heap.set_host_payload(host, 0, Value::int(6)).unwrap();
    heap.bytes_append(buffer, b"b").unwrap();
    let changed: Vec<_> = heap.watched_changes().map(|(h, _)| h).collect();
    assert!(
        heap.watched_changes()
            .any(|(h, f)| h == handles[2] && f == Some(0))
    );
    for handle in &handles {
        assert!(changed.contains(handle));
    }
    heap.accept_changes();
    assert_eq!(heap.watched_changes().count(), 0);
    heap.begin_collection().unwrap();
    while heap.phase() != crate::GcPhase::Idle {
        heap.gc_step(GcBudget::default()).unwrap();
    }
    let retired: Vec<_> = heap.watched_changes().map(|(h, _)| h).collect();
    assert_eq!(retired.len(), handles.len());
    for handle in handles {
        assert!(retired.contains(&handle));
        assert!(heap.import_handle(handle).is_err());
    }
}
