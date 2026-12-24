//! Shared-source subscriptions are retained across ordinary derived recomputation.
use super::*;

fn shared(heap: &mut Heap, count: usize) -> (Value, Vec<Value>) {
    let fields = heap.alloc_dict().unwrap();
    let name = heap.alloc_string("value").unwrap();
    heap.dict_store(fields, 0, name, Value::int(0)).unwrap();
    let source = heap.alloc_host(fields, &[], None).unwrap();
    heap.observe_host_properties(source, 0, 1).unwrap();
    let outputs = (0..count)
        .map(|_| {
            let output = heap.alloc_derived(Value::NULL).unwrap();
            heap.begin_derived(output).unwrap();
            heap.observe_read(source, Some(0)).unwrap();
            heap.commit_derived(output, Value::int(1)).unwrap();
            output
        })
        .collect();
    (source, outputs)
}

#[test]
fn failure_adding_a_second_source_leaves_only_committed_notifications() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let (old, outputs) = shared(&mut heap, 1);
    let output = outputs[0];
    let (first, _) = shared(&mut heap, 1);
    let (second, _) = shared(&mut heap, 0);
    heap.begin_derived(output).unwrap();
    heap.observe_read(first, Some(0)).unwrap();
    heap.observe_read(second, Some(0)).unwrap();
    let budget = heap.budget_usage();
    let held = budget.reserve(budget.remaining_bytes()).unwrap();
    assert!(matches!(
        heap.commit_derived(output, Value::int(2)),
        Err(HeapError::ResourceLimit { .. })
    ));
    heap.end_derived(output).unwrap();
    drop(held);
    assert_eq!(
        heap.host_property(PropertyId {
            host: output,
            field: 0
        })
        .unwrap()
        .as_int(),
        Some(1)
    );
    heap.invalidate_reactive(first, Some(0)).unwrap();
    assert!(!heap.derived_is_queued(output).unwrap());
    heap.invalidate_reactive(old, Some(0)).unwrap();
    assert!(heap.derived_is_queued(output).unwrap());
}

#[test]
fn cancelling_a_refresh_retains_committed_changes_and_explicit_scheduling() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let (old, outputs) = shared(&mut heap, 1);
    let (next, _) = shared(&mut heap, 0);
    let output = outputs[0];
    for changed in [next, old, output] {
        heap.begin_derived(output).unwrap();
        heap.observe_read(next, Some(0)).unwrap();
        if changed.same_bits(output) {
            heap.schedule_derived(output).unwrap();
        } else {
            heap.invalidate_reactive(changed, Some(0)).unwrap();
        }
        heap.end_derived(output).unwrap();
        assert_eq!(
            heap.next_derived().unwrap().is_some(),
            !changed.same_bits(next)
        );
    }
}

#[test]
fn disconnect_during_a_refresh_discards_its_result_and_pending_notifications() {
    for commit in [true, false] {
        let mut h = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let (source, outputs) = shared(&mut h, 1);
        let output = outputs[0];
        let (target, _) = shared(&mut h, 0);
        h.observe_host_properties(target, 1, 0).unwrap();
        let property = PropertyId {
            host: output,
            field: 0,
        };
        let input = h.alloc_property_ref(property, false).unwrap();
        let sink = PropertyId {
            host: target,
            field: 0,
        };
        h.bind_host_property(sink, input).unwrap();
        let reference = h.alloc_property_ref(sink, true).unwrap();
        h.begin_derived(output).unwrap();
        h.observe_read(source, Some(0)).unwrap();
        h.invalidate_reactive(source, Some(0)).unwrap();
        h.unbind_property(reference).unwrap();
        if commit {
            h.commit_derived(output, Value::int(2)).unwrap();
        } else {
            h.end_derived(output).unwrap();
        }
        h.invalidate_reactive(source, Some(0)).unwrap();
        assert!(!h.derived_is_queued(output).unwrap());
        assert_eq!(h.host_property(property).unwrap().as_int(), Some(1));
        h.bind_host_property(sink, input).unwrap();
        assert!(h.derived_is_queued(output).unwrap());
    }
}
#[test]
fn unbinding_after_collection_ignores_dead_downstream_observers() {
    let mut h = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let (source, outputs) = shared(&mut h, 1);
    let output = outputs[0];
    let other = h.alloc_derived(Value::NULL).unwrap();
    h.begin_derived(other).unwrap();
    h.observe_read(output, Some(0)).unwrap();
    h.commit_derived(other, Value::int(42)).unwrap();
    let (target, _) = shared(&mut h, 0);
    h.observe_host_properties(target, 1, 0).unwrap();
    let input = h
        .alloc_property_ref(
            PropertyId {
                host: output,
                field: 0,
            },
            false,
        )
        .unwrap();
    let sink = PropertyId {
        host: target,
        field: 0,
    };
    h.bind_host_property(sink, input).unwrap();
    let reference = h.alloc_property_ref(sink, true).unwrap();
    h.add_root(RootOwner(9), RootKind::Host, reference).unwrap();
    h.begin_collection().unwrap();
    while h.phase() != GcPhase::Idle {
        h.gc_step(h.gc_budget()).unwrap();
    }
    assert!(h.info(other).is_err());
    h.unbind_property(reference).unwrap();
    h.invalidate_reactive(source, Some(0)).unwrap();
    assert!(!h.derived_is_queued(output).unwrap());
}

#[test]
fn stable_captures_notify_once_and_replaced_inputs_disconnect_the_original_source() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let (source, outputs) = shared(&mut heap, 64);
    let before = heap.property_traversal_work.get();
    for &output in &outputs {
        heap.begin_derived(output).unwrap();
        heap.observe_read(source, Some(0)).unwrap();
        heap.commit_derived(output, Value::int(1)).unwrap();
    }
    // The stable comparison plus clearing two candidate edges stays linear.
    assert!(heap.property_traversal_work.get() - before <= 64 * 18);
    heap.publish_host_property(
        PropertyId {
            host: source,
            field: 0,
        },
        Value::int(1),
    )
    .unwrap();
    let mut notified = Vec::new();
    while let Some(output) = heap.next_derived().unwrap() {
        notified.push(output);
    }
    assert_eq!(notified.len(), outputs.len());
    assert!(outputs.iter().all(|output| {
        notified
            .iter()
            .filter(|value| value.same_bits(*output))
            .count()
            == 1
    }));
    let (replacement, _) = shared(&mut heap, 0);
    heap.begin_derived(outputs[0]).unwrap();
    heap.observe_read(replacement, Some(0)).unwrap();
    heap.commit_derived(outputs[0], Value::int(1)).unwrap();
    heap.publish_host_property(
        PropertyId {
            host: source,
            field: 0,
        },
        Value::int(2),
    )
    .unwrap();
    while let Some(output) = heap.next_derived().unwrap() {
        assert!(!output.same_bits(outputs[0]));
    }
    heap.publish_host_property(
        PropertyId {
            host: replacement,
            field: 0,
        },
        Value::int(2),
    )
    .unwrap();
    assert!(heap.next_derived().unwrap().unwrap().same_bits(outputs[0]));
    assert!(heap.next_derived().unwrap().is_none());
}

#[test]
fn stable_refresh_reuses_storage_and_failed_refresh_releases_new_inputs() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let (source, outputs) = shared(&mut heap, 1);
    let output = outputs[0];
    heap.add_root(RootOwner(1), RootKind::Host, output).unwrap();
    heap.begin_derived(output).unwrap();
    heap.observe_read(source, Some(0)).unwrap();
    heap.commit_derived(output, Value::int(1)).unwrap();
    let before = heap.stats();
    for _ in 0..64 {
        heap.begin_derived(output).unwrap();
        heap.observe_read(source, Some(0)).unwrap();
        heap.commit_derived(output, Value::int(1)).unwrap();
    }
    assert_eq!(heap.stats().live_objects, before.live_objects);
    assert_eq!(heap.stats().charged_bytes, before.charged_bytes);
    let abandoned: Vec<_> = (0..5).map(|_| shared(&mut heap, 0).0).collect();
    let reserved = heap
        .budget_usage()
        .reserve(heap.budget_usage().remaining_bytes())
        .unwrap();
    heap.begin_derived(output).unwrap();
    for input in &abandoned[..4] {
        heap.observe_read(*input, Some(0)).unwrap();
    }
    assert!(matches!(
        heap.observe_read(abandoned[4], Some(0)),
        Err(HeapError::ResourceLimit { .. })
    ));
    heap.end_derived(output).unwrap();
    drop(reserved);
    heap.begin_collection().unwrap();
    while heap.phase() != GcPhase::Idle {
        heap.gc_step(crate::GcBudget::default()).unwrap();
    }
    assert!(heap.info(source).is_ok());
    assert!(abandoned.iter().all(|input| heap.info(*input).is_err()));
    heap.invalidate_reactive(source, Some(0)).unwrap();
    assert!(heap.next_derived().unwrap().unwrap().same_bits(output));
}
