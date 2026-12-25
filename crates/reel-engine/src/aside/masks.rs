//! Immutable scalar mask expressions; the VM owns the complete shared graph.
use super::{AdapterError, stage, text};

// The source compiler and the VM share these constructor names and payload opcodes.
macro_rules! constructors {
    ( $($(#[doc = $line:expr])+ $variant:ident => ($name:literal, $opcode:literal)),+ $(,)?) => {
        #[derive(Clone, Copy, PartialEq, Eq)]
        #[repr(u8)]
        pub(super) enum Constructor { $($variant = $opcode),+ }

        impl Constructor {
            const ALL: &[Self] = &[$(Self::$variant),+];

            fn documentation(self) -> &'static str {
                match self {
                    $(Self::$variant => aside_host::doc_comments!($($line,)+),)+
                }
            }

            #[cfg(feature = "authoring")]
            pub(super) fn from_export(name: &str) -> Option<Self> {
                match name {
                    $($name => Some(Self::$variant),)+
                    _ => None,
                }
            }

            pub(super) fn symbol(self) -> &'static str {
                match self {
                    $(Self::$variant => concat!("reel::mask::", $name),)+
                }
            }

            fn from_opcode(opcode: i64) -> Self {
                match opcode {
                    $($opcode => Self::$variant,)+
                    _ => unreachable!("validated mask expression"),
                }
            }
        }
    };
}

constructors! {
    /// Create an immutable mask expression sampling image alpha. x/y and scale_x/y
    /// transform sampling; repeat accepts none, x, y or both. Source is a whole
    /// PNG, JPEG or prepared texture.
    Alpha => ("alpha", 0),
    /// Create an immutable mask expression sampling image grayscale. Sampling
    /// transform and repetition follow mask.alpha.
    Gray => ("gray", 1),
    /// Read the mask's live progress, softness, x or y parameter inside an immutable
    /// expression. Bind or animate the corresponding node property to vary it.
    Parameter => ("param", 2),
    /// Add two scalar mask expressions or numeric constants.
    Add => ("add", 3),
    /// Subtract the second mask expression or number from the first.
    Subtract => ("subtract", 4),
    /// Multiply two scalar mask expressions or numeric constants.
    Multiply => ("multiply", 5),
    /// Raise a scalar mask expression to a finite nonnegative power.
    Pow => ("pow", 6),
    /// Clamp a mask expression or number between numeric `min` and `max` bounds.
    /// The bounds default to zero and one.
    Clamp => ("clamp", 7),
    /// Apply smoothstep between edge0 and edge1 to a scalar mask expression.
    Smoothstep => ("smoothstep", 8),
}

impl Constructor {
    fn parameters(self) -> Vec<aside_host::NativeParameter> {
        use super::registry::{optional, required};
        use aside_vm::bytecode::Const;

        match self {
            Self::Alpha | Self::Gray => vec![
                required("source"),
                optional("x", Const::Int(0)),
                optional("y", Const::Int(0)),
                optional("scale_x", Const::Int(1)),
                optional("scale_y", Const::Int(1)),
                optional("repeat", Const::Utf8("none".into())),
            ],
            Self::Parameter => vec![required("name")],
            Self::Add | Self::Subtract | Self::Multiply => vec![required("a"), required("b")],
            Self::Pow => vec![required("value"), required("power")],
            Self::Clamp => vec![
                required("value"),
                optional("min", Const::Int(0)),
                optional("max", Const::Int(1)),
            ],
            Self::Smoothstep => vec![required("edge0"), required("edge1"), required("value")],
        }
    }
}

pub(super) fn bindings() -> impl Iterator<Item = super::registry::Binding> {
    use super::registry::{ALLOCATE, command, native};
    use aside_vm::bytecode::BuiltinType::Any;
    Constructor::ALL.iter().map(|&constructor| {
        command(
            super::dispatch::Kind::Mask(constructor),
            aside_host::ReplayPolicy::Pure,
            native(
                constructor.symbol(),
                constructor.parameters(),
                Any,
                ALLOCATE,
            ),
            constructor.documentation(),
        )
    })
}

pub(super) fn describe(api: &mut aside_host::source::Api) {
    use aside_compiler::semantic::TypeHint;
    use aside_host::source::{NamedType, named, number};
    let mask = named("reel::types::Mask");
    let scalar = TypeHint::Union(vec![mask.clone(), number()]);
    for constructor in Constructor::ALL {
        let contract =
            super::source::contract(constructor.symbol()).expect("registered mask constructor");
        let hints = contract
            .parameters
            .iter()
            .map(|parameter| {
                (
                    parameter.name.as_str(),
                    match parameter.name.as_str() {
                        "source" | "repeat" | "name" => TypeHint::String,
                        "power" | "min" | "max" => number(),
                        _ => scalar.clone(),
                    },
                )
            })
            .collect::<Vec<_>>();
        api.refine(&contract.symbol, mask.clone(), &hints);
    }
    api.types.push(NamedType::new(
        "reel::types::Mask",
        "An immutable scalar mask expression sampled by stage appearance and transitions.",
        Vec::new(),
    ));
}

use aside_vm::{Heap, HeapError, RootHandle, ObjectKind, Value};
use reel_ui::stage::{MaskChannel, MaskOp, MaskProgram};
use smallvec::{SmallVec, smallvec};
use std::{collections::HashMap, sync::Arc};

const TAG: i64 = super::host_tag::HostTag::Mask as i64;
// A sample has the most arguments, with its source, four coordinates and repeat mode.
const SAMPLE_ARGUMENTS: usize = 6;

pub(super) fn validate_source(path: &str) -> Result<(), AdapterError> {
    if path.is_empty() || path.ends_with(".reel-image") {
        return Err(AdapterError::Input(
            "mask source must be a whole image or prepared texture",
        ));
    }
    Ok(())
}

pub(super) fn parameter_index(name: &str) -> Option<u8> {
    match name {
        "progress" => Some(0),
        "softness" => Some(1),
        "x" => Some(2),
        "y" => Some(3),
        _ => None,
    }
}

fn scalar(heap: &Heap, value: Value) -> Result<f32, AdapterError> {
    let number = stage::number(heap, value)? as f32;
    if !number.is_finite() {
        return Err(AdapterError::Input(
            "mask number must be representable as finite f32",
        ));
    }
    Ok(number)
}

pub(super) fn validate(heap: &Heap, value: Value) -> Result<(), HeapError> {
    if scalar(heap, value).is_ok() {
        return Ok(());
    }
    if heap.info(value)?.kind == ObjectKind::Host
        && heap.host_payload(value, 0)?.as_int() == Some(TAG)
    {
        Ok(())
    } else {
        Err(HeapError::TypeMismatch)
    }
}

pub(super) fn create(
    heap: &mut Heap,
    constructor: Constructor,
    args: &[Value],
) -> Result<Value, AdapterError> {
    use Constructor::*;
    let mut payload: SmallVec<[Value; 2 + SAMPLE_ARGUMENTS]> =
        smallvec![Value::int(TAG), Value::int(constructor as i64)];
    payload.extend_from_slice(args);
    let values = &mut payload[2..];
    match constructor {
        Alpha | Gray => {
            let source = text::read_string(heap, args[0])?;
            validate_source(&source)?;
            for &value in &args[1..5] {
                validate(heap, value)?;
            }
            let repeat = stage::property_values::mask_repeat(&text::read_string(heap, args[5])?)
                .ok_or(AdapterError::Input(
                    "mask repeat must be none, x, y or both",
                ))?;
            values[5] = Value::int(i64::from(repeat));
        }
        Parameter => {
            let index = parameter_index(&text::read_string(heap, args[0])?).ok_or(
                AdapterError::Input("mask parameter must be progress, softness, x or y"),
            )?;
            values[0] = Value::int(i64::from(index));
        }
        Add | Subtract | Multiply | Smoothstep => {
            for &value in args {
                validate(heap, value)?;
            }
        }
        Pow => {
            validate(heap, args[0])?;
            if scalar(heap, args[1])? < 0. {
                return Err(AdapterError::Input("mask power must be nonnegative"));
            }
        }
        Clamp => {
            validate(heap, args[0])?;
            if scalar(heap, args[1])? > scalar(heap, args[2])? {
                return Err(AdapterError::Input("mask clamp minimum exceeds maximum"));
            }
        }
    }
    let fields = heap.alloc_dict()?;
    Ok(heap.alloc_immutable_host(fields, &payload)?)
}

pub(super) fn project(heap: &Heap, root: Value) -> Result<Arc<MaskProgram>, AdapterError> {
    if heap.info(root)?.kind == ObjectKind::String {
        let _charge = heap.budget_usage().reserve(
            heap.info(root)?.len as u64
                + (size_of::<MaskProgram>() + 5 * size_of::<MaskOp>() + size_of::<Arc<str>>())
                    as u64,
        )?;
        let source = text::read_string(heap, root)?;
        validate_source(&source)?;
        return Ok(MaskProgram::image(Arc::from(source)));
    }
    let mut charge = heap.budget_usage().reserve(
        (size_of::<Vec<MaskOp>>()
            + size_of::<Vec<Arc<str>>>()
            + size_of::<HashMap<RootHandle, u32>>()
            + size_of::<HashMap<u32, u32>>()
            + size_of::<Vec<(Value, bool)>>()
            + size_of::<(Value, bool)>()) as u64,
    )?;
    use Constructor::*;
    let mut operations = Vec::new();
    let mut sources = Vec::<Arc<str>>::new();
    let mut nodes = HashMap::<RootHandle, u32>::new();
    let mut constants = HashMap::<u32, u32>::new();
    let mut pending = vec![(root, false)];
    while let Some((value, ready)) = pending.pop() {
        if let Ok(number) = scalar(heap, value) {
            if !constants.contains_key(&number.to_bits()) {
                charge.resize(
                    charge.bytes()
                        + (4 * (size_of::<MaskOp>() + size_of::<(u32, u32)>() + 16)) as u64,
                )?;
            }
            constants.entry(number.to_bits()).or_insert_with(|| {
                let index = operations.len() as u32;
                operations.push(MaskOp::Constant(number.to_bits()));
                index
            });
            continue;
        }
        let handle = heap.handle(value)?;
        if nodes.contains_key(&handle) {
            continue;
        }
        let constructor = Constructor::from_opcode(heap.host_payload(value, 1)?.as_int().unwrap());
        let count = heap.host_payload_len(value)?;
        let args = (2..count)
            .map(|i| heap.host_payload(value, i))
            .collect::<Result<SmallVec<[_; SAMPLE_ARGUMENTS]>, _>>()?;
        let children = match constructor {
            Alpha | Gray => &args[1..5],
            Parameter => &[],
            Pow | Clamp => &args[..1],
            Add | Subtract | Multiply | Smoothstep => &args[..],
        };
        if !ready {
            // Charge vector growth, old allocations during growth, hash buckets and
            // the bounded operand work stack against the VM's existing heap budget.
            let overhead = 4
                * (size_of::<MaskOp>()
                    + size_of::<(RootHandle, u32)>()
                    + size_of::<Arc<str>>()
                    + 6 * size_of::<(Value, bool)>()
                    + 32);
            charge.resize(charge.bytes() + overhead as u64)?;
            pending.push((value, true));
            pending.extend(children.iter().rev().map(|&child| (child, false)));
            continue;
        }
        let index = |value: Value| -> Result<u32, AdapterError> {
            Ok(if let Ok(number) = scalar(heap, value) {
                constants[&number.to_bits()]
            } else {
                nodes[&heap.handle(value)?]
            })
        };
        let operation = match constructor {
            Alpha | Gray => {
                charge.resize(charge.bytes() + heap.info(args[0])?.len as u64)?;
                let source: Arc<str> = text::read_string(heap, args[0])?.into();
                let image = if let Some(index) = sources.iter().position(|s| *s == source) {
                    index
                } else {
                    sources.push(source);
                    sources.len() - 1
                } as u32;
                MaskOp::Sample {
                    image,
                    channel: if constructor == Alpha {
                        MaskChannel::Alpha
                    } else {
                        MaskChannel::Gray
                    },
                    coordinates: [
                        index(args[1])?,
                        index(args[2])?,
                        index(args[3])?,
                        index(args[4])?,
                    ],
                    repeat: args[5].as_int().unwrap() as u8,
                }
            }
            Parameter => MaskOp::Parameter(args[0].as_int().unwrap() as u8),
            Add => MaskOp::Add(index(args[0])?, index(args[1])?),
            Subtract => MaskOp::Subtract(index(args[0])?, index(args[1])?),
            Multiply => MaskOp::Multiply(index(args[0])?, index(args[1])?),
            Pow => MaskOp::Pow(index(args[0])?, scalar(heap, args[1])?.to_bits()),
            Clamp => MaskOp::Clamp(
                index(args[0])?,
                scalar(heap, args[1])?.to_bits(),
                scalar(heap, args[2])?.to_bits(),
            ),
            Smoothstep => MaskOp::Smoothstep(index(args[0])?, index(args[1])?, index(args[2])?),
        };
        nodes.insert(handle, operations.len() as u32);
        operations.push(operation);
    }
    MaskProgram::new(operations, sources).map_err(AdapterError::Input)
}
