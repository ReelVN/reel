use super::{GraphCapture, allocate, connect, validate};
use crate::snapshot::{SnapshotMap, SnapshotRegistry, VmSnapshot};
use crate::{Heap, HeapLimits, SessionEpoch};

#[track_caller]
pub(in crate::heap) fn roundtrip_heap(
    heap: &Heap,
    registry: &SnapshotRegistry,
) -> (Heap, SnapshotMap) {
    let mut image = VmSnapshot::new(heap, [0; 32]);
    let mut capture = GraphCapture::new(heap).unwrap();
    while !capture.step(heap, registry, &mut image).unwrap() {}
    let image = VmSnapshot::decode(&image.encode().unwrap()).unwrap();

    let mut restored = Heap::new(SessionEpoch(2), HeapLimits::default()).unwrap();
    // Force a different slot mapping so stale object keys cannot pass by coincidence.
    for _ in 0..7 {
        restored.alloc_array(&[]).unwrap();
    }
    let mut map = SnapshotMap::new(&restored, &image);
    for record in &image.records {
        allocate(&mut restored, &mut map, record, registry).unwrap();
    }
    for record in &image.records {
        connect(&mut restored, &mut map, record).unwrap();
    }
    restored.evaluation = heap.evaluation;
    for record in &image.records {
        if record.kind == crate::snapshot::RecordKind::Reactive {
            restored.restore_capture(record, 1, &map).unwrap();
        }
        validate(&mut restored, &map, record).unwrap();
    }
    (restored, map)
}
