use crate::NativeContract;
use aside_vm::{
    Heap, HeapError, Value, ValueTag,
    bytecode::BuiltinType,
    executor::{HostResponse, HostTicket, Vm, VmError},
};

#[derive(Debug)]
pub enum Error {
    Heap(HeapError),
    Vm(VmError),
    Allocation,
    Arguments,
}
impl From<HeapError> for Error {
    fn from(e: HeapError) -> Self {
        Self::Heap(e)
    }
}
impl From<VmError> for Error {
    fn from(e: VmError) -> Self {
        Self::Vm(e)
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for Error {}

/// A borrowed native call context, never stored as a VM continuation.
pub struct CallContext<'a, H> {
    pub host: &'a mut H,
    pub vm: &'a mut Vm,
    pub ticket: HostTicket,
}

/// Compute the native result. A resumable handler that has already responded
/// with a continuation returns `None` instead of a terminal value.
pub type NativeHandler<H, E> = fn(&mut H, &mut Vm, HostTicket) -> Result<Option<Value>, E>;

/// How an embedding host handles the operation in a replayable segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayPolicy {
    /// Deterministic computation or a write confined to the replay's local state.
    Pure,
    /// Execute once and reuse its recorded result or error during replay.
    Recorded,
    /// Suppress the transient effect during replay.
    LiveOnly,
    /// Reject the operation inside a replayable segment.
    Forbidden,
}

/// One native declaration shared by the embedder, compiler and editor.
pub struct NativeBinding<I = NativeHandler<(), Error>> {
    /// ABI used to admit bytecode and marshal arguments.
    pub contract: NativeContract,
    /// The direct entry point or the embedder's operation descriptor.
    pub invoke: I,
    /// Execution policy interpreted by the host.
    pub replay: ReplayPolicy,
    /// Markdown extracted from the exported function's Rust documentation.
    /// Tooling reads this static text by canonical symbol; VM linkage stores only the contract.
    pub documentation: &'static str,
    /// Exact author types beside the native declaration; runtime admission uses `contract`.
    pub source_signature: fn(&NativeContract) -> aside_compiler::semantic::ExternalSignature,
}

/// The registered signature and its source-authored Markdown, for editor tooling.
pub struct NativeDocumentation {
    /// Execution policy of the registered handler.
    pub replay: ReplayPolicy,
    pub contract: NativeContract,
    pub markdown: &'static str,
    pub signature: aside_compiler::semantic::ExternalSignature,
}

impl<I> NativeBinding<I> {
    /// Project the handler into a host dispatch table, retaining its declaration.
    pub fn map_handler<J>(self, map: impl FnOnce(I) -> J) -> NativeBinding<J> {
        NativeBinding {
            contract: self.contract,
            invoke: map(self.invoke),
            replay: self.replay,
            documentation: self.documentation,
            source_signature: self.source_signature,
        }
    }

    /// Project the registered defaults, Markdown and author types into the compiler.
    pub fn declaration(&self) -> crate::source::Declaration {
        let mut declaration =
            crate::source::Declaration::native(&self.contract, self.documentation);
        declaration.symbol.signature = Some((self.source_signature)(&self.contract));
        declaration
    }

    /// Export the source-level signature and Markdown to tooling.
    pub fn into_documentation(self) -> NativeDocumentation {
        let signature = (self.source_signature)(&self.contract);
        NativeDocumentation {
            replay: self.replay,
            contract: self.contract,
            markdown: self.documentation,
            signature,
        }
    }
}

/// Owned conversions used at the native boundary. Value itself is a borrowed
/// VM identity: retain it with a root before storing it beyond this call.
pub trait FromValue: Sized {
    const TYPE: BuiltinType;
    fn from_value(heap: &Heap, value: Value) -> Result<Self, Error>;
}
pub trait IntoValue {
    const TYPE: BuiltinType;
    fn into_value(self, heap: &mut Heap) -> Result<Value, Error>;
}
impl FromValue for Value {
    const TYPE: BuiltinType = BuiltinType::Any;
    fn from_value(_: &Heap, value: Value) -> Result<Self, Error> {
        Ok(value)
    }
}
impl IntoValue for Value {
    const TYPE: BuiltinType = BuiltinType::Any;
    fn into_value(self, _: &mut Heap) -> Result<Value, Error> {
        Ok(self)
    }
}
macro_rules! scalar {
    ($ty:ty, $kind:ident, $get:ident, $make:ident) => {
        impl FromValue for $ty {
            const TYPE: BuiltinType = BuiltinType::$kind;
            fn from_value(_: &Heap, value: Value) -> Result<Self, Error> {
                value.$get().ok_or(HeapError::TypeMismatch.into())
            }
        }
        impl IntoValue for $ty {
            const TYPE: BuiltinType = BuiltinType::$kind;
            fn into_value(self, _: &mut Heap) -> Result<Value, Error> {
                Ok(Value::$make(self))
            }
        }
    };
}
impl FromValue for i64 {
    const TYPE: BuiltinType = BuiltinType::Int;
    fn from_value(heap: &Heap, value: Value) -> Result<Self, Error> {
        heap.as_int(value).ok_or(HeapError::TypeMismatch.into())
    }
}
impl IntoValue for i64 {
    const TYPE: BuiltinType = BuiltinType::Int;
    fn into_value(self, heap: &mut Heap) -> Result<Value, Error> {
        Ok(heap.int(self)?)
    }
}
scalar!(f64, Float, as_float, float);
scalar!(bool, Bool, as_bool, bool);
impl IntoValue for () {
    const TYPE: BuiltinType = BuiltinType::Null;
    fn into_value(self, _: &mut Heap) -> Result<Value, Error> {
        Ok(Value::NULL)
    }
}
impl<T: FromValue> FromValue for Option<T> {
    const TYPE: BuiltinType = BuiltinType::Any;
    fn from_value(heap: &Heap, value: Value) -> Result<Self, Error> {
        if value.tag() == ValueTag::Null {
            Ok(None)
        } else {
            T::from_value(heap, value).map(Some)
        }
    }
}
impl<T: IntoValue> IntoValue for Option<T> {
    const TYPE: BuiltinType = BuiltinType::Any;
    fn into_value(self, heap: &mut Heap) -> Result<Value, Error> {
        match self {
            Some(v) => v.into_value(heap),
            None => Ok(Value::NULL),
        }
    }
}
impl FromValue for String {
    const TYPE: BuiltinType = BuiltinType::String;
    fn from_value(heap: &Heap, value: Value) -> Result<Self, Error> {
        let info = heap.info(value)?;
        if info.kind != aside_vm::ObjectKind::String {
            return Err(HeapError::TypeMismatch.into());
        }
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(info.len as usize)
            .map_err(|_| Error::Allocation)?;
        while bytes.len() < info.len as usize {
            bytes.extend_from_slice(heap.byte_segment(value, bytes.len() as u32)?);
        }
        String::from_utf8(bytes).map_err(|_| HeapError::TypeMismatch.into())
    }
}
impl IntoValue for String {
    const TYPE: BuiltinType = BuiltinType::String;
    fn into_value(self, heap: &mut Heap) -> Result<Value, Error> {
        Ok(heap.alloc_string(&self)?)
    }
}
impl IntoValue for &str {
    const TYPE: BuiltinType = BuiltinType::String;
    fn into_value(self, heap: &mut Heap) -> Result<Value, Error> {
        Ok(heap.alloc_string(self)?)
    }
}

impl<H, E: From<VmError>> NativeBinding<NativeHandler<H, E>> {
    /// Evaluate the binding and deliver its result on the same ticket.
    pub fn dispatch(&self, host: &mut H, vm: &mut Vm, ticket: HostTicket) -> Result<(), E> {
        if let Some(value) = (self.invoke)(host, vm, ticket)? {
            vm.respond(ticket, HostResponse::Ready(value))?;
        }
        Ok(())
    }
}

pub trait IntoConstant {
    fn into_constant(self) -> aside_vm::bytecode::Const;
}
macro_rules! constant {
    ($ty:ty, $variant:ident) => {
        impl IntoConstant for $ty {
            fn into_constant(self) -> aside_vm::bytecode::Const {
                aside_vm::bytecode::Const::$variant(self.into())
            }
        }
    };
}
constant!(i32, Int);
constant!(i64, Int);
constant!(bool, Bool);
constant!(&str, Utf8);
impl IntoConstant for f64 {
    fn into_constant(self) -> aside_vm::bytecode::Const {
        aside_vm::bytecode::Const::FloatBits(self.to_bits())
    }
}
pub fn constant(value: impl IntoConstant) -> aside_vm::bytecode::Const {
    value.into_constant()
}
