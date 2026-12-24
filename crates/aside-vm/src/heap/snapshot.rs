use super::*;
use crate::snapshot::{
    Record, RecordKind, SnapshotError, SnapshotMap, SnapshotRegistry, VmSnapshot,
};
use crate::{BYTE_CHUNK_LEN, FrameSlots, RootRangeToken, VALUE_CHUNK_LEN};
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
    derived_dirty: bool,
    evaluation: u64,
    property_generation: u64,
    weak: Option<HeapHandle>,
    content_version: u64,
    structure_version: u64,
}
#[derive(Serialize, Deserialize)]
enum Layout {
    Cell(crate::CellContract, bool),
    Fault(crate::fault::FaultData),
    Values,
    Dependencies,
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
    range: usize,
    range_offset: Option<u32>,
    objects: Vec<HeapKey>,
    seen: HashSet<HeapKey>,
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
        let mut capture = Self {
            root: 0,
            range: 0,
            range_offset: None,
            objects: Vec::new(),
            seen: HashSet::new(),
            object: 0,
            offset: None,
        };
        if let Some(output) = heap.reactive_capture {
            capture.trace(heap, output)?;
        }
        Ok(capture)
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
        if value.object_parts().is_some() {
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
        slots: &FrameSlots,
        registry: &SnapshotRegistry,
        out: &mut VmSnapshot,
    ) -> Result<bool, SnapshotError> {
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
        if self.range < heap.range_index.len() {
            let Some(key) = heap.range_index[self.range] else {
                self.range += 1;
                return Ok(false);
            };
            let range = RootRangeToken::new(heap, key);
            let descriptor = heap.range_descriptor(range)?;
            let raw = key.data().as_ffi();
            if let Some(offset) = self.range_offset {
                let end = offset
                    .saturating_add(crate::VALUE_CHUNK_LEN as u32)
                    .min(descriptor.len);
                let mut values = Vec::with_capacity((end - offset) as usize);
                for index in offset..end {
                    let value = match slots.read(crate::RangePosition { range, index }) {
                        Ok(value) => {
                            self.trace(heap, value)?;
                            Some(value)
                        }
                        Err(HeapError::UninitializedSlot) => None,
                        Err(error) => return Err(error.into()),
                    };
                    values.push(value);
                }
                out.push(Record::new(RecordKind::Slots, raw, offset, &values)?);
                if end == descriptor.len {
                    self.range += 1;
                    self.range_offset = None;
                } else {
                    self.range_offset = Some(end);
                }
            } else {
                out.push(Record::new(RecordKind::Range, raw, 0, &descriptor)?);
                if descriptor.len == 0 {
                    self.range += 1;
                } else {
                    self.range_offset = Some(0);
                }
            }
            return Ok(false);
        }
        let Some(&key) = self.objects.get(self.object) else {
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
            self.trace(heap, object.model_metadata())?;
            self.trace(heap, object.reactive_subscribers())?;
            let layout = match &object.payload {
                Payload::Cell(cell) => Layout::Cell(cell.contract, cell.value.is_some()),
                Payload::Fault(fault) => Layout::Fault(fault.data),
                Payload::Values(values) => values.array_item().map_or(Layout::Values, |item| {
                    heap.portable_item(item)
                        .map_or(Layout::TypedArray(item), |portable| {
                            Layout::PortableArray(portable.shape.clone())
                        })
                }),
                Payload::Dependencies(_) => Layout::Dependencies,
                Payload::Dict(_) => Layout::Dict,
                Payload::Bytes(bytes) => {
                    bytes.constant_id().map_or(Layout::Bytes, Layout::Constant)
                }
                Payload::Empty => Layout::Empty,
            };
            let validator = if object.host_model_value {
                None
            } else {
                object
                    .host_validator()
                    .map(|v| registry.identify(raw, v))
                    .transpose()?
            };
            let has_payload = object.payload.len() != 0 && !matches!(layout, Layout::Constant(_));
            out.push(Record::new(
                RecordKind::Object,
                raw,
                0,
                &ObjectMeta {
                    kind: object.kind,
                    len: object.payload.len(),
                    layout,
                    validator,
                    host_model_value: object.host_model_value,
                    host_await: object.host_await(),
                    host_call: object.host_call(),
                    observable_fields: object.observable_fields(),
                    observable_writable: object.observable_writable(),
                    property_owner: object.property_owner().map(|k| k.data().as_ffi()),
                    model: object.model,
                    readonly_collection: object.readonly_collection,
                    model_metadata: object.model_metadata(),
                    reactive_subscribers: object.reactive_subscribers(),
                    derived: object.derived,
                    derived_dirty: object.derived_dirty,
                    evaluation: object.evaluation(),
                    property_generation: object.property_generation(),
                    weak: object.weak(),
                    content_version: object.content_version,
                    structure_version: object.structure_version,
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
    pub(crate) fn snapshot_reactive_state(&self) -> (Option<Value>, u64) {
        (self.reactive_capture, self.evaluation)
    }

    pub(crate) fn restore_reactive_state(
        &mut self,
        output: Option<Value>,
        evaluation: u64,
    ) -> Result<(), SnapshotError> {
        if let Some(output) = output {
            let object = self.object(self.key(output)?)?;
            if !object.derived {
                return Err(SnapshotError::Invalid("reactive capture output".into()));
            }
        }
        self.reactive_capture = output;
        self.evaluation = evaluation;
        Ok(())
    }
}

pub(crate) fn allocate(
    heap: &mut Heap,
    slots: &mut FrameSlots,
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
                Layout::Values if meta.kind.values() => Payload::Values(Values::default()),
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
                    let mut values = Values::default();
                    values.set_array_item(item);
                    heap.has_typed_arrays = true;
                    Payload::Values(values)
                }
                Layout::PortableArray(shape) if meta.kind == ObjectKind::Array => {
                    let item = heap
                        .restore_array_shape(shape, None)
                        .map_err(|error| SnapshotError::Invalid(error.to_string()))?;
                    let mut values = Values::default();
                    values.set_array_item(item);
                    heap.has_typed_arrays = true;
                    Payload::Values(values)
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
            let charged = match &payload {
                Payload::Cell(_) => crate::cell::CELL_BYTES,
                Payload::Fault(_) => crate::fault::FAULT_NODE_BYTES,
                Payload::Dependencies(_) => crate::dependencies::BASE_BYTES,
                Payload::Dict(_) => size_of::<Dict>() as u64,
                _ => 0,
            };
            let capacity = match &payload {
                Payload::Values(_) | Payload::Dict(_) => Values::allocation_bytes(meta.len.into()),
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
                heap.objects
                    .get_mut(key)
                    .unwrap()
                    .extras_mut()
                    .host_validator = Some(validator);
            }
            map.objects.insert(record.key, value);
        }
        RecordKind::Range => {
            if map.ranges.contains_key(&record.key) {
                return Err(SnapshotError::Invalid("duplicate root range".into()));
            }
            let descriptor: RangeDescriptor = record.read()?;
            map.admit_len(descriptor.len)?;
            slots.reserve_task(heap, descriptor.len)?;
            let range = if descriptor.kind == RootKind::ModuleSet {
                slots.open_module_set(heap, descriptor.owner, descriptor.len)?
            } else {
                slots.open(heap, descriptor.owner, descriptor.kind, descriptor.len)?
            };
            map.ranges.insert(record.key, range);
        }
        _ => (),
    }
    Ok(())
}

pub(crate) fn connect(
    heap: &mut Heap,
    slots: &mut FrameSlots,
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
        RecordKind::Slots => {
            let range = *map
                .ranges
                .get(&record.key)
                .ok_or(HeapError::InvalidRootRange)?;
            let values: Vec<Option<Value>> = record.read()?;
            if values.is_empty()
                || values.len() > VALUE_CHUNK_LEN
                || record
                    .offset
                    .checked_add(values.len() as u32)
                    .is_none_or(|end| end > heap.range_descriptor(range).map_or(0, |d| d.len))
            {
                return Err(SnapshotError::Invalid("root slot block length".into()));
            }
            for (i, value) in values.into_iter().enumerate() {
                let index = record
                    .offset
                    .checked_add(u32::try_from(i).map_err(|_| SnapshotError::Limit)?)
                    .ok_or(SnapshotError::Limit)?;
                if let Some(value) = value {
                    slots.write(
                        heap,
                        crate::RangePosition { range, index },
                        map.value(value)?,
                    )?;
                }
            }
        }
        RecordKind::Object => {
            let meta: ObjectMeta = record.read()?;
            let value = *map
                .objects
                .get(&record.key)
                .ok_or(HeapError::InvalidHandle)?;
            let key = heap.key(value)?;
            let obj = heap.objects.get_mut(key).unwrap();
            obj.host_model_value = meta.host_model_value;
            obj.model = meta.model;
            obj.readonly_collection = meta.readonly_collection;
            obj.derived = meta.derived;
            obj.derived_dirty = false;
            obj.content_version = meta.content_version;
            obj.structure_version = meta.structure_version;
            let property_owner = meta
                .property_owner
                .and_then(|key| map.objects.get(&key))
                .and_then(|v| v.object_parts())
                .and_then(|(_, key)| heap_key(key));
            let model_metadata = map.value(meta.model_metadata)?;
            let reactive_subscribers = map.value(meta.reactive_subscribers)?;
            let weak = meta.weak.and_then(|h| map.handle(h).ok());
            let has_extras = meta.host_await.is_some()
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
                let extras = obj.extras_mut();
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
            if let Payload::Fault(fault) = &mut obj.payload
                && let crate::fault::FaultData::Cause {
                    kind: crate::CauseKind::ReplacedExit(crate::ReplacedExit::Throw(ref mut id)),
                    ..
                } = fault.data
            {
                id.0 = map.handle(id.0)?;
            }
            heap.evaluation = heap.evaluation.max(meta.evaluation);
            if meta.derived && meta.derived_dirty {
                heap.enqueue_derived(key);
            }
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
                    || bytes.len != record.offset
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
                    let index = match &heap.object(key)?.payload {
                        Payload::Values(v) if v.len == offset && v.growth(1) == 0 => 0,
                        Payload::Dict(d) if d.values.len == offset && d.values.growth(1) == 0 => 0,
                        Payload::Dependencies(d)
                            if d.values.len == offset && d.values.growth(1) == 0 =>
                        {
                            d.restore_index_bytes(value)?
                        }
                        Payload::Cell(cell) if offset == 0 && cell.value.is_none() => 0,
                        Payload::Fault(_) if offset < 3 => 0,
                        _ => return Err(SnapshotError::Invalid("value block offset".into())),
                    };
                    heap.charge_delta(0, index)?;
                    let obj = heap.objects.get_mut(key).unwrap();
                    match &mut obj.payload {
                        Payload::Values(v) => v.push(value),
                        Payload::Dict(d) => d.values.push(value),
                        Payload::Dependencies(d) => d.restore_push(value),
                        Payload::Cell(cell) => cell.value = Some(value),
                        Payload::Fault(fault) => fault.edges[offset as usize] = value,
                        _ => unreachable!(),
                    }
                    obj.charged += index;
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
    Ok(())
}
