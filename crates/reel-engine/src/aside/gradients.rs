//! Immutable text paint shared by node properties and generated editor declarations.
use super::{AdapterError, stage, text};
use aside_vm::{Heap, HeapError, ObjectKind, Value, ValueTag};
use reel_ui::core::{TextGradient, TextGradientSpace};

const TAG: i64 = super::host_tag::HostTag::Gradient as i64;

pub(super) fn describe(api: &mut aside_host::source::Api) {
    use aside_compiler::semantic::TypeHint;
    use aside_host::source::{NamedType, named, number};
    api.refine(
        "reel::linear_gradient",
        named("reel::types::LinearGradient"),
        &[
            ("from", TypeHint::String),
            ("to", TypeHint::String),
            ("angle", number()),
            ("space", TypeHint::String),
        ],
    );
    api.types.push(NamedType::new("reel::types::LinearGradient",
        "Immutable two-color linear gradient paint. Construct with linear_gradient and assign to text_gradient or background.", Vec::new()));
}

pub(super) fn contract() -> aside_host::NativeContract {
    use super::registry::{ALLOCATE, NativeParameter, native, optional, typed};
    use aside_vm::bytecode::{BuiltinType, Const};

    native(
        "reel::linear_gradient",
        vec![
            typed("from", BuiltinType::String),
            typed("to", BuiltinType::String),
            optional("angle", Const::Int(180)),
            NativeParameter {
                ty: BuiltinType::String,
                ..optional("space", Const::Utf8("bounds".into()))
            },
        ],
        BuiltinType::Any,
        ALLOCATE,
    )
}

pub(super) fn create(heap: &mut Heap, args: &[Value]) -> Result<Value, AdapterError> {
    let from = stage::color(heap, args[0])?;
    let to = stage::color(heap, args[1])?;
    let angle = stage::number(heap, args[2])?;
    if !angle.is_finite() {
        return Err(AdapterError::Input("gradient angle must be finite"));
    }
    let space = match text::read_string(heap, args[3])?.as_str() {
        "bounds" => 0,
        "glyph" => 1,
        _ => {
            return Err(AdapterError::Input(
                "gradient space must be bounds or glyph",
            ));
        }
    };
    let fields = heap.alloc_dict()?;
    Ok(heap.alloc_immutable_host(
        fields,
        &[
            Value::int(TAG),
            Value::int(u32::from_le_bytes(from) as i64),
            Value::int(u32::from_le_bytes(to) as i64),
            Value::float(angle.rem_euclid(360.)),
            Value::int(space),
        ],
    )?)
}

pub(super) fn is_gradient(heap: &Heap, value: Value) -> Result<bool, HeapError> {
    Ok(heap.info(value)?.kind == ObjectKind::Host
        && heap.host_payload(value, 0)?.as_int() == Some(TAG))
}

pub(super) fn validate(heap: &Heap, value: Value) -> Result<(), HeapError> {
    if value.tag() == ValueTag::Null || is_gradient(heap, value)? {
        Ok(())
    } else {
        Err(HeapError::TypeMismatch)
    }
}

pub(super) fn validate_background(heap: &Heap, value: Value) -> Result<(), HeapError> {
    if !is_gradient(heap, value)? {
        return Err(HeapError::TypeMismatch);
    }
    if heap.host_payload(value, 4)?.as_int() != Some(0) {
        return Err(HeapError::PropertyInput(
            "background linear_gradient requires space \"bounds\"",
        ));
    }
    Ok(())
}

pub(super) fn project_background(
    heap: &Heap,
    value: Value,
) -> Result<reel_ui::stage::StageBackground, AdapterError> {
    if heap.host_payload(value, 4)?.as_int() != Some(0) {
        return Err(AdapterError::Input(
            "background linear_gradient requires space \"bounds\"",
        ));
    }
    Ok(reel_ui::stage::StageBackground::LinearGradient {
        from: (heap.host_payload(value, 1)?.as_int().unwrap() as u32).to_le_bytes(),
        to: (heap.host_payload(value, 2)?.as_int().unwrap() as u32).to_le_bytes(),
        angle: heap.host_payload(value, 3)?.as_float().unwrap(),
    })
}

pub(super) fn project(heap: &Heap, value: Value) -> Result<Option<TextGradient>, HeapError> {
    if value.tag() == ValueTag::Null {
        return Ok(None);
    }
    Ok(Some(TextGradient {
        from: (heap.host_payload(value, 1)?.as_int().unwrap() as u32).to_le_bytes(),
        to: (heap.host_payload(value, 2)?.as_int().unwrap() as u32).to_le_bytes(),
        angle: heap.host_payload(value, 3)?.as_float().unwrap(),
        space: if heap.host_payload(value, 4)?.as_int() == Some(0) {
            TextGradientSpace::Bounds
        } else {
            TextGradientSpace::Glyph
        },
    }))
}
