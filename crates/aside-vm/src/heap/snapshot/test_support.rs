use super::{GraphCapture, allocate, connect, validate};
use crate::snapshot::{SnapshotMap, SnapshotRegistry, VmSnapshot};
use crate::{FrameSlots, FrameSlotsLimits, Heap, HeapLimits, SessionEpoch};

#[track_caller]
pub(in crate::heap) fn frame_slots(heap: &mut Heap) -> FrameSlots {
    FrameSlots::new(
        heap,
        FrameSlotsLimits {
            initial_capacity: 8,
            max_capacity: 128,
            max_window_len: 64,
        },
    )
    .unwrap()
}

#[track_caller]
pub(in crate::heap) fn roundtrip_heap(
    heap: &Heap,
    slots: &FrameSlots,
    registry: &SnapshotRegistry,
) -> (Heap, FrameSlots, SnapshotMap) {
    let mut image = VmSnapshot {
        version: VmSnapshot::FORMAT_VERSION,
        code: [0; 32],
        source_heap: heap.id().get(),
        source_epoch: heap.epoch().0,
        records: Vec::new(),
        bytes: 0,
    };
    let mut capture = GraphCapture::new(heap).unwrap();
    while !capture.step(heap, slots, registry, &mut image).unwrap() {}
    let image = VmSnapshot::decode(&image.encode().unwrap()).unwrap();

    let mut restored = Heap::new(SessionEpoch(2), HeapLimits::default()).unwrap();
    // Force a different slot mapping so stale object keys cannot pass by coincidence.
    for _ in 0..7 {
        restored.alloc_array(&[]).unwrap();
    }
    let mut restored_slots = frame_slots(&mut restored);
    let mut map = SnapshotMap::new(&restored, &image);
    for record in &image.records {
        allocate(
            &mut restored,
            &mut restored_slots,
            &mut map,
            record,
            registry,
        )
        .unwrap();
    }
    for record in &image.records {
        connect(&mut restored, &mut restored_slots, &mut map, record).unwrap();
    }
    for record in &image.records {
        validate(&restored, &map, record).unwrap();
    }
    // Dropping the slots would detach the restored heap's root provider.
    (restored, restored_slots, map)
}
