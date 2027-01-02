//! Aside storage, verified bytecode and a budgeted resumable execution core.
#![forbid(unsafe_code)]
mod builtin_methods;
pub mod bytecode;
pub use builtin_methods::{BuiltinDeclaration, BuiltinMethod, BuiltinParameter};
mod budget;
mod cell;
mod class;
mod dependencies;
pub mod executor;
mod fault;
mod gc;
mod heap;
mod host_types;
mod payload;
mod slots;
mod subscribers;
mod type_checks;
mod value;

pub use budget::{HeapBudgetUsage, Reservation as HeapReservation, SharedHeapReservation};
pub use cell::{CellContract, CellInfo};
pub use class::InstanceField;
pub use fault::{
    CauseInfo, CauseKind, CloseKind, CoreErrorInfo, FaultCauseCursor, FaultCode, FaultGraphCursor,
    FaultGraphStep, FaultId, FaultInfo, FaultRoot, FaultStackCursor, NewFault, ReplacedExit,
    StackEntry, StackFrameKind,
};
pub use gc::{GcBudget, GcPhase, GcProgress};
pub use heap::{
    DictLookupProgress, DictLookupStatus, DictRead, DictStringLookup, Heap, HeapError, HeapLimits,
    HeapSnapshot, HeapStats, HostPropertyValidator, ObjectInfo, ObjectKind, PropertyBatch,
    PropertyBatchProgress, PropertyId, PropertyRead, PropertyWrites, RootKind, RootOwner,
    RootToken,
};
pub use host_types::{HostCallableSupport, HostMethodSupport, HostTypeId, HostTypeSupport};
pub use payload::{
    BYTE_CHUNK_BYTES, BYTE_CHUNK_LEN, CHUNK_METADATA_BYTES, VALUE_CHUNK_BYTES, VALUE_CHUNK_LEN,
};
pub use value::{HeapId, RootHandle, SessionEpoch, Value, ValueTag, WeakHandle};

// Enforced by both native and 32-bit cross compilation, without runtime linking.
const _: () = assert!(std::mem::size_of::<Value>() == 8);
const _: () = assert!(std::mem::align_of::<Value>() == std::mem::align_of::<u64>());
