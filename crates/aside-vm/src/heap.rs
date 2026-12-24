mod array;
mod changes;
mod model;
mod portable_array;
pub use changes::ChangeCursor;
mod properties;
mod reactive;
mod read;
mod roots;
pub(crate) use read::ObjectRead;
pub(crate) mod snapshot;
mod storage;
pub(crate) use reactive::DerivedSlot;
mod dict;
use crate::HeapBudgetUsage;
use crate::gc::Collector;
use crate::payload::{Bytes, Dict, Payload, Values};
use crate::root_ranges::{BOOK_BYTES, RangeDescriptor};
use crate::slots::{HeapKey, RangeKey, RootKey, Slots, heap_key, index};
use crate::{GcPhase, HeapHandle, HeapId, SessionEpoch, Value, WeakHandle};
pub use dict::*;
pub use properties::{
    PropertyBatch, PropertyBatchProgress, PropertyId, PropertyRead, PropertyWrites,
};
use slotmap::Key;
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum ObjectKind {
    Cell,
    Array,
    Tuple,
    Dict,
    String,
    Bytes,
    TextBuffer,
    ByteBuffer,
    Class,
    Instance,
    Closure,
    BoundBuiltin,
    BoundNative,
    BoundScript,
    Super,
    PropertyRef,
    Generator,
    Thread,
    Future,
    WeakRef,
    Host,
    Set,
    Range,
    Iterator,
    FaultEnvelope,
    FaultStack,
    FaultCause,
    CoreError,
    /// Private reactive dependency sequence; not a script-mutable array.
    Dependencies,
}
impl ObjectKind {
    fn values(self) -> bool {
        !matches!(
            self,
            Self::String
                | Self::Bytes
                | Self::TextBuffer
                | Self::ByteBuffer
                | Self::WeakRef
                | Self::FaultEnvelope
                | Self::FaultStack
                | Self::FaultCause
                | Self::CoreError
        )
    }
    fn record(self) -> bool {
        matches!(
            self,
            Self::Dict
                | Self::Class
                | Self::Instance
                | Self::Closure
                | Self::BoundBuiltin
                | Self::BoundNative
                | Self::BoundScript
                | Self::Super
                | Self::PropertyRef
                | Self::Generator
                | Self::Thread
                | Self::Future
                | Self::Host
                | Self::Set
                | Self::Range
                | Self::Iterator
        )
    }
    fn weak_target(self) -> bool {
        !matches!(self, Self::Tuple | Self::String | Self::Bytes)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub enum RootKind {
    TaskFrame,
    Session,
    ModuleSet,
    Delivery,
    NativeContinuation,
    Host,
    Work,
    Arguments,
    Exception,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, serde::Serialize, serde::Deserialize)]
pub struct RootOwner(pub u64);

/// Explicitly owned registration. Release through the heap; copying is not a new root.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RootToken {
    heap: HeapId,
    epoch: SessionEpoch,
    key: RootKey,
    _thread: PhantomData<Rc<()>>,
}
impl RootToken {
    pub fn heap_id(self) -> HeapId {
        self.heap
    }
    pub fn epoch(self) -> SessionEpoch {
        self.epoch
    }
}

#[derive(Clone, Copy, Debug)]
pub struct HeapLimits {
    /// Optional host count quotas. Defaults are the slotmap representation ceiling.
    pub max_objects: u32,
    pub max_roots: u32,
    pub max_root_ranges: u32,
    /// Optional host byte quota; u64::MAX leaves allocation to available memory.
    /// Usage and peaks are tracked independently of this admission limit.
    pub max_bytes: u64,
    pub max_mutation_values: u32,
    pub max_mutation_bytes: u32,
}
impl Default for HeapLimits {
    fn default() -> Self {
        Self {
            max_objects: u32::MAX - 1,
            max_roots: u32::MAX - 1,
            max_root_ranges: u32::MAX - 1,
            max_bytes: u64::MAX,
            max_mutation_values: 256,
            max_mutation_bytes: 4096,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HeapError {
    InvalidLimits,
    IdentityExhausted,
    CycleExhausted,
    CollectionInProgress,
    ConcurrentModification,
    WrongHeap,
    WrongEpoch,
    InvalidHandle,
    RetiredHost,
    BindingCycle,
    PropertyConflict,
    UnconfirmedLive,
    InvalidRoot,
    WrongKind,
    OutOfBounds,
    ObjectCapacity,
    RootCapacity,
    InvalidRootRange,
    RootRangeCapacity,
    WindowCapacity,
    RootProviderAttached,
    MissingRootProvider,
    WrongRootProvider,
    RootRangeLength {
        expected: u32,
        actual: u32,
    },
    UninitializedSlot,
    UninitializedCell,
    UninitializedField,
    ConstructionFailed,
    AlreadyInitialized,
    ReadOnly,
    TypeMismatch,
    /// A host property failed validation with an author-facing explanation.
    /// Script writes can retain up to 64 UTF-8 bytes of detail on a Type fault.
    PropertyInput(&'static str),
    InvalidRangeCursor,
    AllocationFailure,
    HeapUnavailable,
    OperationLimit {
        requested: u64,
        limit: u64,
    },
    ResourceLimit {
        requested: u64,
        used: u64,
        limit: u64,
    },
}
impl std::fmt::Display for HeapError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}
impl std::error::Error for HeapError {}

#[derive(Clone, Copy, Debug)]
pub struct ObjectInfo {
    pub kind: ObjectKind,
    /// Element count for values, byte count for text/buffers.
    pub len: u32,
    pub content_version: u64,
    pub structure_version: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct HeapStats {
    pub collections: u64,
    pub gc_units: u64,
    pub live_objects: u32,
    pub pending_objects: u32,
    pub roots: u32,
    pub retired_objects: u32,
    pub retired_roots: u32,
    pub root_ranges: u32,
    pub retired_root_ranges: u32,
    pub external_bytes: u64,
    pub reserved_bytes: u64,
    pub payload_bytes: u64,
    pub pending_bytes: u64,
    pub peak_pending_bytes: u64,
    pub charged_bytes: u64,
    pub peak_charged_bytes: u64,
    pub chunk_allocations: u64,
    pub gray_len: u32,
    pub allocation_queue_len: u32,
}

/// Static validation contract with a stable snapshot name and version.
/// Hosts retain one reference to this descriptor; snapshot identity uses its
/// declared name/version, independent of callback addresses or code generation.
pub struct HostPropertyValidator {
    name: &'static str,
    version: u32,
    callback: fn(&PropertyRead<'_>, Value, u32, Value) -> Result<(), HeapError>,
}
impl HostPropertyValidator {
    /// Declare a trusted, allocation-free host property validator. The field
    /// index identifies an existing own field; related proposed fields are read
    /// through the supplied view. The callback cannot execute script or wait,
    /// and errors precede publication. Register this descriptor before capture.
    pub const fn new(
        name: &'static str,
        version: u32,
        callback: fn(&PropertyRead<'_>, Value, u32, Value) -> Result<(), HeapError>,
    ) -> Self {
        Self {
            name,
            version,
            callback,
        }
    }
    /// Stable adapter name stored in snapshots.
    pub const fn name(&self) -> &'static str {
        self.name
    }
    /// Contract version stored with the adapter name.
    pub const fn version(&self) -> u32 {
        self.version
    }
    fn validate(
        &self,
        view: &PropertyRead<'_>,
        host: Value,
        field: u32,
        value: Value,
    ) -> Result<(), HeapError> {
        (self.callback)(view, host, field, value)
    }
}

static IMMUTABLE_HOST: HostPropertyValidator =
    HostPropertyValidator::new("aside.immutable-host", 1, |_, _, _, _| {
        Err(HeapError::ReadOnly)
    });

pub(crate) struct ObjectExtras {
    pub host_validator: Option<&'static HostPropertyValidator>,
    pub host_await: Option<crate::bytecode::NativeId>,
    pub host_call: Option<crate::bytecode::FunctionId>,
    pub observable_fields: u32,
    pub observable_writable: u32,
    pub property_owner: Option<HeapKey>,
    pub model_visit: u64,
    pub model_metadata: Value,
    pub reactive_subscribers: Value,
    pub derived_previous: Option<HeapKey>,
    pub derived_next: Option<HeapKey>,
    pub evaluation: u64,
    pub property_generation: u64,
    pub weak: Option<HeapHandle>,
    pub class_fields: Option<Box<[crate::CellContract]>>,
    pub class_has_initializers: bool,
}

impl Default for ObjectExtras {
    fn default() -> Self {
        Self {
            host_validator: None,
            host_await: None,
            host_call: None,
            observable_fields: 0,
            observable_writable: 0,
            property_owner: None,
            model_visit: 0,
            model_metadata: Value::NULL,
            reactive_subscribers: Value::NULL,
            derived_previous: None,
            derived_next: None,
            evaluation: 0,
            property_generation: 0,
            weak: None,
            class_fields: None,
            class_has_initializers: false,
        }
    }
}

pub(crate) struct Object {
    pub payload: Payload,
    pub extras: Option<Box<ObjectExtras>>,
    pub mark: u64,
    pub content_version: u64,
    pub structure_version: u64,
    pub charged: u64,
    pub scan: u32,
    pub kind: ObjectKind,
    pub host_model_value: bool,
    pub model: bool,
    pub readonly_collection: bool,
    pub reactive_scanned: bool,
    pub derived: bool,
    pub derived_dirty: bool,
    pub metadata_scanned: bool,
    pub queued: bool,
    pub dying: bool,
    pub class_members: bool,
    watched: bool,
}

const _: () = assert!(size_of::<Object>() <= 96);

impl Object {
    #[inline]
    pub fn extras_mut(&mut self) -> &mut ObjectExtras {
        self.extras.get_or_insert_with(Box::default)
    }
    #[inline]
    pub fn host_validator(&self) -> Option<&'static HostPropertyValidator> {
        self.extras.as_deref().and_then(|e| e.host_validator)
    }
    #[inline]
    pub fn host_await(&self) -> Option<crate::bytecode::NativeId> {
        self.extras.as_deref().and_then(|e| e.host_await)
    }
    #[inline]
    pub fn host_call(&self) -> Option<crate::bytecode::FunctionId> {
        self.extras.as_deref().and_then(|e| e.host_call)
    }
    #[inline]
    pub fn observable_fields(&self) -> u32 {
        self.extras.as_deref().map_or(0, |e| e.observable_fields)
    }
    #[inline]
    pub fn observable_writable(&self) -> u32 {
        self.extras.as_deref().map_or(0, |e| e.observable_writable)
    }
    #[inline]
    pub fn property_owner(&self) -> Option<HeapKey> {
        self.extras.as_deref().and_then(|e| e.property_owner)
    }
    #[inline]
    pub fn model_visit(&self) -> u64 {
        self.extras.as_deref().map_or(0, |e| e.model_visit)
    }
    #[inline]
    pub fn model_metadata(&self) -> Value {
        self.extras
            .as_deref()
            .map_or(Value::NULL, |e| e.model_metadata)
    }
    #[inline]
    pub fn reactive_subscribers(&self) -> Value {
        self.extras
            .as_deref()
            .map_or(Value::NULL, |e| e.reactive_subscribers)
    }
    #[inline]
    pub fn derived_next(&self) -> Option<HeapKey> {
        self.extras.as_deref().and_then(|e| e.derived_next)
    }
    #[inline]
    pub fn evaluation(&self) -> u64 {
        self.extras.as_deref().map_or(0, |e| e.evaluation)
    }
    #[inline]
    pub fn property_generation(&self) -> u64 {
        self.extras.as_deref().map_or(0, |e| e.property_generation)
    }
    #[inline]
    pub fn weak(&self) -> Option<HeapHandle> {
        self.extras.as_deref().and_then(|e| e.weak)
    }

    fn mark_for_scan(&mut self, cycle: u64) -> bool {
        if self.mark == cycle {
            return false;
        }
        self.mark = cycle;
        self.scan = 0;
        self.metadata_scanned = false;
        self.reactive_scanned = false;
        self.queued = self.extras.as_deref().is_some_and(|e| {
            !e.model_metadata.same_bits(Value::NULL)
                || !e.reactive_subscribers.same_bits(Value::NULL)
        }) || self.payload.has_edges();
        self.queued
    }
}
pub(crate) struct Root {
    pub value: Value,
    pub owner: RootOwner,
    pub kind: RootKind,
}

/// Single-threaded integer-handle graph. All publishing writes pass the barrier.
pub struct Heap {
    pub(crate) code: Option<Rc<crate::fault::CodeLease>>,
    portable_arrays: Vec<portable_array::PortableArrayItem>,
    has_typed_arrays: bool,
    pub(crate) id: HeapId,
    pub(crate) epoch: SessionEpoch,
    pub(crate) objects: Slots<HeapKey, Object>,
    roots: Slots<RootKey, Root>,
    pub(crate) root_index: Vec<Option<RootKey>>,
    pub(crate) root_scan_len: usize,
    pub(crate) ranges: Slots<RangeKey, RangeDescriptor>,
    pub(crate) range_index: Vec<Option<RangeKey>>,
    pub(crate) range_occupied: Vec<u64>,
    pub(crate) range_scan_len: usize,
    pub(crate) next_attachment: u64,
    pub(crate) usage: HeapBudgetUsage,
    pub(crate) allocations: VecDeque<HeapKey>,
    pub(crate) weak_refs: VecDeque<HeapKey>,
    pub(crate) gray: VecDeque<HeapKey>,
    pub(crate) release: VecDeque<HeapKey>,
    pub(crate) gc: Collector,
    property_work: Vec<(PropertyId, Value)>,
    property_batch: Vec<properties::PreparedProperty>,
    property_batch_index: hashbrown::HashMap<(u64, u32), usize>,
    property_index_work: std::cell::Cell<u64>,
    property_traversal_work: std::cell::Cell<u64>,
    property_work_used: std::cell::Cell<u64>,
    property_validation_work: std::cell::Cell<u64>,
    property_validation_limit: std::cell::Cell<u64>,
    property_bindings: Vec<properties::PreparedBinding>,
    derived_disconnect_work: Vec<Value>,
    model_work: Vec<Value>,
    model_walk: u64,
    reactive_head: Option<HeapKey>,
    reactive_tail: Option<HeapKey>,
    reactive_capture: Option<Value>,
    evaluation: u64,
    binding_revision: u64,
    freshness_walk: u64,
    pub(crate) changes: changes::Changes,
    host_retirement_revision: u64,
    host_write_revision: u64,
    pub(crate) class_layout_version: u64,
    validating_properties: bool,
    pub(crate) limits: HeapLimits,
    reserved: u64,
    payload_bytes: u64,
    pub(crate) pending_bytes: u64,
    pub(crate) peak_pending_bytes: u64,
    chunk_allocations: u64,
    _thread: PhantomData<Rc<()>>,
}

impl Heap {
    pub fn new(epoch: SessionEpoch, limits: HeapLimits) -> Result<Self, HeapError> {
        Self::with_retirement(epoch, limits, u32::MAX)
    }
    pub(crate) fn with_retirement(
        epoch: SessionEpoch,
        limits: HeapLimits,
        retirement: u32,
    ) -> Result<Self, HeapError> {
        if limits.max_objects == 0
            || limits.max_objects == u32::MAX
            || limits.max_roots == 0
            || limits.max_roots == u32::MAX
            || limits.max_root_ranges == u32::MAX
            || limits.max_mutation_values == 0
            || limits.max_mutation_bytes == 0
        {
            return Err(HeapError::InvalidLimits);
        }
        let initial_objects = limits.max_objects.min(16) as usize;
        let initial_roots = limits.max_roots.min(16) as usize;
        let initial_ranges = limits.max_root_ranges.min(16) as usize;
        let estimate = Slots::<HeapKey, Object>::bytes_for(initial_objects)
            + Slots::<RootKey, Root>::bytes_for(initial_roots)
            + Slots::<RangeKey, RangeDescriptor>::bytes_for(initial_ranges)
            + initial_objects as u64 * 3 * size_of::<HeapKey>() as u64
            + (initial_roots as u64 + 1) * size_of::<Option<RootKey>>() as u64
            + (initial_ranges as u64 + 1) * size_of::<Option<RangeKey>>() as u64
            + ((initial_ranges + 1).div_ceil(64) * size_of::<u64>()) as u64
            + BOOK_BYTES
            + std::mem::size_of::<Self>() as u64;
        if estimate > limits.max_bytes {
            return Err(HeapError::ResourceLimit {
                requested: estimate,
                used: 0,
                limit: limits.max_bytes,
            });
        }
        // Avoid allocator/layout overflow on 32-bit before any large allocation.
        if estimate > isize::MAX as u64 {
            return Err(HeapError::InvalidLimits);
        }
        let usage = HeapBudgetUsage::new(limits.max_bytes);
        usage.charge(estimate - BOOK_BYTES);
        let mut heap = Self {
            code: None,
            portable_arrays: Vec::new(),
            has_typed_arrays: false,
            id: HeapId::fresh().ok_or(HeapError::IdentityExhausted)?,
            epoch,
            objects: Slots::new(initial_objects, limits.max_objects as usize, retirement),
            roots: Slots::new(initial_roots, limits.max_roots as usize, retirement),
            root_index: vec![None; initial_roots + 1],
            root_scan_len: 0,
            ranges: Slots::new(initial_ranges, limits.max_root_ranges as usize, retirement),
            range_index: vec![None; initial_ranges + 1],
            range_occupied: vec![0; (initial_ranges + 1).div_ceil(64)],
            range_scan_len: 0,
            next_attachment: 0,
            usage,
            allocations: VecDeque::with_capacity(initial_objects),
            weak_refs: VecDeque::new(),
            gray: VecDeque::with_capacity(initial_objects),
            release: VecDeque::with_capacity(initial_objects),
            gc: Collector::default(),
            property_work: Vec::new(),
            property_batch: Vec::new(),
            property_batch_index: hashbrown::HashMap::default(),
            property_index_work: std::cell::Cell::new(0),
            property_traversal_work: std::cell::Cell::new(0),
            property_work_used: std::cell::Cell::new(0),
            property_validation_work: std::cell::Cell::new(0),
            property_validation_limit: std::cell::Cell::new(u64::MAX),
            property_bindings: Vec::new(),
            derived_disconnect_work: Vec::new(),
            model_work: Vec::new(),
            model_walk: 0,
            reactive_head: None,
            reactive_tail: None,
            reactive_capture: None,
            evaluation: 0,
            binding_revision: 1,
            freshness_walk: 0,
            changes: Default::default(),
            host_retirement_revision: 0,
            host_write_revision: 0,
            class_layout_version: 1,
            validating_properties: false,
            limits,
            reserved: estimate,
            payload_bytes: 0,
            pending_bytes: 0,
            peak_pending_bytes: 0,
            chunk_allocations: 0,
            _thread: PhantomData,
        };
        let actual = heap.objects.reserved_bytes()
            + heap.roots.reserved_bytes()
            + (heap.root_index.capacity() * std::mem::size_of::<Option<RootKey>>()) as u64
            + heap.ranges.reserved_bytes()
            + (heap.range_index.capacity() * std::mem::size_of::<Option<RangeKey>>()) as u64
            + (heap.range_occupied.capacity() * size_of::<u64>()) as u64
            + BOOK_BYTES
            + ((heap.allocations.capacity() + heap.gray.capacity() + heap.release.capacity())
                * std::mem::size_of::<HeapKey>()) as u64
            + std::mem::size_of::<Self>() as u64;
        if actual > estimate {
            heap.usage.ensure(actual - estimate)?;
            heap.usage.charge(actual - estimate);
        } else {
            heap.usage.refund(estimate - actual);
        }
        heap.reserved = actual;
        Ok(heap)
    }
    pub fn id(&self) -> HeapId {
        self.id
    }
    pub fn epoch(&self) -> SessionEpoch {
        self.epoch
    }
    pub fn phase(&self) -> GcPhase {
        self.gc.phase
    }
    pub fn stats(&self) -> HeapStats {
        let pending = self.release.len() as u32;
        HeapStats {
            collections: self.gc.cycle,
            gc_units: self.gc.units,
            live_objects: self.objects.occupied() as u32 - pending,
            pending_objects: pending,
            roots: self.roots.occupied() as u32,
            retired_objects: self.objects.retired() as u32,
            retired_roots: self.roots.retired() as u32,
            root_ranges: self.ranges.occupied() as u32,
            retired_root_ranges: self.ranges.retired() as u32,
            external_bytes: self.usage.charged_bytes() - self.reserved - self.payload_bytes,
            reserved_bytes: self.reserved,
            payload_bytes: self.payload_bytes,
            pending_bytes: self.pending_bytes,
            peak_pending_bytes: self.peak_pending_bytes,
            charged_bytes: self.usage.charged_bytes(),
            peak_charged_bytes: self.usage.peak_charged_bytes(),
            chunk_allocations: self.chunk_allocations,
            gray_len: self.gray.len() as u32,
            allocation_queue_len: self.allocations.len() as u32,
        }
    }
    pub(crate) fn ensure_bytes(&self, bytes: u64) -> Result<(), HeapError> {
        self.usage.ensure(bytes)
    }
    fn charge_delta(&mut self, old_cap_bytes: u64, new_cap_bytes: u64) -> Result<(), HeapError> {
        if new_cap_bytes > old_cap_bytes {
            let growth = new_cap_bytes - old_cap_bytes;
            self.ensure_bytes(growth)?;
            self.charge(growth, 1);
        } else if new_cap_bytes < old_cap_bytes {
            self.freed(old_cap_bytes - new_cap_bytes);
        }
        Ok(())
    }

    fn grow_payload(&mut self, key: HeapKey, extra: u64) -> Result<(), HeapError> {
        if extra == 0 {
            return Ok(());
        }
        let old = self.objects.get(key).unwrap().charged;
        self.charge_delta(old, old + extra)?;
        let object = self.objects.get_mut(key).unwrap();
        let result = match &mut object.payload {
            Payload::Values(values) => values.grow(extra),
            Payload::Dict(dict) => dict.values.grow(extra),
            Payload::Bytes(bytes) => bytes.grow(extra),
            Payload::Dependencies(deps) => deps.values.grow(extra),
            _ => unreachable!(),
        };
        if let Err(error) = result {
            self.freed(extra);
            return Err(error);
        }
        object.charged += extra;
        Ok(())
    }

    fn charge(&mut self, bytes: u64, chunks: u64) {
        self.gc.allocated_bytes = self.gc.allocated_bytes.saturating_add(bytes);
        self.payload_bytes += bytes;
        self.chunk_allocations += chunks;
        self.usage.charge(bytes);
    }
    pub(crate) fn freed(&mut self, bytes: u64) {
        self.payload_bytes -= bytes;
        self.usage.refund(bytes);
    }
    pub(crate) fn key(&self, value: Value) -> Result<HeapKey, HeapError> {
        let (heap, raw) = value.object_parts().ok_or(HeapError::WrongKind)?;
        if heap != self.id {
            return Err(HeapError::WrongHeap);
        }
        heap_key(raw).ok_or(HeapError::InvalidHandle)
    }
    pub(crate) fn object(&self, key: HeapKey) -> Result<&Object, HeapError> {
        let obj = self
            .objects
            .get(key)
            .filter(|o| !o.dying)
            .ok_or(HeapError::InvalidHandle)?;
        if self.gc.cutoff() && obj.mark != self.gc.cycle {
            return Err(HeapError::UnconfirmedLive);
        }
        Ok(obj)
    }
    pub(crate) fn validate_value(&self, value: Value) -> Result<(), HeapError> {
        if value.object_parts().is_some() {
            self.object(self.key(value)?)?;
        }
        Ok(())
    }
    pub(crate) fn shade(&mut self, value: Value) {
        if self.gc.phase != GcPhase::Mark {
            return;
        }
        let Some((_, raw)) = value.object_parts() else {
            return;
        };
        let key = heap_key(raw).expect("validated full key");
        if let Some(obj) = self.objects.get_mut(key)
            && !obj.dying
            && obj.mark_for_scan(self.gc.cycle)
        {
            assert!(self.gray.len() < self.limits.max_objects as usize);
            self.gray.push_back(key);
        }
    }
    fn barrier(&mut self, value: Value) -> Result<(), HeapError> {
        self.root_insertion_barrier(value)
    }
    #[inline]
    pub(crate) fn root_insertion_barrier(&mut self, value: Value) -> Result<(), HeapError> {
        if value.tag() != crate::ValueTag::Object {
            return Ok(());
        }
        self.object_insertion_barrier(value)
    }
    fn object_insertion_barrier(&mut self, value: Value) -> Result<(), HeapError> {
        let key = self.key(value)?;
        let obj = self
            .objects
            .get_mut(key)
            .filter(|o| !o.dying)
            .ok_or(HeapError::InvalidHandle)?;
        if self.gc.cutoff() && obj.mark != self.gc.cycle {
            return Err(HeapError::UnconfirmedLive);
        }
        // The validated mutable borrow also performs insertion marking; no
        // collection or slot reuse can intervene between these two operations.
        if self.gc.phase == GcPhase::Mark && obj.mark_for_scan(self.gc.cycle) {
            assert!(self.gray.len() < self.limits.max_objects as usize);
            self.gray.push_back(key);
        }
        Ok(())
    }
    fn input_bytes(&self, input: &[u8]) -> Result<(), HeapError> {
        if input.len() as u64 > self.limits.max_mutation_bytes as u64 {
            return Err(HeapError::OperationLimit {
                requested: input.len() as u64,
                limit: self.limits.max_mutation_bytes as u64,
            });
        }
        Ok(())
    }
    pub(crate) fn allocate(
        &mut self,
        kind: ObjectKind,
        payload: Payload,
        weak: Option<HeapHandle>,
        charged: u64,
    ) -> Value {
        // All capacity/budget/type validation and initial-edge barriers preceded this.
        let chunks = match &payload {
            Payload::Values(v) => v.owned_chunks(),
            Payload::Dict(d) => d.values.owned_chunks(),
            Payload::Bytes(b) => b.owned_chunks(),
            _ => 0,
        };
        self.charge(charged, chunks);
        self.gc.allocated_objects = self.gc.allocated_objects.saturating_add(1);
        let mark = if self.gc.phase == GcPhase::Idle {
            0
        } else {
            self.gc.cycle
        };
        let queued = self.gc.phase == GcPhase::Mark && payload.has_edges();
        let evaluation = self
            .reactive_capture
            .and_then(|output| {
                self.host_payload(output, DerivedSlot::Evaluation as u32)
                    .ok()
            })
            .and_then(Value::as_int)
            .unwrap_or(0) as u64;
        let extras = if weak.is_some() || evaluation != 0 {
            Some(Box::new(ObjectExtras {
                evaluation,
                weak,
                ..ObjectExtras::default()
            }))
        } else {
            None
        };
        let key = self.objects.insert(Object {
            payload,
            extras,
            mark,
            content_version: 0,
            structure_version: 0,
            charged,
            scan: 0,
            kind,
            host_model_value: false,
            model: false,
            readonly_collection: false,
            reactive_scanned: false,
            derived: false,
            derived_dirty: false,
            metadata_scanned: false,
            queued,
            dying: false,
            class_members: false,
            watched: false,
        });
        self.allocations.push_back(key);
        if kind == ObjectKind::WeakRef {
            self.weak_refs.push_back(key);
        }
        if queued {
            self.gray.push_back(key);
        }
        Value::object(self.id, key.data().as_ffi())
    }
    fn allocate_values<const N: usize>(
        &mut self,
        kind: ObjectKind,
        parts: [&[Value]; N],
    ) -> Result<Value, HeapError> {
        let count = parts.iter().map(|part| part.len() as u64).sum::<u64>();
        let limit = u64::from(self.limits.max_mutation_values);
        if count > limit {
            return Err(HeapError::OperationLimit {
                requested: count,
                limit,
            });
        }
        for &value in parts.into_iter().flatten() {
            self.validate_value(value)?;
        }
        self.ensure_object_slot()?;
        let bytes = Values::allocation_bytes(count);
        self.ensure_bytes(bytes)?;
        if self.gc.phase == GcPhase::Mark {
            for &value in parts.into_iter().flatten() {
                self.shade(value);
            }
        }
        let mut values = Values::with_capacity(count as usize);
        for part in parts {
            values.extend_from_slice(part);
        }
        let value = self.allocate(kind, Payload::Values(values), None, bytes);
        if kind == ObjectKind::Class {
            for part in parts {
                for &v in part {
                    if v.tag() == crate::ValueTag::Object
                        && let Ok(vk) = self.key(v)
                        && let Some(vobj) = self.objects.get_mut(vk)
                        && vobj.kind == ObjectKind::Array
                    {
                        vobj.class_members = true;
                    }
                }
            }
        }
        Ok(value)
    }
    pub fn alloc_array(&mut self, values: &[Value]) -> Result<Value, HeapError> {
        self.allocate_values(ObjectKind::Array, [values])
    }
    /// Freeze a private, unpublished array builder without copying its edges.
    pub fn seal_tuple(&mut self, builder: Value) -> Result<(), HeapError> {
        let key = self.key(builder)?;
        if self.object(key)?.kind != ObjectKind::Array || self.array_item(builder)?.is_some() {
            return Err(HeapError::WrongKind);
        }
        self.objects.get_mut(key).unwrap().kind = ObjectKind::Tuple;
        self.changes.invalidate();
        Ok(())
    }
    pub fn alloc_tuple(&mut self, values: &[Value]) -> Result<Value, HeapError> {
        self.allocate_values(ObjectKind::Tuple, [values])
    }
    /// Storage schema only: fields are strong edges, without language/native execution.
    pub fn alloc_record(&mut self, kind: ObjectKind, fields: &[Value]) -> Result<Value, HeapError> {
        if !kind.record() {
            return Err(HeapError::WrongKind);
        }
        self.allocate_values(kind, [fields])
    }
    /// A stable host identity with script-visible properties and private strong edges.
    pub fn alloc_host(
        &mut self,
        fields: Value,
        payload: &[Value],
        validator: Option<&'static HostPropertyValidator>,
    ) -> Result<Value, HeapError> {
        self.host_record(fields, payload, false, validator)
    }
    /// An immutable host data value, shared by identity when copying model defaults.
    /// The host must supply immutable field/payload graphs and retain that contract;
    /// scripts cannot write its properties. Resources and ordinary hosts use alloc_host.
    pub fn alloc_immutable_host(
        &mut self,
        fields: Value,
        payload: &[Value],
    ) -> Result<Value, HeapError> {
        let host = self.host_record(fields, payload, false, Some(&IMMUTABLE_HOST))?;
        let key = self.key(host)?;
        self.objects.get_mut(key).unwrap().host_model_value = true;
        Ok(host)
    }
    pub(crate) fn is_immutable_host(&self, host: Value) -> Result<bool, HeapError> {
        self.host_fields(host)?;
        Ok(self.object(self.key(host)?)?.host_model_value)
    }
    /// Declare that this host value participates in trailing children composition.
    pub fn alloc_composable_host(
        &mut self,
        fields: Value,
        payload: &[Value],
        validator: Option<&'static HostPropertyValidator>,
    ) -> Result<Value, HeapError> {
        self.host_record(fields, payload, true, validator)
    }
    fn host_record(
        &mut self,
        fields: Value,
        payload: &[Value],
        composable: bool,
        validator: Option<&'static HostPropertyValidator>,
    ) -> Result<Value, HeapError> {
        self.dict_len(fields)?;
        let header = [
            fields,
            Value::int(i64::from(composable)),
            Value::NULL,
            Value::NULL,
        ];
        let host = self.allocate_values(ObjectKind::Host, [&header, payload])?;
        if let Some(validator) = validator {
            let key = self.key(host)?;
            self.objects
                .get_mut(key)
                .unwrap()
                .extras_mut()
                .host_validator = Some(validator);
        }
        Ok(host)
    }
    pub fn host_fields(&self, host: Value) -> Result<Value, HeapError> {
        self.read_object(host)?.host_fields()
    }
    pub(crate) fn host_await(&self, host: Value) -> Result<crate::bytecode::NativeId, HeapError> {
        self.host_fields(host)?;
        self.object(self.key(host)?)?
            .host_await()
            .ok_or(HeapError::WrongKind)
    }
    pub(crate) fn host_call(&self, host: Value) -> Result<crate::bytecode::FunctionId, HeapError> {
        self.read_object(host)?.host_call()
    }
    pub(crate) fn set_host_call(
        &mut self,
        host: Value,
        function: crate::bytecode::FunctionId,
    ) -> Result<(), HeapError> {
        self.host_fields(host)?;
        let key = self.key(host)?;
        self.objects.get_mut(key).unwrap().extras_mut().host_call = Some(function);
        Ok(())
    }
    pub(crate) fn set_host_await(
        &mut self,
        host: Value,
        native: crate::bytecode::NativeId,
    ) -> Result<(), HeapError> {
        self.host_fields(host)?;
        let key = self.key(host)?;
        self.objects.get_mut(key).unwrap().extras_mut().host_await = Some(native);
        Ok(())
    }
    pub fn host_payload_len(&self, host: Value) -> Result<u32, HeapError> {
        self.read_object(host)?.host_payload_len()
    }
    pub fn host_payload(&self, host: Value, index: u32) -> Result<Value, HeapError> {
        self.read_object(host)?.host_payload(index)
    }
    pub fn set_host_payload(
        &mut self,
        host: Value,
        index: u32,
        value: Value,
    ) -> Result<(), HeapError> {
        let object = self.read_object(host)?;
        object.host_fields()?;
        if index >= object.host_payload_len()? {
            return Err(HeapError::OutOfBounds);
        }
        // Private continuation/scheduling state is a traced edge, not an
        // observable property write. Public host fields live in their own dictionary.
        self.barrier(value)?;
        let key = self.key(host)?;
        let object = self.objects.get_mut(key).unwrap();
        let Payload::Values(values) = &mut object.payload else {
            unreachable!("validated host storage")
        };
        values.set(index + 4, value);
        self.changes.record_content_write(key, object);
        Ok(())
    }
    pub(crate) fn validate_host_property(
        &self,
        host: Value,
        index: u32,
        value: Value,
    ) -> Result<(), HeapError> {
        let receiver = self.read_object(host)?;
        receiver.property_fields(host)?;
        if receiver.kind() == ObjectKind::Cell {
            if index != 0 {
                return Err(HeapError::OutOfBounds);
            }
            let contract = self.cell_info(host)?.contract;
            let accepted = if let (Some(ty), Some(code)) = (contract.type_id, &self.code) {
                code.checks.accepts(code.package(), self, ty, value)?
            } else {
                self.accepts_builtin(contract.ty, value)?
            };
            return if accepted {
                Ok(())
            } else {
                Err(HeapError::TypeMismatch)
            };
        }
        if receiver.kind() == ObjectKind::Instance {
            let contract = self.instance_field_contract(host, index)?;
            let accepted = if let (Some(ty), Some(code)) = (contract.type_id, &self.code) {
                code.checks.accepts(code.package(), self, ty, value)?
            } else {
                self.accepts_builtin(contract.ty, value)?
            };
            return if accepted {
                Ok(())
            } else {
                Err(HeapError::TypeMismatch)
            };
        }
        if let Some(validate) = receiver.object.host_validator() {
            validate.validate(&PropertyRead::current(self), host, index, value)?;
        }
        Ok(())
    }
    pub fn is_composable_host(&self, host: Value) -> Result<bool, HeapError> {
        if host.tag() != crate::value::ValueTag::Object {
            return Ok(false);
        }
        let host = self.read_object(host)?;
        if host.kind() != ObjectKind::Host {
            return Ok(false);
        }
        host.host_fields()?;
        Ok(host.field(1)?.as_int().is_some_and(|flags| flags & 1 != 0))
    }
    pub fn retire_host(&mut self, host: Value) -> Result<(), HeapError> {
        let key = self.key(host)?;
        let slots = self.host_payload_len(host)? + 4;
        self.disconnect_reactive_source(host)?;
        self.disconnect_host_properties(host)?;
        let object = self.objects.get_mut(key).unwrap();
        let Payload::Values(values) = &mut object.payload else {
            unreachable!("validated host storage");
        };
        // Release the traced edges together. Slot 1 retains the host's flags.
        for index in 0..slots {
            if index != 1 {
                values.set(index, Value::NULL);
            }
        }
        self.changes.record_content_write(key, object);
        self.host_retirement_revision = self.host_retirement_revision.wrapping_add(1);
        self.invalidate_reactive(host, None)
    }

    /// Version of explicit host retirement, including hosts owned by other hosts.
    /// Creation, ordinary property writes and GC do not advance this version.
    pub fn host_retirement_revision(&self) -> u64 {
        self.host_retirement_revision
    }

    /// Revision of writes recorded by per-field host write tracking.
    /// Samples published by host services do not record script writes.
    pub fn host_write_revision(&self) -> u64 {
        self.host_write_revision
    }

    /// Revision of binding connections and disconnections. Consumers that
    /// resolve property aliases can reuse them until this value changes.
    pub fn binding_revision(&self) -> u64 {
        self.binding_revision
    }

    fn host_write_count(&self, host: Value) -> Result<u32, HeapError> {
        let receiver = self.read_object(host)?;
        let fields = receiver.property_fields(host)?;
        match receiver.kind() {
            ObjectKind::Cell => Ok(1),
            ObjectKind::Dict => Ok(receiver.len()),
            _ => self.dict_len(fields),
        }
    }

    /// Opt into per-field script write tracking. Storage is a traced, budgeted
    /// array; a host's own dict_store updates do not count as script writes.
    pub fn track_host_writes(&mut self, host: Value) -> Result<(), HeapError> {
        let count = self.host_write_count(host)?;
        let mut versions = self.property_versions(host)?;
        if versions.same_bits(Value::NULL) {
            versions = self.alloc_array(&[])?;
            self.set_property_versions(host, versions)?;
        }
        while self.sequence_len(versions)? < count {
            self.property_traversal_work
                .set(self.property_traversal_work.get() + 4);
            self.array_push(versions, Value::int(0))?;
        }
        Ok(())
    }
    pub fn host_write_version(&self, host: Value, field: u32) -> Result<u64, HeapError> {
        self.property_fields(host)?;
        let position = self.model_position(PropertyId { host, field })?;
        Ok(self
            .sequence_get(self.property_versions(host)?, position)?
            .as_int()
            .ok_or(HeapError::WrongKind)? as u64)
    }
    pub(crate) fn record_host_write(&mut self, host: Value, field: u32) -> Result<(), HeapError> {
        let versions = self.property_versions(host)?;
        if !versions.same_bits(Value::NULL) {
            let position = self.model_position(PropertyId { host, field })?;
            while self.sequence_len(versions)? <= position {
                self.array_push(versions, Value::int(0))?;
            }
            let version = self.sequence_get(versions, position)?.as_int().unwrap();
            self.set_field(versions, position, Value::int(version.wrapping_add(1)))?;
            self.host_write_revision = self.host_write_revision.wrapping_add(1);
        }
        Ok(())
    }
    fn allocate_bytes(&mut self, kind: ObjectKind, input: &[u8]) -> Result<Value, HeapError> {
        u32::try_from(input.len()).map_err(|_| HeapError::OutOfBounds)?;
        self.ensure_object_slot()?;
        let mut bytes = Bytes::default();
        let charge = bytes.growth(input.len());
        if charge != 0 {
            self.ensure_bytes(charge)?;
            bytes.grow(charge)?;
        }
        bytes.append(input);
        Ok(self.allocate(kind, Payload::Bytes(bytes), None, charge))
    }
    pub fn alloc_string(&mut self, value: &str) -> Result<Value, HeapError> {
        self.allocate_bytes(ObjectKind::String, value.as_bytes())
    }
    pub(crate) fn alloc_constant_bytes(
        &mut self,
        kind: ObjectKind,
        code: std::rc::Rc<crate::fault::CodeLease>,
        id: crate::bytecode::ConstId,
    ) -> Result<Value, HeapError> {
        self.ensure_object_slot()?;
        Ok(self.allocate(kind, Payload::Bytes(Bytes::constant(code, id)), None, 0))
    }
    pub fn alloc_bytes(&mut self, value: &[u8]) -> Result<Value, HeapError> {
        self.allocate_bytes(ObjectKind::Bytes, value)
    }
    pub fn alloc_text_buffer(&mut self, value: &str) -> Result<Value, HeapError> {
        self.allocate_bytes(ObjectKind::TextBuffer, value.as_bytes())
    }
    pub fn alloc_byte_buffer(&mut self, value: &[u8]) -> Result<Value, HeapError> {
        self.allocate_bytes(ObjectKind::ByteBuffer, value)
    }
    // Only the executor owns this unpublished buffer, copied from valid strings.
    /// Freeze a private byte builder after the caller has validated UTF-8.
    pub fn seal_string(&mut self, builder: Value) -> Result<(), HeapError> {
        let key = self.key(builder)?;
        if self.object(key)?.kind != ObjectKind::ByteBuffer {
            return Err(HeapError::WrongKind);
        }
        self.objects.get_mut(key).unwrap().kind = ObjectKind::String;
        self.changes.invalidate();
        Ok(())
    }
    /// Freeze an unpublished byte builder without copying its payload.
    pub fn seal_bytes(&mut self, builder: Value) -> Result<(), HeapError> {
        let key = self.key(builder)?;
        if self.object(key)?.kind != ObjectKind::ByteBuffer {
            return Err(HeapError::WrongKind);
        }
        self.objects.get_mut(key).unwrap().kind = ObjectKind::Bytes;
        self.changes.invalidate();
        Ok(())
    }
    pub fn info(&self, value: Value) -> Result<ObjectInfo, HeapError> {
        Ok(self.read_object(value)?.info())
    }
    pub fn get_field(&self, value: Value, position: u32) -> Result<Value, HeapError> {
        self.read_object(value)?.field(position)
    }
    fn editable_values(&self, key: HeapKey) -> Result<&Object, HeapError> {
        let obj = self.object(key)?;
        if !obj.kind.values()
            || matches!(obj.payload, Payload::Dict(_))
            || matches!(
                obj.kind,
                ObjectKind::Tuple
                    | ObjectKind::Dependencies
                    | ObjectKind::Closure
                    | ObjectKind::BoundBuiltin
                    | ObjectKind::BoundNative
                    | ObjectKind::BoundScript
                    | ObjectKind::Super
                    | ObjectKind::PropertyRef
            )
        {
            return Err(HeapError::WrongKind);
        }
        Ok(obj)
    }
    /// Cell/array/record slot overwrite. Tuple storage never exposes a write.
    pub fn set_field(
        &mut self,
        target: Value,
        position: u32,
        value: Value,
    ) -> Result<(), HeapError> {
        let key = self.key(target)?;
        if self.object(key)?.kind == ObjectKind::Cell {
            if position != 0 {
                return Err(HeapError::OutOfBounds);
            }
            return self.cell_write(target, value);
        }
        let obj = self.editable_values(key)?;
        if position >= obj.payload.len() {
            return Err(HeapError::OutOfBounds);
        }
        if let Payload::Values(values) = &obj.payload {
            self.check_array_items(values.array_item(), std::slice::from_ref(&value))?;
        }
        self.adopt_model_value(target, value)?;
        self.barrier(value)?;
        let obj = self.objects.get_mut(key).unwrap();
        let is_class = obj.kind == ObjectKind::Class;
        let is_class_members = obj.class_members;
        match &mut obj.payload {
            Payload::Values(values) => values.set(position, value),
            Payload::Cell(_) => unreachable!(),
            _ => unreachable!(),
        }
        self.changes.record_content_write(key, obj);
        if is_class {
            if value.tag() == crate::ValueTag::Object
                && let Ok(vk) = self.key(value)
                && let Some(vobj) = self.objects.get_mut(vk)
                && vobj.kind == ObjectKind::Array
            {
                vobj.class_members = true;
            }
            self.class_layout_version = self.class_layout_version.wrapping_add(1);
        } else if is_class_members {
            self.class_layout_version = self.class_layout_version.wrapping_add(1);
        }
        self.invalidate_reactive(target, None)?;
        Ok(())
    }
    pub fn array_push(&mut self, target: Value, value: Value) -> Result<(), HeapError> {
        self.push_array_value::<true>(target, value)
    }
    fn push_array_value<const CHECK_CONTRACT: bool>(
        &mut self,
        target: Value,
        value: Value,
    ) -> Result<(), HeapError> {
        let key = self.key(target)?;
        let obj = self.object(key)?;
        if obj.kind != ObjectKind::Array {
            return Err(HeapError::WrongKind);
        }
        let Payload::Values(values) = &obj.payload else {
            unreachable!()
        };
        values.len.checked_add(1).ok_or(HeapError::OutOfBounds)?;
        if CHECK_CONTRACT {
            self.check_array_items(values.array_item(), std::slice::from_ref(&value))?;
        }
        let extra = values.growth(1);
        self.adopt_model_value_reserving(target, value, extra)?;
        self.barrier(value)?;
        self.grow_payload(key, extra)?;
        let obj = self.objects.get_mut(key).unwrap();
        if let Payload::Values(values) = &mut obj.payload {
            values.push(value);
        }
        self.changes.record_content_write(key, obj);
        obj.structure_version = obj.structure_version.wrapping_add(1);
        self.invalidate_reactive(target, None)?;
        Ok(())
    }
    /// Packed arguments use alternating name/value entries. Validate shape at
    /// every use: bytecode verification does not prove a private ArgsNew origin.
    pub(crate) fn packed_array_len(&self, target: Value) -> Result<u32, HeapError> {
        let obj = self.object(self.key(target)?)?;
        if !matches!(&obj.payload, Payload::Values(values) if obj.kind == ObjectKind::Array && values.array_item().is_none())
        {
            return Err(HeapError::WrongKind);
        }
        let len = obj.payload.len();
        if len % 2 != 0 {
            return Err(HeapError::TypeMismatch);
        }
        Ok(len)
    }
    /// Publish a complete pair or leave the array untouched. Shape, arithmetic,
    /// allocation and both values are checked before any payload mutation.
    pub(crate) fn packed_pair_push(
        &mut self,
        target: Value,
        name: Value,
        value: Value,
    ) -> Result<(), HeapError> {
        let len = self.packed_array_len(target)?;
        len.checked_add(2).ok_or(HeapError::OutOfBounds)?;
        let key = self.key(target)?;
        let Payload::Values(values) = &self.object(key)?.payload else {
            unreachable!()
        };
        let extra = values.growth(2);
        self.barrier(name)?;
        self.barrier(value)?;
        self.grow_payload(key, extra)?;
        let obj = self.objects.get_mut(key).unwrap();
        let Payload::Values(values) = &mut obj.payload else {
            unreachable!()
        };
        values.push(name);
        values.push(value);
        self.changes.record_content_write(key, obj);
        obj.structure_version = obj.structure_version.wrapping_add(1);
        Ok(())
    }
    pub fn array_pop(&mut self, target: Value) -> Result<Option<Value>, HeapError> {
        let key = self.key(target)?;
        let obj = self.object(key)?;
        if obj.kind != ObjectKind::Array {
            return Err(HeapError::WrongKind);
        }
        let value = obj
            .payload
            .len()
            .checked_sub(1)
            .and_then(|n| obj.payload.edge(n));
        // A removed edge returned to the caller is conservatively shaded during marking.
        if let Some(v) = value {
            self.barrier(v)?;
        }
        let obj = self.objects.get_mut(key).unwrap();
        let Payload::Values(values) = &mut obj.payload else {
            unreachable!()
        };
        let Some((value, freed)) = values.pop() else {
            return Ok(None);
        };
        obj.charged -= freed;
        self.changes.record_content_write(key, obj);
        obj.structure_version = obj.structure_version.wrapping_add(1);
        self.charge_delta(freed, 0)?;
        self.invalidate_reactive(target, None)?;
        Ok(Some(value))
    }
    pub fn array_swap(&mut self, target: Value, a: u32, b: u32) -> Result<(), HeapError> {
        let key = self.key(target)?;
        if self.object(key)?.kind != ObjectKind::Array {
            return Err(HeapError::WrongKind);
        }
        let left = self.get_field(target, a)?;
        let right = self.get_field(target, b)?;
        // Shade both before moving an unscanned edge behind the persistent cursor.
        self.barrier(left)?;
        self.barrier(right)?;
        let obj = self.objects.get_mut(key).unwrap();
        if let Payload::Values(values) = &mut obj.payload {
            values.set(a, right);
            values.set(b, left);
        }
        self.changes.record_content_write(key, obj);
        obj.structure_version = obj.structure_version.wrapping_add(1);
        self.invalidate_reactive(target, None)?;
        Ok(())
    }
    pub(crate) fn append_buffer(
        &mut self,
        target: Value,
        input: &[u8],
        kind: ObjectKind,
    ) -> Result<(), HeapError> {
        self.input_bytes(input)?;
        let key = self.key(target)?;
        let obj = self.object(key)?;
        if obj.kind != kind {
            return Err(HeapError::WrongKind);
        }
        let Payload::Bytes(bytes) = &obj.payload else {
            unreachable!()
        };
        u32::try_from(input.len())
            .ok()
            .and_then(|n| bytes.len.checked_add(n))
            .ok_or(HeapError::OutOfBounds)?;
        self.grow_payload(key, bytes.growth(input.len()))?;
        let obj = self.objects.get_mut(key).unwrap();
        if let Payload::Bytes(bytes) = &mut obj.payload {
            bytes.append(input);
        }
        if !input.is_empty() {
            self.changes.record_content_write(key, obj);
        }
        self.invalidate_reactive(target, None)?;
        Ok(())
    }
    pub fn text_append(&mut self, target: Value, input: &str) -> Result<(), HeapError> {
        self.append_buffer(target, input.as_bytes(), ObjectKind::TextBuffer)
    }
    pub fn bytes_append(&mut self, target: Value, input: &[u8]) -> Result<(), HeapError> {
        self.append_buffer(target, input, ObjectKind::ByteBuffer)
    }
    /// Copy bytes into a caller-owned read buffer.
    pub fn read_bytes(
        &self,
        target: Value,
        offset: u32,
        output: &mut [u8],
    ) -> Result<usize, HeapError> {
        self.input_bytes(output)?;
        let obj = self.object(self.key(target)?)?;
        let Payload::Bytes(bytes) = &obj.payload else {
            return Err(HeapError::WrongKind);
        };
        if offset > bytes.len {
            return Err(HeapError::OutOfBounds);
        }
        Ok(bytes.read(offset, output))
    }
    /// A bounded immutable chunk borrowed only for the current executor step.
    pub fn byte_segment(&self, target: Value, offset: u32) -> Result<&[u8], HeapError> {
        let obj = self.object(self.key(target)?)?;
        let Payload::Bytes(bytes) = &obj.payload else {
            return Err(HeapError::WrongKind);
        };
        if offset > bytes.len {
            return Err(HeapError::OutOfBounds);
        }
        let segment = bytes.segment(offset);
        Ok(&segment[..segment.len().min(self.limits.max_mutation_bytes as usize)])
    }
    pub fn handle(&self, value: Value) -> Result<HeapHandle, HeapError> {
        let key = self.key(value)?;
        self.object(key)?;
        Ok(self.scoped_handle(key))
    }
    // History also reports retired identities. Validate liveness when a live
    // object is needed, never while translating a recorded full slot key.
    fn scoped_handle(&self, key: HeapKey) -> HeapHandle {
        HeapHandle {
            heap: self.id,
            epoch: self.epoch,
            key: key.data().as_ffi(),
            _thread: PhantomData,
        }
    }
    pub fn import_handle(&self, handle: HeapHandle) -> Result<Value, HeapError> {
        self.scope(handle)?;
        let value = Value::object(self.id, handle.key);
        self.validate_value(value)?;
        Ok(value)
    }
    fn scope(&self, handle: HeapHandle) -> Result<(), HeapError> {
        if handle.heap != self.id {
            return Err(HeapError::WrongHeap);
        }
        if handle.epoch != self.epoch {
            return Err(HeapError::WrongEpoch);
        }
        Ok(())
    }
    pub fn downgrade(&self, value: Value) -> Result<WeakHandle, HeapError> {
        if !self.object(self.key(value)?)?.kind.weak_target() {
            return Err(HeapError::WrongKind);
        }
        Ok(WeakHandle(self.handle(value)?))
    }
    pub fn upgrade(&mut self, weak: WeakHandle) -> Result<Option<Value>, HeapError> {
        self.scope(weak.0)?;
        let Some(key) = heap_key(weak.0.key) else {
            return Ok(None);
        };
        let Some(obj) = self.objects.get(key).filter(|o| !o.dying) else {
            return Ok(None);
        };
        if self.gc.cutoff() && obj.mark != self.gc.cycle {
            return Ok(None);
        }
        let value = Value::object(self.id, weak.0.key);
        self.shade(value);
        Ok(Some(value))
    }
    pub fn alloc_weakref(&mut self, target: Value) -> Result<Value, HeapError> {
        let weak = self.downgrade(target)?;
        self.ensure_object_slot()?;
        self.ensure_weak_slot()?;
        Ok(self.allocate(ObjectKind::WeakRef, Payload::Empty, Some(weak.0), 0))
    }
    pub fn upgrade_weakref(&mut self, reference: Value) -> Result<Option<Value>, HeapError> {
        let obj = self.object(self.key(reference)?)?;
        if obj.kind != ObjectKind::WeakRef {
            return Err(HeapError::WrongKind);
        }
        let weak = obj.weak();
        match weak {
            Some(h) => self.upgrade(WeakHandle(h)),
            None => Ok(None),
        }
    }
    /// Inspect an internal weak subscription without retaining its target in
    /// the current GC cycle. The value must stay within a transaction that
    /// cannot run collection; use `upgrade_weakref` when it needs to escape.
    pub fn peek_weakref(&self, reference: Value) -> Result<Option<Value>, HeapError> {
        let reference = self.object(self.key(reference)?)?;
        if reference.kind != ObjectKind::WeakRef {
            return Err(HeapError::WrongKind);
        }
        let Some(handle) = reference.weak() else {
            return Ok(None);
        };
        let Some(object) = heap_key(handle.key).and_then(|key| self.objects.get(key)) else {
            return Ok(None);
        };
        if object.dying || (self.gc.cutoff() && object.mark != self.gc.cycle) {
            return Ok(None);
        }
        Ok(Some(Value::object(self.id, handle.key)))
    }
    pub(crate) fn weak_confirmed(&self, handle: HeapHandle) -> bool {
        heap_key(handle.key)
            .and_then(|k| self.objects.get(k))
            .is_some_and(|o| !o.dying && o.mark == self.gc.cycle)
    }
}

impl Drop for Heap {
    fn drop(&mut self) {
        self.usage
            .0
            .provider_state
            .set(crate::root_ranges::RootProviderState::Detached);
        self.usage.0.heap_alive.set(false);
        self.objects.drop_storage();
        self.roots.drop_storage();
        self.ranges.drop_storage();
        drop(std::mem::take(&mut self.root_index));
        drop(std::mem::take(&mut self.range_index));
        drop(std::mem::take(&mut self.range_occupied));
        drop(std::mem::take(&mut self.allocations));
        drop(std::mem::take(&mut self.gray));
        drop(std::mem::take(&mut self.release));
        drop(std::mem::take(&mut self.property_work));
        drop(std::mem::take(&mut self.property_batch));
        drop(std::mem::take(&mut self.property_batch_index));
        drop(std::mem::take(&mut self.property_bindings));
        drop(std::mem::take(&mut self.derived_disconnect_work));
        drop(std::mem::take(&mut self.model_work));
        self.reactive_head = None;
        self.reactive_tail = None;
        // The Rc book itself remains physically live while an observer/pool owns it.
        self.usage
            .refund(self.reserved - BOOK_BYTES + self.payload_bytes);
    }
}

#[cfg(test)]
mod tests;
