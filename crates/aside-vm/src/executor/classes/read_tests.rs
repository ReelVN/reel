//! One field instruction reused across receivers, layout changes and collection.
use super::*;

fn instance() -> (Vm, Value, Value, Value) {
    let mut p = fixtures::helper_native();
    p.natives.clear();
    p.capabilities.clear();
    p.functions.remove(0);
    p.signatures.truncate(1);
    p.signatures[0].parameters[0].ty = TypeId(0);
    p.signatures[0].return_type = TypeId(0);
    let f = &mut p.functions[0];
    f.bindings[0].ty = TypeId(0);
    f.descriptors.clear();
    f.code = vec![
        Instruction::new(Opcode::GetFieldIC, 1, 0, 4),
        Instruction::new(Opcode::Return, 1, 0, 0),
    ];
    f.source_map.clear();
    let program = verify(p, Limits::default()).unwrap();
    let mut vm = Vm::load(
        program,
        RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(71),
    )
    .unwrap();
    let cell = vm.heap.alloc_cell(Value::int(42)).unwrap();
    let class = vm
        .heap
        .alloc_record(ObjectKind::Class, &[Value::NULL; 9])
        .unwrap();
    vm.heap
        .set_class_fields(
            class,
            vec![crate::CellContract::untyped_mutable()].into_boxed_slice(),
            false,
        )
        .unwrap();
    vm.heap
        .set_field(
            class,
            ClassSlot::State as u32,
            Value::int(State::Ready as i64),
        )
        .unwrap();
    let member = vm
        .heap
        .alloc_tuple(&[
            Value::int(8),
            class,
            Value::int(0),
            Value::int(0),
            Value::bool(false),
        ])
        .unwrap();
    let members = vm.heap.alloc_array(&[member]).unwrap();
    let fields = vm.heap.alloc_array(&[cell]).unwrap();
    for (slot, value) in [
        (ClassSlot::Members, members),
        (ClassSlot::Fields, fields),
        (ClassSlot::Statics, fields),
    ] {
        vm.heap.set_field(class, slot as u32, value).unwrap();
    }
    let instance = vm.heap.alloc_instance(class, 1, State::Ready).unwrap();
    vm.heap
        .store_instance_field_value(instance, 0, Value::int(42))
        .unwrap();
    vm.heap
        .add_root(RootOwner(8), RootKind::Host, instance)
        .unwrap();
    (vm, instance, class, members)
}
fn read(vm: &mut Vm, object: Value) -> Result<i64, FaultKind> {
    let task = vm
        .start(FunctionId(0), &[object], RootOwner(1), Context::Ordinary)
        .unwrap();
    let mut budget = SliceBudget::default();
    loop {
        match vm.run_slice(task, budget, || 0).unwrap() {
            RunOutcome::BudgetYield(usage) => {
                budget.work = budget.work.max(usage.required_work);
                budget.allocation_bytes = budget.allocation_bytes.max(usage.required_allocation);
            }
            RunOutcome::Returned(delivery) => {
                let value = vm.delivery_value(delivery).unwrap().as_int().unwrap();
                vm.discard_delivery(delivery).unwrap();
                return Ok(value);
            }
            RunOutcome::Fault(delivery) => {
                let fault = vm.delivery_fault(delivery).unwrap().unwrap().kind;
                vm.discard_delivery(delivery).unwrap();
                return Err(fault);
            }
            other => panic!("unexpected class outcome {other:?}"),
        }
    }
}

#[test]
fn same_site_rechecks_static_keys_current_cells_and_failed_initialization() {
    let (mut vm, instance, class, members) = instance();
    assert_eq!(read(&mut vm, instance), Ok(42));
    let static_cell = vm.heap.alloc_cell(Value::int(77)).unwrap();
    let statics = vm.heap.alloc_array(&[static_cell]).unwrap();
    vm.heap
        .set_field(class, ClassSlot::Statics as u32, statics)
        .unwrap();
    let static_member = vm
        .heap
        .alloc_tuple(&[
            Value::int(9),
            class,
            Value::int(0),
            Value::int(0),
            Value::bool(false),
        ])
        .unwrap();
    vm.heap.array_push(members, static_member).unwrap();
    assert_eq!(read(&mut vm, instance), Ok(42)); // Changed content version.
    assert_eq!(read(&mut vm, class), Ok(77)); // Same layout/site, different static bit.
    assert_eq!(read(&mut vm, class), Ok(77));
    assert_eq!(read(&mut vm, instance), Ok(42));
    vm.heap
        .instance_field_write(instance, 0, Value::int(99))
        .unwrap();
    assert_eq!(read(&mut vm, instance), Ok(99));
    vm.heap.set_instance_state(instance, State::Failed).unwrap();
    assert_eq!(read(&mut vm, instance), Err(FaultKind::ConstructionFailed));
    vm.heap
        .store_instance_field_value(instance, 0, Value::UNINIT)
        .unwrap();
    vm.heap
        .set_instance_state(instance, State::Constructing)
        .unwrap();
    assert_eq!(read(&mut vm, instance), Err(FaultKind::UninitializedField));
}

#[test]
fn position_guards_reject_other_generations_and_layout_versions_without_owning_them() {
    let (mut vm, instance, class, members) = instance();
    assert_eq!(read(&mut vm, instance), Ok(42));
    let bits = members.object_key().unwrap();
    vm.class_member_hints.remember(
        FunctionId(0),
        Pc(0),
        0,
        Value::object(bits ^ (2 << 32)),
        vm.heap.info(members).unwrap().content_version,
    );
    assert_eq!(read(&mut vm, instance), Ok(42));
    let two_field_instance = vm.heap.alloc_instance(class, 2, State::Ready).unwrap();
    vm.heap
        .store_instance_field_value(two_field_instance, 0, Value::int(42))
        .unwrap();
    vm.heap
        .store_instance_field_value(two_field_instance, 1, Value::int(88))
        .unwrap();
    vm.heap
        .add_root(RootOwner(8), RootKind::Host, two_field_instance)
        .unwrap();
    vm.heap
        .set_class_fields(
            class,
            vec![
                crate::CellContract::untyped_mutable(),
                crate::CellContract::untyped_mutable(),
            ]
            .into_boxed_slice(),
            false,
        )
        .unwrap();
    let replacement = vm
        .heap
        .alloc_tuple(&[
            Value::int(8),
            class,
            Value::int(0),
            Value::int(1),
            Value::bool(false),
        ])
        .unwrap();
    vm.heap.set_field(members, 0, replacement).unwrap();
    assert_eq!(read(&mut vm, two_field_instance), Ok(88));
    assert_eq!(read(&mut vm, two_field_instance), Ok(88));
    let prefix = vm
        .heap
        .alloc_tuple(&[
            Value::int(6),
            class,
            Value::int(0),
            Value::int(0),
            Value::bool(false),
        ])
        .unwrap();
    let layout = vm.heap.alloc_array(&[prefix, replacement]).unwrap();
    vm.heap
        .set_field(class, ClassSlot::Members as u32, layout)
        .unwrap();
    if vm.heap.phase() != GcPhase::Idle {
        while vm.heap.phase() != GcPhase::Idle {
            vm.gc_step(GcBudget::default()).unwrap();
        }
    }
    vm.begin_collection().unwrap();
    while vm.heap.phase() != GcPhase::Idle {
        vm.gc_step(GcBudget::default()).unwrap();
    }
    assert!(
        vm.heap.info(members).is_err(),
        "the position hint must not retain its old member array"
    );
    assert_eq!(read(&mut vm, two_field_instance), Ok(88));
    assert_eq!(read(&mut vm, two_field_instance), Ok(88));
}
