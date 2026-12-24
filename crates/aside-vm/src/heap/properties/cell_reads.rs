//! Cell reads preserve the previous validation, proposal and observation order.
use super::*;
use crate::CellContract;

fn heap() -> Heap {
    Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap()
}

#[test]
fn validated_cells_preserve_kinds_identity_initialization_and_contracts() {
    let mut heap = heap();
    let uninitialized = heap
        .alloc_language_cell(CellContract::untyped_mutable())
        .unwrap();
    let null = heap.alloc_cell(Value::NULL).unwrap();
    let integer = heap.alloc_cell(Value::int(41)).unwrap();
    let array = heap.alloc_array(&[Value::int(41)]).unwrap();
    let key = integer.object_key().unwrap();
    let forged = Value::object(key ^ (2 << 32));
    assert!(heap.observed_cell_value(uninitialized).unwrap().is_none());
    assert!(heap.cell_read(null).unwrap().same_bits(Value::NULL));
    assert_eq!(
        heap.observed_cell_value(integer).unwrap().unwrap().as_int(),
        Some(41)
    );
    for value in [array, forged, Value::NULL] {
        assert!(heap.cell_read(value).is_err());
        assert!(heap.observed_cell_value(value).is_err());
    }
    let contract = heap.cell_info(uninitialized).unwrap().contract;
    heap.cell_initialize(uninitialized, Value::int(7)).unwrap();
    assert!(heap.cell_info(uninitialized).unwrap().initialized);
    assert_eq!(heap.cell_info(uninitialized).unwrap().contract, contract);
    assert_eq!(heap.cell_read(uninitialized).unwrap().as_int(), Some(7));
    heap.begin_collection().unwrap();
    while heap.phase() != GcPhase::Idle {
        heap.gc_step(crate::GcBudget::default()).unwrap();
    }
    let replacement = heap.alloc_cell(Value::int(99)).unwrap();
    assert!(heap.cell_read(integer).is_err());
    assert_eq!(heap.cell_read(replacement).unwrap().as_int(), Some(99));
}

#[test]
fn stored_initialization_precedes_proposed_values_and_observation() {
    let mut heap = heap();
    let cell = heap
        .alloc_language_cell(CellContract::untyped_mutable())
        .unwrap();
    heap.observe_model_object(cell).unwrap();
    heap.validating_properties = true;
    heap.push_property_value(
        PropertyId {
            host: cell,
            field: 0,
        },
        Value::int(77),
    )
    .unwrap();
    assert_eq!(heap.proposed_property(cell, 0).unwrap().as_int(), Some(77));
    assert_eq!(
        heap.cell_read(cell).unwrap_err(),
        HeapError::UninitializedCell
    );
    assert!(heap.observed_cell_value(cell).unwrap().is_none());
    heap.cell_initialize(cell, Value::int(11)).unwrap();
    assert_eq!(heap.cell_read(cell).unwrap().as_int(), Some(77));
    assert_eq!(
        heap.observed_cell_value(cell).unwrap().unwrap().as_int(),
        Some(77)
    );
    assert_eq!(heap.get_field(cell, 0).unwrap().as_int(), Some(11));
}

#[test]
fn observed_cells_keep_semantic_dependencies_without_observing_ordinary_reads() {
    for observed in [false, true] {
        let mut heap = heap();
        let cell = heap.alloc_cell(Value::int(41)).unwrap();
        heap.observe_model_object(cell).unwrap();
        let output = heap.alloc_derived(Value::NULL).unwrap();
        heap.begin_derived(output).unwrap();
        let value = if observed {
            heap.observed_cell_value(cell).unwrap().unwrap()
        } else {
            heap.cell_read(cell).unwrap()
        };
        assert_eq!(value.as_int(), Some(41));
        heap.commit_derived(output, value).unwrap();
        assert!(heap.derived_is_current(output, None).unwrap());
        heap.cell_write(cell, Value::int(42)).unwrap();
        assert_eq!(heap.derived_is_current(output, None).unwrap(), !observed);
    }
}
