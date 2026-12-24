use super::*;

fn model(heap: &mut Heap) -> Value {
    let value = heap.alloc_dict().unwrap();
    for index in 0..2 {
        heap.dict_store(value, index, Value::int(index.into()), Value::int(0))
            .unwrap();
    }
    heap.observe_model_object(value).unwrap();
    value
}

fn derived(heap: &mut Heap, source: Value, field: u32) -> Value {
    let output = heap.alloc_derived(Value::NULL).unwrap();
    heap.begin_derived(output).unwrap();
    heap.observe_read(source, Some(field)).unwrap();
    heap.commit_derived(output, Value::int(0)).unwrap();
    output
}

fn inputs(heap: &Heap, output: Value) -> &crate::dependencies::Dependencies {
    let dependencies = heap
        .host_payload(output, DerivedSlot::Dependencies as u32)
        .unwrap();
    heap.dependency_payload(heap.key(dependencies).unwrap())
        .unwrap()
}

#[test]
fn a_plain_source_alias_chain_cannot_walk_past_its_grant() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let mut source = PropertyId {
        host: model(&mut heap),
        field: 0,
    };
    for _ in 0..12 {
        let reference = heap.alloc_property_ref(source, true).unwrap();
        source = PropertyId {
            host: model(&mut heap),
            field: 0,
        };
        heap.bind_host_property(source, reference).unwrap();
    }
    let consumer = heap.alloc_derived(Value::NULL).unwrap();
    heap.begin_derived(consumer).unwrap();
    let mut left = 5;
    let denied = heap.reactive_read_source(source, |cost, _| {
        if cost > left {
            return Err(HeapError::OperationLimit {
                requested: cost,
                limit: left,
            });
        }
        left -= cost;
        Ok(())
    });
    assert!(matches!(denied, Err(HeapError::OperationLimit { .. })));
    assert!(
        heap.reactive_read_source(source, |_, _| Ok(()))
            .unwrap()
            .is_none()
    );
    heap.end_derived(consumer).unwrap();
}

#[test]
fn semantic_read_accounts_first_dependency_scan_and_reuses_the_stable_index() {
    for count in [1, 128] {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let source = heap.alloc_dict().unwrap();
        for field in 0..count {
            heap.dict_store(source, field, Value::int(field.into()), Value::int(0))
                .unwrap();
        }
        heap.observe_model_object(source).unwrap();
        let upstream = heap.alloc_derived(Value::NULL).unwrap();
        heap.begin_derived(upstream).unwrap();
        for field in 0..count {
            heap.observe_read(source, Some(field)).unwrap();
        }
        heap.commit_derived(upstream, Value::int(0)).unwrap();
        let consumer = heap.alloc_derived(Value::NULL).unwrap();
        heap.begin_derived(consumer).unwrap();
        let property = PropertyId {
            host: upstream,
            field: 0,
        };
        let read = |heap: &mut Heap| {
            let mut work = 0;
            let refresh = heap
                .reactive_read_source(property, |amount, _| {
                    work += amount;
                    Ok(())
                })
                .unwrap();
            assert!(refresh.is_none());
            work
        };
        let mut remaining = 4;
        let denied = heap.reactive_read_source(property, |amount, _| {
            if amount > remaining {
                return Err(HeapError::OperationLimit {
                    requested: amount,
                    limit: remaining,
                });
            }
            remaining -= amount;
            Ok(())
        });
        assert!(matches!(denied, Err(HeapError::OperationLimit { .. })));
        let first_work = read(&mut heap);
        let before = heap.stats().charged_bytes;
        let stable_work = read(&mut heap);
        assert_eq!(first_work - stable_work, u64::from(count) + 1);
        assert_eq!(stable_work, 3);
        assert_eq!(heap.stats().charged_bytes, before);
        heap.end_derived(consumer).unwrap();
    }
}

#[test]
fn repeated_freshness_reads_skip_the_graph_until_scheduling_or_capture_changes() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let source = model(&mut heap);
    let shared = derived(&mut heap, source, 0);
    let mut output = shared;
    for _ in 0..32 {
        output = derived(&mut heap, output, 0);
    }
    assert!(heap.derived_is_current(output).unwrap());
    let walk = heap.freshness_walk;
    for _ in 0..32 {
        assert!(heap.derived_is_current(output).unwrap());
    }
    assert_eq!(heap.freshness_walk, walk);

    heap.schedule_derived(shared).unwrap();
    assert!(!heap.derived_is_current(output).unwrap());
    assert!(heap.next_derived().unwrap().unwrap().same_bits(shared));
    assert!(heap.derived_is_current(output).unwrap());
    heap.claim_derived(shared).unwrap();
    assert!(!heap.derived_is_current(output).unwrap());
    heap.begin_untracked(shared).unwrap();
    assert!(!heap.derived_is_current(output).unwrap());
    heap.end_derived(shared).unwrap();
    assert!(heap.derived_is_current(output).unwrap());
}

#[test]
fn nested_refresh_only_requeues_an_observer_that_already_consumed_the_changed_input() {
    for subscribed in [false, true] {
        for already_read in [false, true] {
            let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
            let source = model(&mut heap);
            let upstream = derived(&mut heap, source, 0);
            let output = if subscribed {
                derived(&mut heap, upstream, 0)
            } else {
                derived(&mut heap, source, 1)
            };
            heap.schedule_derived(output).unwrap();
            heap.claim_derived(output).unwrap();
            heap.begin_derived(output).unwrap();
            if already_read {
                heap.observe_read(upstream, Some(0)).unwrap();
            }
            // Refresh the input before the outer observer's pending read resumes.
            heap.begin_derived(upstream).unwrap();
            heap.observe_read(source, Some(0)).unwrap();
            heap.commit_derived(upstream, Value::int(1)).unwrap();
            let queued = heap
                .pending_derived_outputs()
                .any(|value| value.same_bits(output));
            assert_eq!(queued, already_read);
            heap.observe_read(upstream, Some(0)).unwrap();
            heap.commit_derived(output, Value::int(1)).unwrap();
            assert_eq!(heap.next_derived().unwrap().is_some(), already_read);
        }
    }
}

#[test]
fn freshness_equal_value_binding_and_alias_rebinding_invalidate_cached_plain_endpoints() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let source = model(&mut heap);
    let alias = model(&mut heap);
    let upstream = derived(&mut heap, source, 1);
    let output = heap.alloc_derived(Value::NULL).unwrap();
    let others: Vec<_> = (0..66).map(|_| model(&mut heap)).collect();
    heap.begin_derived(output).unwrap();
    for input in others.iter().chain([&alias]) {
        heap.observe_read(*input, Some(0)).unwrap();
    }
    heap.commit_derived(output, Value::int(0)).unwrap();
    let target = PropertyId {
        host: alias,
        field: 0,
    };
    let source_field = PropertyId {
        host: source,
        field: 0,
    };
    let reference = heap.alloc_property_ref(source_field, true).unwrap();
    heap.bind_host_property(target, reference).unwrap();
    assert!(heap.derived_is_current(output).unwrap());
    assert!(inputs(&heap, output).ancestors.is_empty());
    let previous_revision = inputs(&heap, output).ancestor_revision;
    let reference = heap
        .alloc_property_ref(
            PropertyId {
                host: upstream,
                field: 0,
            },
            false,
        )
        .unwrap();
    heap.invalidate_reactive(source, Some(1)).unwrap();
    heap.bind_host_property(source_field, reference).unwrap();
    assert!(
        !heap
            .object(heap.key(output).unwrap())
            .unwrap()
            .derived_dirty()
    );
    assert!(heap.binding_revision > previous_revision);
    assert!(!heap.derived_is_current(output).unwrap());
    assert_eq!(inputs(&heap, output).ancestors.len(), 1);
    let reference = heap.alloc_property_ref(source_field, true).unwrap();
    heap.unbind_property(reference).unwrap();
    assert!(heap.derived_is_current(output).unwrap());
    assert!(inputs(&heap, output).ancestors.is_empty());
    let revision = heap.binding_revision;
    heap.invalidate_reactive(source, Some(1)).unwrap();
    assert_eq!(heap.binding_revision, revision);
    assert!(heap.derived_is_current(output).unwrap());
    heap.begin_derived(output).unwrap();
    heap.observe_read(alias, Some(0)).unwrap();
    heap.commit_derived(output, Value::int(0)).unwrap();
    for input in others {
        heap.invalidate_reactive(input, Some(0)).unwrap();
    }
    assert!(heap.derived_is_current(output).unwrap());
    heap.invalidate_reactive(alias, Some(0)).unwrap();
    assert!(!heap.derived_is_current(output).unwrap());
    heap.disconnect_derived(output).unwrap();
    heap.invalidate_reactive(alias, Some(0)).unwrap();
    assert!(heap.derived_is_current(output).unwrap());
}

#[test]
fn freshness_conditional_dependencies_and_cancelled_capture_keep_only_committed_inputs() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let source = model(&mut heap);
    let upstream = derived(&mut heap, source, 1);
    let output = derived(&mut heap, upstream, 0);
    assert!(heap.derived_is_current(output).unwrap());
    assert_eq!(inputs(&heap, output).ancestors.len(), 1);
    let original = heap
        .host_payload(output, DerivedSlot::Dependencies as u32)
        .unwrap();
    heap.begin_derived(output).unwrap();
    heap.observe_read(source, Some(0)).unwrap();
    assert!(!heap.derived_is_current(output).unwrap());
    heap.end_derived(output).unwrap();
    assert!(
        heap.host_payload(output, DerivedSlot::Dependencies as u32)
            .unwrap()
            .same_bits(original)
    );
    assert!(heap.derived_is_current(output).unwrap());
    heap.begin_derived(output).unwrap();
    heap.observe_read(source, Some(0)).unwrap();
    heap.commit_derived(output, Value::int(0)).unwrap();
    assert_eq!(inputs(&heap, output).ancestor_revision, 0);
    assert!(heap.derived_is_current(output).unwrap());
    assert!(inputs(&heap, output).ancestors.is_empty());
    heap.invalidate_reactive(source, Some(1)).unwrap();
    assert!(heap.derived_is_current(output).unwrap());
    heap.invalidate_reactive(source, Some(0)).unwrap();
    assert!(!heap.derived_is_current(output).unwrap());
}

#[test]
fn freshness_cache_admission_failure_retries_and_gc_releases_capacity_within_budget() {
    let mut heap = Heap::new(
        SessionEpoch(1),
        HeapLimits {
            max_bytes: 1_000_000,
            ..Default::default()
        },
    )
    .unwrap();
    let source = model(&mut heap);
    let mut ancestors = Vec::new();
    for _ in 0..33 {
        ancestors.push(derived(&mut heap, source, 0));
    }
    let output = heap.alloc_derived(Value::NULL).unwrap();
    let root = heap.add_root(RootOwner(1), RootKind::Host, output).unwrap();
    heap.begin_derived(output).unwrap();
    for ancestor in ancestors {
        heap.observe_read(ancestor, Some(0)).unwrap();
    }
    heap.commit_derived(output, Value::int(0)).unwrap();
    let reserved = heap
        .budget_usage()
        .reserve(heap.budget_usage().remaining_bytes() - 63)
        .unwrap();
    assert!(matches!(
        heap.derived_is_current(output),
        Err(HeapError::ResourceLimit { requested: 32, .. })
    ));
    assert_eq!(inputs(&heap, output).ancestor_revision, 0);
    assert_eq!(inputs(&heap, output).ancestors.len(), 8);
    drop(reserved);
    let before = heap.stats().payload_bytes;
    assert!(heap.derived_is_current(output).unwrap());
    assert_eq!(inputs(&heap, output).ancestors.len(), 33);
    let capacity = inputs(&heap, output).ancestors.capacity();
    assert_eq!(
        heap.stats().payload_bytes - before,
        ((capacity - 8) * size_of::<u32>()) as u64
    );
    heap.begin_collection().unwrap();
    while heap.phase() != GcPhase::Idle {
        heap.gc_step(crate::GcBudget::default()).unwrap();
    }
    assert!(heap.derived_is_current(output).unwrap());
    heap.release_root(root).unwrap();
    heap.begin_collection().unwrap();
    while heap.phase() != GcPhase::Idle {
        let progress = heap
            .gc_step(crate::GcBudget {
                units: 1,
                ..Default::default()
            })
            .unwrap();
        assert!(progress.units <= 1);
    }
    assert_eq!(heap.stats().live_objects, 0);
    assert_eq!(heap.stats().payload_bytes, 0);
}

#[test]
fn freshness_snapshot_rebuilds_cached_aliases_from_remapped_sources() {
    use crate::heap::snapshot::test_support::roundtrip_heap;
    use crate::snapshot::SnapshotRegistry;
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let source = model(&mut heap);
    let upstream = derived(&mut heap, source, 1);
    let reference = heap
        .alloc_property_ref(
            PropertyId {
                host: upstream,
                field: 0,
            },
            false,
        )
        .unwrap();
    heap.bind_host_property(
        PropertyId {
            host: source,
            field: 0,
        },
        reference,
    )
    .unwrap();
    let output = derived(&mut heap, source, 0);
    heap.add_root(RootOwner(1), RootKind::Host, output).unwrap();
    assert!(heap.derived_is_current(output).unwrap());
    assert_eq!(inputs(&heap, output).ancestors.len(), 1);
    let registry = SnapshotRegistry::default();
    let (mut restored, map) = roundtrip_heap(&heap, &registry);
    let source2 = map.value(source).unwrap();
    assert_ne!(source.object_key().unwrap(), source2.object_key().unwrap());
    let output = map.value(output).unwrap();
    assert_eq!(inputs(&restored, output).ancestor_revision, 0);
    assert_eq!(inputs(&restored, output).ancestors.capacity(), 0);
    assert!(restored.derived_is_current(output).unwrap());
    assert_eq!(inputs(&restored, output).ancestors.len(), 1);
    restored.invalidate_reactive(source2, Some(1)).unwrap();
    assert!(!restored.derived_is_current(output).unwrap());
}

#[test]
fn freshness_shared_ancestors_are_visited_once_and_marks_expire_between_queries() {
    let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
    let source = model(&mut heap);
    assert!(heap.derived_is_current(source).unwrap());
    let shared = derived(&mut heap, source, 0);
    let left = derived(&mut heap, shared, 0);
    let right = derived(&mut heap, shared, 0);
    let output = heap.alloc_derived(Value::NULL).unwrap();
    heap.begin_derived(output).unwrap();
    heap.observe_read(left, Some(0)).unwrap();
    heap.observe_read(right, Some(0)).unwrap();
    heap.commit_derived(output, Value::int(0)).unwrap();
    assert!(heap.derived_is_current(output).unwrap());
    assert_eq!(heap.property_work.len(), 4);
    let previous = inputs(&heap, shared).freshness_visit;
    heap.claim_derived(shared).unwrap();
    assert!(!heap.derived_is_current(output).unwrap());
    assert!(inputs(&heap, shared).freshness_visit > previous);
    heap.end_derived(shared).unwrap();
    assert!(heap.derived_is_current(output).unwrap());
    heap.invalidate_reactive(source, Some(0)).unwrap();
    assert!(!heap.derived_is_current(output).unwrap());
}
