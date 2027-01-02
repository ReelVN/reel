//! Immutable outer box shadow shared by node properties and generated editor declarations.
use super::{AdapterError, stage};
use aside_vm::{Heap, HeapError, ObjectKind, Value, ValueTag};
use reel_ui::stage::BoxShadow;

const TAG: i64 = super::host_tag::HostTag::BoxShadow as i64;

pub(super) fn describe(api: &mut aside_host::source::Api) {
    use aside_compiler::semantic::TypeHint;
    use aside_host::source::{NamedType, named, number};
    api.refine(
        "reel::box_shadow",
        named("reel::types::BoxShadow"),
        &[
            ("x", number()),
            ("y", number()),
            ("blur", number()),
            ("color", TypeHint::String),
            ("spread", number()),
        ],
    );
    api.types.push(NamedType::new(
        "reel::types::BoxShadow",
        "Immutable outer box shadow. Construct with box_shadow and assign to box_shadow.",
        Vec::new(),
    ));
}

pub(super) fn contract() -> aside_host::NativeContract {
    use super::registry::{ALLOCATE, NativeParameter, native, optional};
    use aside_vm::bytecode::{BuiltinType, Const};

    native(
        "reel::box_shadow",
        vec![
            optional("x", Const::Int(0)),
            optional("y", Const::Int(0)),
            optional("blur", Const::Int(0)),
            NativeParameter {
                ty: BuiltinType::String,
                ..optional("color", Const::Utf8("#00000066".into()))
            },
            optional("spread", Const::Int(0)),
        ],
        BuiltinType::Any,
        ALLOCATE,
    )
}

fn finite_f32(value: f64, message: &'static str) -> Result<f64, AdapterError> {
    if !(value as f32).is_finite() {
        return Err(AdapterError::Input(message));
    }
    Ok(value)
}

pub(super) fn create(heap: &mut Heap, args: &[Value]) -> Result<Value, AdapterError> {
    let x = finite_f32(
        stage::number(heap, args[0])?,
        "box_shadow offset must be representable as finite f32",
    )?;
    let y = finite_f32(
        stage::number(heap, args[1])?,
        "box_shadow offset must be representable as finite f32",
    )?;
    let blur = finite_f32(
        stage::nonnegative(heap, args[2])?,
        "box_shadow blur must be nonnegative and finite",
    )?;
    let color = stage::color(heap, args[3])?;
    let spread = finite_f32(
        stage::number(heap, args[4])?,
        "box_shadow spread must be representable as finite f32",
    )?;
    let fields = heap.alloc_dict()?;
    Ok(heap.alloc_immutable_host(
        fields,
        &[
            Value::int(TAG),
            Value::float(x),
            Value::float(y),
            Value::float(blur),
            Value::int(u32::from_le_bytes(color) as i64),
            Value::float(spread),
        ],
    )?)
}

pub(super) fn validate(heap: &Heap, value: Value) -> Result<(), HeapError> {
    if value.tag() == ValueTag::Null
        || (heap.info(value)?.kind == ObjectKind::Host
            && heap.host_payload(value, 0)?.as_int() == Some(TAG))
    {
        Ok(())
    } else {
        Err(HeapError::PropertyInput(
            "box_shadow requires null or box_shadow(...)",
        ))
    }
}

pub(super) fn project(heap: &Heap, value: Value) -> Result<Option<BoxShadow>, HeapError> {
    if value.tag() == ValueTag::Null {
        return Ok(None);
    }
    Ok(Some(BoxShadow {
        x: heap.host_payload(value, 1)?.as_float().unwrap(),
        y: heap.host_payload(value, 2)?.as_float().unwrap(),
        blur: heap.host_payload(value, 3)?.as_float().unwrap(),
        color: (heap.host_payload(value, 4)?.as_int().unwrap() as u32).to_le_bytes(),
        spread: heap.host_payload(value, 5)?.as_float().unwrap(),
    }))
}
