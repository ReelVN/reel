use super::*;
use crate::snapshot::{Record, RecordKind, SnapshotError, SnapshotMap, SnapshotRegistry, VmSnapshot};
use crate::{BYTE_CHUNK_LEN, VALUE_CHUNK_LEN};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

#[cfg(test)]
pub(super) mod test_support;

#[derive(Serialize, Deserialize)]
struct ObjectMeta {
    kind: ObjectKind,
    len: u32,
    layout: Layout,
    validator: Option<(String, u32)>,
    host_model_value: bool,
    host_state: u64,
    host_await: Option<crate::bytecode::NativeId>,
    host_call: Option<crate::bytecode::FunctionId>,
    observable_fields: u32,
    observable_writable: u32,
    property_owner: Option<u64>,
    model: bool,
    readonly_collection: bool,
    model_metadata: Value,
    reactive_subscribers: Value,
    derived: bool,
    evaluation: u64,
    property_generation: u64,
    weak: Option<RootHandle>,
    content_version: u64,
    structure_version: u64,
}
#[derive(Serialize, Deserialize)]
enum Layout {
    BigInt(i64),
    Cell(crate::CellContract, bool),
    Fault(crate::fault::FaultData),
    Values,
    Instance {
        class: Value,
        state: crate::class::State,
        initializers: Value,
    },
    Dependencies,
    Batch {
        script: bool,
        publication: bool,
        committed: bool,
    },
    Dict,
    Bytes,
    Constant(crate::bytecode::ConstId),
    Empty,
    TypedArray(crate::bytecode::TypeId),
    PortableArray(super::portable_array::ArrayShape),
}
#[derive(Serialize, Deserialize)]
struct SavedRoot {
    owner: RootOwner,
    kind: RootKind,
    value: Value,
}

impl serde::Serialize for RootToken {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.key.data().as_ffi().serialize(s)
    }
}
impl<'de> serde::Deserialize<'de> for RootToken {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let key = u64::deserialize(d)?;
        if heap_key(key).is_none() {
            return Err(serde::de::Error::custom("invalid snapshot root"));
        }
        Ok(Self {
            heap: HeapId(0),
            epoch: SessionEpoch(0),
            key: slotmap::KeyData::from_ffi(key).into(),
            _thread: PhantomData,
        })
    }
}
impl SnapshotMap {
    // Each serialized slot or payload byte occupies at least one byte in the image.
    fn admit_len(&mut self, len: u32) -> Result<(), SnapshotError> {
        self.remaining_bytes = self
            .remaining_bytes
            .checked_sub(u64::from(len))
            .ok_or_else(|| SnapshotError::Invalid("length exceeds encoded data".into()))?;
        Ok(())
    }

    pub(crate) fn rebase_root(&self, root: RootToken) -> Result<RootToken, SnapshotError> {
        self.check(root.heap, Some(root.epoch))?;
        self.roots
            .get(&root.key.data().as_ffi())
            .copied()
            .ok_or_else(|| SnapshotError::Invalid("missing root".into()))
    }
}

/// A separate tracer avoids serializing unreachable allocations or GC bookkeeping.
pub(crate) struct GraphCapture {
    root: usize,
    capture: usize,
    pending: Option<ObjRef>,
    objects: Vec<ObjRef>,
    seen: HashSet<ObjRef>,
    object: usize,
    offset: Option<u32>,
}
impl GraphCapture {
    pub fn new(heap: &Heap) -> Result<Self, SnapshotError> {
        if heap.validating_properties {
            return Err(SnapshotError::Busy(
                "property proposal must finish before capture",
            ));
        }
        Ok(Self {
            root: 0,
            capture: 0,
            pending: heap.reactive_head,
            objects: Vec::new(),
            seen: HashSet::new(),
            object: 0,
            offset: None,
        })
    }
    pub(crate) fn trace_slice(
        &mut self,
        heap: &Heap,
        values: &[Value],
    ) -> Result<(), SnapshotError> {
        for &value in values {
            self.trace(heap, value)?;
        }
        Ok(())
    }

    fn trace(&mut self, heap: &Heap, value: Value) -> Result<(), SnapshotError> {
        if value.reference().is_some() {
            let key = heap.key(value)?;
            heap.object(key)?;
            if self.seen.insert(key) {
                self.objects.push(key);
            }
        }
        Ok(())
    }
    pub fn step(
        &mut self,
        heap: &Heap,
        registry: &SnapshotRegistry,
        out: &mut VmSnapshot,
    ) -> Result<bool, SnapshotError> {
        if let Some(active) = heap.captures.get(self.capture) {
            self.trace(heap, active.output)?;
            out.push(Record::new(
                RecordKind::Reactive,
                0,
                self.capture as u32,
                active,
            )?);
            self.capture += 1;
            return Ok(false);
        }
        if self.root < heap.root_index.len() {
            let key = heap.root_index[self.root];
            self.root += 1;
            if let Some(key) = key {
                let root = heap.roots.get(key).ok_or(HeapError::InvalidRoot)?;
                self.trace(heap, root.value)?;
                out.push(Record::new(
                    RecordKind::Root,
                    key.data().as_ffi(),
                    0,
                    &SavedRoot {
                        owner: root.owner,
                        kind: root.kind,
                        value: root.value,
                    },
                )?);
            }
            return Ok(false);
        }
        let Some(&key) = self.objects.get(self.object) else {
            // The queue is weak. Walk it only after tracing the entire live graph,
            // one node per snapshot step, preserving the original scheduling order.
            if let Some(key) = self.pending {
                let object = heap.objects.get(key).ok_or(HeapError::InvalidHandle)?;
                self.pending = object.extras(&heap.changes).derived_next;
                if self.seen.contains(&key) {
                    out.push(Record::new(
                        RecordKind::PendingDerived,
                        key.data().as_ffi(),
                        0,
                        &(),
                    )?);
                }
                return Ok(false);
            }
            return Ok(true);
        };
        let raw = key.data().as_ffi();
        let object = heap.object(key)?;
        if let Some(offset) = self.offset {
            let len = object.payload.len();
            let end = if let Payload::Bytes(bytes) = &object.payload {
                let data = bytes.segment(offset).to_vec();
                let end = offset + data.len() as u32;
                out.push(Record {
                    kind: RecordKind::Bytes,
                    key: raw,
                    offset,
                    data,
                });
                end
            } else {
                let end = offset
                    .saturating_add(crate::VALUE_CHUNK_LEN as u32)
                    .min(len);
                let mut values = Vec::with_capacity((end - offset) as usize);
                for index in offset..end {
                    let value = object.payload.edge(index).ok_or(HeapError::OutOfBounds)?;
                    self.trace(heap, value)?;
                    values.push(value);
                }
                out.push(Record::new(RecordKind::Values, raw, offset, &values)?);
                end
            };
            if end == len {
                self.object += 1;
                self.offset = None;
            } else {
                self.offset = Some(end);
            }
        } else {
            self.trace(heap, object.extras(&heap.changes).model_metadata)?;
            self.trace(heap, object.extras(&heap.changes).reactive_subscribers)?;
            let layout = match &object.payload {
                Payload::BigInt(n) => Layout::BigInt(*n),
                Payload::Cell(cell) => Layout::Cell(cell.contract, cell.value.is_some()),
                Payload::Fault(fault) => Layout::Fault(fault.data),
                Payload::Instance { shape, state, .. } => {
                    let initializers = object.extras(&heap.changes).initializers;
                    self.trace(heap, shape.class())?;
                    self.trace(heap, initializers)?;
                    Layout::Instance {
                        class: shape.class(),
                        state: *state,
                        initializers,
                    }
                }
                Payload::Values(..) => object.payload.array_item().map_or(Layout::Values, |item| {
                    heap.portable_item(item)
                        .map_or(Layout::TypedArray(item), |portable| {
                            Layout::PortableArray(portable.shape.clone())
                        })
                }),
                Payload::Dependencies(_) => Layout::Dependencies,
                Payload::Batch(batch) => {
                    let plan = batch.as_ref().expect("snapshot between host operations");
                    Layout::Batch {
                        script: plan.script,
                        publication: plan.publication,
                        committed: plan.committed(),
                    }
                }
                Payload::Dict(_) => Layout::Dict,
                Payload::Bytes(bytes) => {
                    bytes.constant_id().map_or(Layout::Bytes, Layout::Constant)
                }
                Payload::Empty => Layout::Empty,
            };
            let validator = if object.host_model_value() {
                None
            } else {
                object
                    .extras(&heap.changes)
                    .host_validator
                    .map(|v| registry.identify(raw, v))
                    .transpose()?
            };
            // A continuation restarts with the original rooted arguments. Never
            // persist derived work buffers, version proofs or heap-local indexes.
            let len = if matches!(layout, Layout::Batch { .. }) {
                0
            } else {
                object.payload.len()
            };
            let has_payload = len != 0 && !matches!(layout, Layout::Constant(_));
            out.push(Record::new(
                RecordKind::Object,
                raw,
                0,
                &ObjectMeta {
                    kind: object.kind,
                    len,
                    layout,
                    validator,
                    host_model_value: object.host_model_value(),
                    host_state: object.extras(&heap.changes).host_state,
                    host_await: object.extras(&heap.changes).host_await,
                    host_call: object.extras(&heap.changes).host_call,
                    observable_fields: object.extras(&heap.changes).observable_fields,
                    observable_writable: object.extras(&heap.changes).observable_writable,
                    property_owner: object
                        .extras(&heap.changes)
                        .property_owner
                        .map(|k| k.data().as_ffi()),
                    model: object.model(),
                    readonly_collection: object.readonly_collection(),
                    model_metadata: object.extras(&heap.changes).model_metadata,
                    reactive_subscribers: object.extras(&heap.changes).reactive_subscribers,
                    derived: object.derived(),
                    evaluation: object.extras(&heap.changes).evaluation,
                    property_generation: object.extras(&heap.changes).property_generation,
                    weak: object.extras(&heap.changes).weak,
                    content_version: object.versions(&heap.changes).0,
                    structure_version: object.versions(&heap.changes).1,
                },
            )?);
            if !has_payload {
                self.object += 1;
            } else {
                self.offset = Some(0);
            }
        }
        Ok(false)
    }
}

impl Heap {
    pub(crate) fn restore_capture(
        &mut self,
        record: &Record,
        tasks: usize,
        map: &SnapshotMap,
    ) -> Result<(), SnapshotError> {
        let mut active: Capture = record.read()?;
        active.output = map.value(active.output)?;
        if active.slot >= tasks
            || !self.is_derived(active.output)?
            || active.evaluation == 0
            || active.evaluation > self.evaluation
            || self
                .host_payload(active.output, DerivedSlot::Active as u32)?
                .as_int()
                != Some(self.captures.len() as i64)
        {
            return Err(SnapshotError::Invalid("reactive capture".into()));
        }
        self.push_capture(active)?;
        Ok(())
    }
}

pub(crate) fn allocate(
    heap: &mut Heap,
    map: &mut SnapshotMap,
    record: &Record,
    registry: &SnapshotRegistry,
) -> Result<(), SnapshotError> {
    match record.kind {
        RecordKind::Object => {
            if map.objects.contains_key(&record.key) {
                return Err(SnapshotError::Invalid("duplicate object identity".into()));
            }
            let meta: ObjectMeta = record.read()?;
            if !matches!(meta.layout, Layout::Constant(_)) {
                map.admit_len(meta.len)?;
            }
            heap.ensure_object_slot()?;
            if meta.kind == ObjectKind::WeakRef {
                heap.ensure_weak_slot()?;
            }
            let payload = match meta.layout {
                Layout::BigInt(n)
                    if meta.kind == ObjectKind::BigInt
                        && meta.len == 0
                        && Value::try_int(n).is_none() =>
                {
                    Payload::BigInt(n)
                }
                Layout::Cell(contract, _) if meta.kind == ObjectKind::Cell => {
                    heap.ensure_bytes(crate::cell::CELL_BYTES)?;
                    Payload::Cell(Box::new(crate::cell::CellState {
                        open: None,
                        value: None,
                        contract,
                    }))
                }
                Layout::Fault(data)
                    if matches!(
                        meta.kind,
                        ObjectKind::FaultEnvelope
                            | ObjectKind::FaultStack
                            | ObjectKind::FaultCause
                            | ObjectKind::CoreError
                    ) =>
                {
                    heap.ensure_bytes(crate::fault::FAULT_NODE_BYTES)?;
                    Payload::Fault(Box::new(crate::fault::FaultPayload {
                        data,
                        edges: [Value::NULL; 3],
                        code: heap
                            .code
                            .as_ref()
                            .ok_or_else(|| {
                                SnapshotError::Invalid("fault without code lease".into())
                            })?
                            .clone(),
                    }))
                }
                Layout::Instance { .. } if meta.kind == ObjectKind::Instance => {
                    Payload::values(Values::default())
                }
                Layout::Values
                    if meta.kind.values()
                        && !matches!(
                            meta.kind,
                            ObjectKind::Instance
                                | ObjectKind::Dict
                                | ObjectKind::Cell
                                | ObjectKind::Dependencies
                        ) =>
                {
                    Payload::values(Values::default())
                }
                Layout::TypedArray(item) if meta.kind == ObjectKind::Array => {
                    if heap
                        .code
                        .as_ref()
                        .is_none_or(|code| item.index() >= code.package().types.len())
                    {
                        return Err(SnapshotError::Invalid(
                            "array element type is outside the code package".into(),
                        ));
                    }
                    heap.has_typed_arrays = true;
                    Payload::Values(Values::default(), item)
                }
                Layout::PortableArray(shape) if meta.kind == ObjectKind::Array => {
                    let item = heap
                        .restore_array_shape(shape, None)
                        .map_err(|error| SnapshotError::Invalid(error.to_string()))?;
                    heap.has_typed_arrays = true;
                    Payload::Values(Values::default(), item)
                }
                Layout::Batch {
                    script,
                    publication,
                    committed,
                } if meta.kind == ObjectKind::PropertyBatch && meta.len == 0 => {
                    heap.ensure_bytes(size_of::<Batch>() as u64)?;
                    Payload::Batch(Some(Batch::new(script, publication, committed)))
                }
                Layout::Dependencies
                    if meta.kind == ObjectKind::Dependencies && meta.len.is_multiple_of(2) =>
                {
                    heap.ensure_bytes(crate::dependencies::BASE_BYTES)?;
                    Payload::Dependencies(crate::dependencies::Dependencies::new())
                }
                Layout::Dict if meta.kind == ObjectKind::Dict && meta.len.is_multiple_of(2) => {
                    heap.ensure_bytes(size_of::<Dict>() as u64)?;
                    Payload::Dict(Box::default())
                }
                Layout::Bytes
                    if matches!(
                        meta.kind,
                        ObjectKind::String
                            | ObjectKind::Bytes
                            | ObjectKind::TextBuffer
                            | ObjectKind::ByteBuffer
                    ) =>
                {
                    Payload::Bytes(Bytes::default())
                }
                Layout::Constant(id) => {
                    use crate::bytecode::Const;
                    let code = heap.code.as_ref().ok_or_else(|| {
                        SnapshotError::Invalid("constant without code lease".into())
                    })?;
                    match (meta.kind, code.package().constants.get(id.index())) {
                        (ObjectKind::String, Some(Const::Utf8(_) | Const::Text { .. }))
                        | (ObjectKind::Bytes, Some(Const::Bytes(_))) => (),
                        _ => return Err(SnapshotError::Invalid("constant kind/index".into())),
                    }
                    Payload::Bytes(Bytes::constant(code.clone(), id))
                }
                Layout::Empty if meta.kind == ObjectKind::WeakRef => Payload::Empty,
                _ => {
                    return Err(SnapshotError::Invalid(format!(
                        "object {} payload kind",
                        record.key
                    )));
                }
            };
            let validator = if meta.host_model_value {
                Some(&IMMUTABLE_HOST)
            } else {
                meta.validator
                    .as_ref()
                    .map(|(name, version)| registry.resolve(name, *version))
                    .transpose()?
            };
            let charged = payload.capacity_bytes();
            let capacity = match &payload {
                Payload::Values(_, _) | Payload::Dict(_) => {
                    Values::allocation_bytes(meta.len.into())
                }
                Payload::Dependencies(deps) => deps.values.growth(meta.len),
                Payload::Bytes(bytes) => bytes.growth(meta.len as usize),
                _ => 0,
            };
            let indexed = matches!(payload, Payload::Dict(_));
            let value = heap.allocate(meta.kind, payload, None, charged);
            let key = heap.key(value)?;
            heap.grow_payload(key, capacity)?;
            if indexed {
                heap.reserve_dict_index(key, meta.len / 2, 0)?;
            }
            if let Some(validator) = validator {
                heap.metadata_mut(key)?.host_validator = Some(validator);
            }
            map.objects.insert(record.key, value);
        }
        _ => (),
    }
    Ok(())
}

pub(crate) fn connect(
    heap: &mut Heap,
    map: &mut SnapshotMap,
    record: &Record,
) -> Result<(), SnapshotError> {
    match record.kind {
        RecordKind::Root => {
            if map.roots.contains_key(&record.key) {
                return Err(SnapshotError::Invalid("duplicate root".into()));
            }
            let root: SavedRoot = record.read()?;
            let token = heap.add_root(root.owner, root.kind, map.value(root.value)?)?;
            map.roots.insert(record.key, token);
        }
        RecordKind::Object => {
            let meta: ObjectMeta = record.read()?;
            let value = *map
                .objects
                .get(&record.key)
                .ok_or(HeapError::InvalidHandle)?;
            let key = heap.key(value)?;
            if !Object::inline_versions(meta.content_version, meta.structure_version) {
                heap.metadata_mut(key)?;
            }
            let obj = heap.objects.get_mut(key).unwrap();
            obj.set_host_model_value(meta.host_model_value);
            obj.set_model(meta.model);
            obj.set_readonly_collection(meta.readonly_collection);
            obj.set_derived(meta.derived);
            obj.set_derived_dirty(false);
            obj.set_versions(
                &mut heap.changes,
                meta.content_version,
                meta.structure_version,
            );
            let property_owner = meta
                .property_owner
                .and_then(|key| map.objects.get(&key))
                .and_then(|v| v.object_key())
                .and_then(heap_key);
            let model_metadata = map.value(meta.model_metadata)?;
            let reactive_subscribers = map.value(meta.reactive_subscribers)?;
            let weak = meta.weak.and_then(|h| map.handle(h).ok());
            let has_extras = meta.host_state != 0
                || meta.host_await.is_some()
                || meta.host_call.is_some()
                || meta.observable_fields != 0
                || meta.observable_writable != 0
                || property_owner.is_some()
                || !model_metadata.same_bits(Value::NULL)
                || !reactive_subscribers.same_bits(Value::NULL)
                || meta.evaluation != 0
                || meta.property_generation != 0
                || weak.is_some();
            if has_extras {
                let extras = heap.metadata_mut(key)?;
                extras.host_state = meta.host_state;
                extras.host_await = meta.host_await;
                extras.host_call = meta.host_call;
                extras.observable_fields = meta.observable_fields;
                extras.observable_writable = meta.observable_writable;
                extras.property_owner = property_owner;
                extras.model_metadata = model_metadata;
                extras.reactive_subscribers = reactive_subscribers;
                extras.evaluation = meta.evaluation;
                extras.property_generation = meta.property_generation;
                extras.weak = weak;
            }
            if let Payload::Fault(fault) = &mut heap.objects.get_mut(key).unwrap().payload
                && let crate::fault::FaultData::Cause {
                    kind: crate::CauseKind::ReplacedExit(crate::ReplacedExit::Throw(ref mut id)),
                    ..
                } = fault.data
            {
                id.0 = map.handle(id.0)?;
            }
            heap.evaluation = heap.evaluation.max(meta.evaluation);
        }
        RecordKind::PendingDerived => {
            let output = *map
                .objects
                .get(&record.key)
                .ok_or(HeapError::InvalidHandle)?;
            if !heap.is_derived(output)? || heap.derived_is_queued(output)? {
                return Err(SnapshotError::Invalid("invalid pending observer".into()));
            }
            heap.enqueue_derived(heap.key(output)?);
        }
        RecordKind::Values | RecordKind::Bytes => {
            let value = *map
                .objects
                .get(&record.key)
                .ok_or(HeapError::InvalidHandle)?;
            let key = heap.key(value)?;
            if record.kind == RecordKind::Bytes {
                let Payload::Bytes(bytes) = &heap.object(key)?.payload else {
                    return Err(HeapError::WrongKind.into());
                };
                if bytes.constant_id().is_some()
                    || bytes.len() != record.offset
                    || record.data.len() > BYTE_CHUNK_LEN
                    || bytes.growth(record.data.len()) != 0
                {
                    return Err(SnapshotError::Invalid("byte block offset/length".into()));
                }
                let obj = heap.objects.get_mut(key).unwrap();
                let Payload::Bytes(bytes) = &mut obj.payload else {
                    unreachable!()
                };
                bytes.append(&record.data);
            } else {
                let values: Vec<Value> = record.read()?;
                if values.len() > VALUE_CHUNK_LEN {
                    return Err(SnapshotError::Invalid("value block length".into()));
                }
                if let Payload::Dict(dict) = &mut heap.objects.get_mut(key).unwrap().payload {
                    if record.offset != dict.len() * 2
                        || !values.len().is_multiple_of(2)
                        || values.len() / 2 > dict.entries.capacity() - dict.entries.len()
                    {
                        return Err(SnapshotError::Invalid("dictionary block".into()));
                    }
                    for pair in values.chunks_exact(2) {
                        dict.entries
                            .push((map.value(pair[0])?, map.value(pair[1])?));
                    }
                    return Ok(());
                }
                if let Payload::Dependencies(d) = &heap.object(key)?.payload {
                    if record.offset != d.values.len()
                        || !values.len().is_multiple_of(2)
                        || d.values.growth(values.len() as u32) != 0
                    {
                        return Err(SnapshotError::Invalid("dependency block".into()));
                    }
                    let inputs = Value::object(key.data().as_ffi());
                    for pair in values.chunks_exact(2) {
                        let host = map.value(pair[0])?;
                        let selector = pair[1]
                            .as_int()
                            .filter(|n| (-1..i64::from(u32::MAX)).contains(n))
                            .ok_or(HeapError::OutOfBounds)?;
                        let field = (selector >= 0).then_some(selector as u32);
                        if host.object_key().is_none()
                            || !heap.capture_dependency(inputs, host, field)?
                        {
                            return Err(SnapshotError::Invalid(
                                "dependency source or duplicate".into(),
                            ));
                        }
                    }
                    return Ok(());
                }
                for (i, value) in values.into_iter().enumerate() {
                    let value = map.value(value)?;
                    let offset = record
                        .offset
                        .checked_add(i as u32)
                        .ok_or(SnapshotError::Limit)?;
                    let kind = heap.object(key)?.kind;
                    if kind == ObjectKind::Host && offset == 1 {
                        heap.validate_host_flags(value)?;
                    } else if kind == ObjectKind::Class {
                        heap.note_class_array(value);
                    }
                    match &mut heap.objects.get_mut(key).unwrap().payload {
                        Payload::Values(v, _) if v.len() == offset && v.growth(1) == 0 => {
                            v.push(value)
                        }
                        Payload::Cell(cell) if offset == 0 && cell.value.is_none() => {
                            cell.value = Some(value)
                        }
                        Payload::Fault(fault) if offset < 3 => fault.edges[offset as usize] = value,
                        _ => return Err(SnapshotError::Invalid("value block offset".into())),
                    }
                }
            }
        }
        _ => (),
    }
    Ok(())
}

pub(crate) fn validate(
    heap: &mut Heap,
    map: &SnapshotMap,
    record: &Record,
) -> Result<(), SnapshotError> {
    if !matches!(record.kind, RecordKind::Object | RecordKind::Values) {
        return Ok(());
    }
    let value = *map
        .objects
        .get(&record.key)
        .ok_or(HeapError::InvalidHandle)?;
    let key = heap.key(value)?;
    let obj = heap.object(key)?;
    if record.kind == RecordKind::Values {
        // All string keys are connected now. Index only the current block.
        if let Payload::Dict(dict) = &obj.payload
            && dict.index.capacity() != 0
        {
            let block: Vec<Value> = record.read()?;
            for (i, &old) in block.iter().enumerate() {
                let slot = record.offset + i as u32;
                if slot.is_multiple_of(2)
                    && let Some(hash) = heap.fast_key_hash(map.value(old)?)
                {
                    let Payload::Dict(dict) = &mut heap.objects.get_mut(key).unwrap().payload
                    else {
                        unreachable!()
                    };
                    dict.index
                        .insert_unique(hash, slot / 2, |_| unreachable!("reserved index"));
                }
            }
        }
        return Ok(());
    }
    let meta: ObjectMeta = record.read()?;
    if obj.payload.len() != meta.len || meta.observable_writable > meta.observable_fields {
        return Err(SnapshotError::Invalid(format!(
            "object {} length/schema",
            record.key
        )));
    }
    if let Layout::Instance {
        class,
        state,
        initializers,
    } = meta.layout
    {
        let class = map.value(class)?;
        let calls = map.value(initializers)?;
        let layout = heap.read_object(class)?;
        if layout.kind() != ObjectKind::Class
            || heap.sequence_len(layout.field(crate::class::ClassSlot::Fields as u32)?)? != meta.len
            || !calls.same_bits(Value::NULL)
                && (state != crate::class::State::Constructing
                    || heap.info(calls)?.kind != ObjectKind::Array)
        {
            return Err(SnapshotError::Invalid(
                "instance shape or initializer list".into(),
            ));
        }
        // All blocks were appended in order. Seal the same allocation only once.
        let shape = crate::class::ShapeId(heap.key(class)?);
        let payload = &mut heap.objects.get_mut(key).unwrap().payload;
        let Payload::Values(values, _) = payload else {
            return Err(HeapError::WrongKind.into());
        };
        *payload = Payload::Instance {
            shape,
            state,
            fields: std::mem::take(values).into_fields(),
        };
        if !calls.same_bits(Value::NULL) {
            heap.set_initializers(value, calls)?;
        }
    }
    Ok(())
}
