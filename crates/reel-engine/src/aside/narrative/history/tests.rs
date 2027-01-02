use super::*;
use crate::{Epoch, SessionId};
use aside_vm::{GcBudget, GcPhase, HeapLimits, RootKind, RootOwner, SessionEpoch};

fn collect(heap: &mut Heap) {
    heap.begin_collection().unwrap();
    while heap.phase() != GcPhase::Idle {
        let progress = heap.gc_step(GcBudget::default()).unwrap();
        assert!(progress.units != 0 || progress.cycle_complete);
    }
}

fn retained_history(rows: usize) {
    let mut session = Reading::new(SessionId(1), Epoch(1)).unwrap();
    for i in 0..rows {
        let text = format!("line {i}: a distinct recorded paragraph retained only by history");
        let id = format!("recorded:{i}");
        session
            .record_history(
                &[crate::DialogueLineInput {
                    speaker_id: None,
                    speaker_name: "",
                    content_id: &id,
                    text: text.as_str().into(),
                    history: Default::default(),
                }],
                "en",
            )
            .unwrap();
    }
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let retained = session.view().history.len();
    let mut history = History::new(&mut heap).unwrap();
    let roots = heap.alloc_array(&[history.value]).unwrap();
    heap.add_root(RootOwner(1), RootKind::Host, roots).unwrap();
    history.sync(&mut heap, &session, None, roots).unwrap();
    collect(&mut heap);
    let before = heap.stats();
    let capacity = session.fg.reading_data.history.capacity();
    let original = history.value;
    let group = heap.sequence_get(original, 0).unwrap();
    let lines = heap
        .host_property(PropertyId {
            host: group,
            field: HistoryGroupField::Lines as u32,
        })
        .unwrap();
    let line = heap.sequence_get(lines, 0).unwrap();
    let text = heap
        .host_property(PropertyId {
            host: line,
            field: HistoryLineField::Text as u32,
        })
        .unwrap();
    // Handles do not keep the deleted graph alive.
    let removed = [group, lines, line, text].map(|value| heap.handle(value).unwrap());
    let tail: Vec<_> = (retained - 37..retained)
        .map(|i| heap.sequence_get(original, i as u32).unwrap())
        .collect();
    let version = heap.info(original).unwrap().content_version;

    session.clear_history(37);
    history.sync(&mut heap, &session, None, roots).unwrap();
    assert!(history.value.same_bits(original));
    assert_eq!(heap.info(original).unwrap().content_version, version + 1);
    assert_eq!(heap.sequence_len(original).unwrap(), 37);
    for (i, value) in tail.iter().enumerate() {
        assert!(
            heap.sequence_get(original, i as u32)
                .unwrap()
                .same_bits(*value)
        );
    }
    assert_eq!(session.view().history.len(), 37);
    assert!(heap.collection_due());
    collect(&mut heap);
    assert!(
        removed
            .iter()
            .all(|&handle| heap.import_handle(handle).is_err())
    );
    assert!(tail.iter().all(|&value| heap.info(value).is_ok()));
    let after = heap.stats();
    assert!(after.live_objects < before.live_objects / 2);
    assert!(after.payload_bytes < before.payload_bytes / 2);
    assert_eq!(after.pending_bytes, 0);
    // The append page retains capacity for future entries.
    assert!(session.fg.reading_data.history.capacity() < capacity / 2);
}

#[test]
fn retaining_history_releases_prefix_edges_with_one_array_commit() {
    retained_history(200);
}
