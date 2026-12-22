//! Immutable text paint shared by node properties and generated editor declarations.
use super::{AdapterError, stage, text};
use aside_vm::{Heap, HeapError, ObjectKind, Value, ValueTag};
use reel_ui::core::{TextGradient, TextGradientSpace};

const TAG: i64 = super::host_tag::HostTag::Gradient as i64;

aside_host::native_documentation! {
    pub(super) fn documentation {
        /// Create a two-color text gradient. Colors use #rrggbb or #rrggbbaa.
        /// Angle is clockwise in the horizontal paragraph plane: 0 points up and
        /// 180 points down. The paint follows the paragraph's writing_mode.
        /// Space is bounds for the complete paragraph or glyph for each em square.
        /// Assign to text_gradient on text or control captions. Explicit rich-text
        /// colors override it; outlines and shadows keep their own colors.
        ///
        /// ```aside
        /// fn main() {
        ///     stage.replace(text("Morning", text_gradient: linear_gradient("#ffffff", "#999999")));
        /// }
        /// ```
        "reel::linear_gradient";
    }
}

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
        "Immutable two-color text paint. Construct with linear_gradient and assign to text_gradient.", Vec::new()));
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

pub(super) fn create(heap: &mut Heap, args: &[Value], limit: usize) -> Result<Value, AdapterError> {
    let from = stage::color(heap, args[0])?;
    let to = stage::color(heap, args[1])?;
    let angle = stage::number(args[2])?;
    if !angle.is_finite() {
        return Err(AdapterError::Input("gradient angle must be finite"));
    }
    let space = match text::read_string(heap, args[3], limit)?.as_str() {
        "bounds" => 0,
        "glyph" => 1,
        _ => {
            return Err(AdapterError::Input(
                "gradient space must be bounds or glyph",
            ));
        }
    };
    let fields = heap.alloc_table()?;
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

pub(super) fn validate(heap: &Heap, value: Value) -> Result<(), HeapError> {
    if value.tag() == ValueTag::Null
        || (heap.info(value)?.kind == ObjectKind::Host
            && heap.host_payload(value, 0)?.as_int() == Some(TAG))
    {
        Ok(())
    } else {
        Err(HeapError::TypeMismatch)
    }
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
