//! Code-independent values for system records. No VM handles cross the IO lane.
use super::{AdapterError, budget::MAX_TRANSFER_BYTES};
use aside_vm::{
    Heap, HeapReservation, InstanceField, ObjectKind, RootHandle, RootKind, RootOwner, RootToken,
    Value, ValueTag, bytecode::SymbolId, executor::Vm,
};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::Arc};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
enum Atom {
    Null,
    Bool(bool),
    Int(i64),
    Float(u64),
    Object(u32),
}
#[derive(Debug, Serialize, Deserialize)]
enum Object {
    String(Vec<u8>),
    Bytes(Vec<u8>),
    Array(Vec<Atom>),
    Tuple(Vec<Atom>),
    Dict(Vec<(Atom, Atom)>),
    Instance {
        class: String,
        fields: Vec<(Atom, Atom)>,
    },
}
impl Object {
    fn bytes(&self) -> usize {
        match self {
            Self::String(v) | Self::Bytes(v) => v.capacity(),
            Self::Array(v) | Self::Tuple(v) => v.capacity() * size_of::<Atom>(),
            Self::Dict(v) => v.capacity() * size_of::<(Atom, Atom)>(),
            Self::Instance { class, fields } => {
                class.capacity() + fields.capacity() * size_of::<(Atom, Atom)>()
            }
        }
    }
    fn len(&self) -> usize {
        match self {
            Self::String(v) | Self::Bytes(v) => v.len(),
            Self::Array(v) | Self::Tuple(v) => v.len(),
            Self::Dict(v) => v.len(),
            Self::Instance { fields, .. } => fields.len(),
        }
    }
}

/// A detached data graph. Its format has no dependency on an ASB or session.
#[derive(Debug, Serialize)]
pub struct DataDocument {
    root: Atom,
    objects: Vec<Object>,
    #[serde(skip)]
    payload_bytes: usize,
}
impl<'de> Deserialize<'de> for DataDocument {
    fn deserialize<D: serde::Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        let (root, objects) = <(Atom, Vec<Object>)>::deserialize(input)?;
        let mut document = Self {
            root,
            objects,
            payload_bytes: 0,
        };
        document.validate().map_err(serde::de::Error::custom)?;
        Ok(document)
    }
}
impl DataDocument {
    pub(super) fn classes(&self) -> impl Iterator<Item = &str> {
        self.objects.iter().filter_map(|object| match object {
            Object::Instance { class, .. } => Some(class.as_str()),
            _ => None,
        })
    }

    pub(super) fn capture(heap: &Heap, value: Value) -> Result<Arc<Self>, AdapterError> {
        Ok(Capture::complete(heap, value)?.finish()?.0)
    }
    pub(super) fn digest(&self) -> Result<[u8; 32], AdapterError> {
        // Postcard emits short writes, often one per byte. Feed the hasher
        // complete chunks without keeping a second copy of the document.
        let mut bytes = std::io::BufWriter::with_capacity(1024, blake3::Hasher::new());
        self.write_to(&mut bytes)
            .map_err(|_| AdapterError::Input("data is not serializable"))?;
        let hash = bytes
            .into_inner()
            .map_err(|_| AdapterError::Input("data is not serializable"))?;
        Ok(*hash.finalize().as_bytes())
    }

    pub(super) fn restore(
        self: &Arc<Self>,
        vm: &mut Vm,
        owner: RootOwner,
    ) -> Result<Value, AdapterError> {
        self.materialize(vm, owner, false, HashMap::new())
    }
    pub(super) fn materialize(
        self: &Arc<Self>,
        vm: &mut Vm,
        owner: RootOwner,
        observe: bool,
        existing: HashMap<u32, Value>,
    ) -> Result<Value, AdapterError> {
        let mut restore = Restore::new(vm, owner, self.clone(), true)?;
        restore.existing = existing;
        let heap = vm.heap_mut();
        let value = (|| loop {
            match restore.step(heap, u32::MAX, MAX_TRANSFER_BYTES) {
                Ok(None) => continue,
                Ok(Some(value)) => {
                    if observe {
                        let values = heap.root_value(restore.root)?;
                        for (i, object) in self.objects.iter().enumerate() {
                            if matches!(
                                object,
                                Object::Array(_)
                                    | Object::Dict(_)
                                    | Object::Tuple(_)
                                    | Object::Instance { .. }
                            ) {
                                heap.observe_model_object(heap.sequence_get(values, i as u32)?)?;
                            }
                        }
                    }
                    for (&id, &target) in &restore.existing {
                        let source = heap.sequence_get(heap.root_value(restore.root)?, id)?;
                        match &self.objects[id as usize] {
                            Object::String(_) | Object::Bytes(_) | Object::Tuple(_) => {}
                            Object::Instance { .. } => {
                                let count = heap.instance_field_count(target)?;
                                for index in 0..count {
                                    // Read-only references already belong to the live instance.
                                    // Edits to nested objects have their own retained targets.
                                    if !heap.instance_field_contract(target, index)?.mutable {
                                        continue;
                                    }
                                    let next = heap.instance_field_value(source, index)?;
                                    let current = heap.instance_field_value(target, index)?;
                                    if !current.same_bits(next) {
                                        heap.instance_field_write(target, index, next)?;
                                    }
                                }
                            }
                            _ => heap.commit_collection(target, source)?,
                        }
                    }
                    break Ok(value);
                }
                Err(error) => break Err(error),
            }
        })();
        restore.release(heap)?;
        value
    }
    pub fn as_bytes(&self) -> Option<&[u8]> {
        if let Atom::Object(id) = self.root
            && let Object::Bytes(bytes) = &self.objects[id as usize]
        {
            Some(bytes)
        } else {
            None
        }
    }
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        let payload_bytes = bytes.capacity();
        Self {
            root: Atom::Object(0),
            objects: vec![Object::Bytes(bytes)],
            payload_bytes,
        }
    }
    pub fn retained_bytes(&self) -> u64 {
        (size_of::<Self>() + self.objects.capacity() * size_of::<Object>() + self.payload_bytes)
            as u64
    }
    pub fn write_to(&self, writer: impl std::io::Write) -> Result<(), postcard::Error> {
        postcard::to_io(self, writer).map(|_| ())
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let (document, tail): (Self, _) = postcard::take_from_bytes(bytes)?;
        if !tail.is_empty() {
            return Err("trailing system record data".into());
        }
        Ok(document)
    }
    fn validate(&mut self) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let check = |atom: Atom| -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
            if let Atom::Object(id) = atom
                && id as usize >= self.objects.len()
            {
                return Err("invalid system data reference".into());
            }
            Ok(())
        };
        check(self.root)?;
        for object in &self.objects {
            match object {
                Object::String(bytes) => {
                    std::str::from_utf8(bytes)?;
                }
                Object::Bytes(_) => {}
                Object::Array(values) | Object::Tuple(values) => {
                    for &value in values {
                        check(value)?;
                    }
                }
                Object::Dict(entries) | Object::Instance { fields: entries, .. } => {
                    for &(key, value) in entries {
                        check(key)?;
                        check(value)?;
                    }
                }
            }
        }
        self.payload_bytes = self.objects.iter().map(Object::bytes).sum();
        Ok(())
    }
}

/// A chapter owns one fixed state root. Its capture already lists every reachable
/// object in document order, including shared children. Keep only that list
/// between sites, so an unchanged graph needs no allocation or serialization.
pub(super) struct StateIndex {
    sources: Vec<Source>,
    pub digest: Option<[u8; 32]>,
    _charge: HeapReservation,
}
impl StateIndex {
    pub fn capture(heap: &Heap, root: RootToken) -> Result<Self, AdapterError> {
        let Capture {
            document,
            sources,
            mut charge,
            ..
        } = Capture::chapter(heap, root)?;
        let digest = document.digest()?;
        drop(document);
        charge.resize((sources.capacity() * size_of::<Source>()) as u64)?;
        Ok(Self {
            sources,
            digest: Some(digest),
            _charge: charge,
        })
    }
    pub fn capture_sources(heap: &Heap, root: RootToken) -> Result<Self, AdapterError> {
        let Capture {
            document,
            sources,
            mut charge,
            ..
        } = Capture::chapter(heap, root)?;
        drop(document);
        charge.resize((sources.capacity() * size_of::<Source>()) as u64)?;
        Ok(Self {
            sources,
            digest: None,
            _charge: charge,
        })
    }
    pub fn unchanged(&self, heap: &Heap) -> bool {
        self.sources.iter().all(|s| {
            heap.info(s.value)
                .is_ok_and(|o| o.content_version == s.version)
        })
    }
}

/// Map collections retained by an edit to their ordinals before the edit.
/// No VM object identity is serialized, even when two fields refer to one array.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Edit {
    data: Arc<DataDocument>,
    retained: Vec<(u32, u32)>,
}
impl Edit {
    pub fn capture(
        heap: &Heap,
        root: RootToken,
        original: &StateIndex,
        before: [u8; 32],
    ) -> Result<Option<Self>, AdapterError> {
        if original.digest == Some(before) && original.unchanged(heap) {
            return Ok(None);
        }
        let capture = Capture::chapter(heap, root)?;
        if capture.document.digest()? == before {
            return Ok(None);
        }
        // Keep the same object numbering for retained references as for replay sites.
        // A removed object may already have been collected during the interaction.
        let mut retained = original
            .sources
            .iter()
            .filter_map(|s| Some((*capture.ids.get(&heap.handle(s.value).ok()?)?, s.object)))
            .collect::<Vec<_>>();
        let data = capture.finish()?.0;
        retained.sort_unstable();
        Ok(Some(Self { data, retained }))
    }
    pub fn bytes(&self) -> usize {
        self.data.retained_bytes() as usize + self.retained.capacity() * size_of::<(u32, u32)>()
    }
    pub fn apply(
        &self,
        vm: &mut Vm,
        owner: RootOwner,
        original: &StateIndex,
        root: RootToken,
    ) -> Result<(), AdapterError> {
        let mut existing = HashMap::new();
        for &(next, old) in &self.retained {
            let i = original
                .sources
                .binary_search_by_key(&old, |s| s.object)
                .map_err(|_| AdapterError::Input("missing data reference"))?;
            let value = original.sources[i].value;
            let kind = vm.heap().info(value)?.kind;
            if !matches!(
                (self.data.objects.get(next as usize), kind),
                (Some(Object::String(_)), ObjectKind::String)
                    | (Some(Object::Bytes(_)), ObjectKind::Bytes)
                    | (Some(Object::Array(_)), ObjectKind::Array)
                    | (Some(Object::Tuple(_)), ObjectKind::Tuple)
                    | (Some(Object::Dict(_)), ObjectKind::Dict)
                    | (Some(Object::Instance { .. }), ObjectKind::Instance)
            ) {
                return Err(AdapterError::Input("incompatible data reference"));
            }
            existing.insert(next, value);
        }
        let value = self.data.materialize(vm, owner, true, existing)?;
        if !value.same_bits(vm.heap().root_value(root)?) {
            return Err(AdapterError::Input("incompatible edit root"));
        }
        Ok(())
    }
}

struct Source {
    value: Value,
    version: u64,
    len: u32,
    object: u32,
}
pub(super) struct Capture {
    document: DataDocument,
    sources: Vec<Source>,
    ids: HashMap<RootHandle, u32>,
    names: HashMap<SymbolId, u32>,
    cursor: usize,
    validation: usize,
    charge: HeapReservation,
}
impl Capture {
    // A replay can materialize equal UTF-8 strings separately, even when the
    // live VM reused a literal. Canonicalize state captures only. Keep the
    // encounter order and identity of containers, including shared children.
    fn chapter(heap: &Heap, root: RootToken) -> Result<Self, AdapterError> {
        let mut capture = Self::complete(heap, heap.root_value(root)?)?;
        capture.canonicalize_text()?;
        Ok(capture)
    }

    fn canonicalize_text(&mut self) -> Result<(), AdapterError> {
        let objects = &mut self.document.objects;
        let n = objects.len();
        let strings = self
            .sources
            .iter()
            .filter(|s| matches!(objects[s.object as usize], Object::String(_)))
            .count();
        if strings < 2 {
            return Ok(());
        }
        // The map borrows the document's bytes. Reserve for its buckets and
        // a dense table from the original ordinal to the first equivalent one.
        let overhead = n as u64 * size_of::<u32>() as u64
            + strings as u64 * 3 * (size_of::<(&[u8], u32)>() + 1) as u64;
        self.charge.resize(self.charge.bytes() + overhead)?;
        let allocation = |_| AdapterError::Allocation;
        let mut ids = Vec::new();
        ids.try_reserve_exact(n).map_err(allocation)?;
        let mut seen = HashMap::new();
        seen.try_reserve(strings).map_err(allocation)?;
        let mut sources = self.sources.iter().peekable();
        let mut next = 0u32;
        for (i, object) in objects.iter().enumerate() {
            // Instance field names are generated from symbols. They have no
            // source handle and must never be targets of retained edit links.
            if sources.next_if(|s| s.object as usize == i).is_some()
                && let Object::String(bytes) = object
            {
                let first = *seen.entry(bytes.as_slice()).or_insert(next);
                if first < next {
                    ids.push(first);
                    continue;
                }
            }
            ids.push(next);
            next += 1;
        }
        drop(seen);
        if next as usize == n {
            return Ok(());
        }
        let remap = |a: &mut Atom| {
            if let Atom::Object(id) = a {
                *id = ids[*id as usize];
            }
        };
        remap(&mut self.document.root);
        let mut old = 0;
        let mut kept = 0;
        objects.retain_mut(|obj| {
            let id = ids[old];
            old += 1;
            if id != kept {
                self.document.payload_bytes -= obj.bytes();
                return false;
            }
            kept += 1;
            match obj {
                Object::Array(items) | Object::Tuple(items) => items.iter_mut().for_each(remap),
                Object::Dict(fields) | Object::Instance { fields, .. } => {
                    for (key, value) in fields {
                        remap(key);
                        remap(value);
                    }
                }
                Object::String(_) | Object::Bytes(_) => {}
            }
            true
        });
        // The retained-object table uses the very same ordinals as the digest.
        let mut previous = None;
        self.sources.retain_mut(|source| {
            source.object = ids[source.object as usize];
            if previous.is_some_and(|id| source.object <= id) {
                return false;
            }
            previous = Some(source.object);
            true
        });
        for id in self.ids.values_mut().chain(self.names.values_mut()) {
            *id = ids[*id as usize];
        }
        Ok(())
    }

    fn complete(heap: &Heap, value: Value) -> Result<Self, AdapterError> {
        let mut capture = Self::new(heap, value)?;
        while !capture.step(heap, u32::MAX, MAX_TRANSFER_BYTES)?.0 {}
        Ok(capture)
    }
    pub fn new(heap: &Heap, value: Value) -> Result<Self, AdapterError> {
        let mut capture = Self {
            document: DataDocument {
                root: Atom::Null,
                objects: Vec::new(),
                payload_bytes: 0,
            },
            sources: Vec::new(),
            ids: HashMap::new(),
            names: HashMap::new(),
            cursor: 0,
            validation: 0,
            charge: heap.budget_usage().reserve(size_of::<Self>() as u64)?,
        };
        capture.document.root = capture.atom(heap, value)?;
        Ok(capture)
    }
    fn atom(&mut self, heap: &Heap, value: Value) -> Result<Atom, AdapterError> {
        Ok(match value.tag() {
            ValueTag::Null => Atom::Null,
            ValueTag::Bool => Atom::Bool(value.as_bool().unwrap()),
            ValueTag::Int => Atom::Int(
                heap.as_int(value)
                    .ok_or(aside_vm::HeapError::InvalidHandle)?,
            ),
            ValueTag::Float => Atom::Float(value.as_float().unwrap().to_bits()),
            ValueTag::Object => {
                let handle = heap.handle(value)?;
                if let Some(&id) = self.ids.get(&handle) {
                    return Ok(Atom::Object(id));
                }
                let info = heap.info(value)?;
                let len = if info.kind == ObjectKind::Instance {
                    heap.instance_field_count(value)?
                } else {
                    info.len
                } as usize;
                let unit = match info.kind {
                    ObjectKind::String | ObjectKind::Bytes => 1,
                    ObjectKind::Array | ObjectKind::Tuple => size_of::<Atom>(),
                    ObjectKind::Dict | ObjectKind::Instance => size_of::<(Atom, Atom)>(),
                    _ => {
                        return Err(AdapterError::Input(
                            "expected plain data, convert buffers, executable values and host resources first",
                        ));
                    }
                };
                let class_name = if info.kind == ObjectKind::Instance {
                    heap.instance_class_name(value)?
                } else {
                    None
                };
                let extra_bytes = class_name.as_ref().map_or(0, String::capacity);
                // Include growing descriptor vectors, hash buckets and their old allocations.
                let overhead = 4
                    * (size_of::<Object>()
                        + size_of::<Source>()
                        + size_of::<(RootHandle, u32)>()
                        + 16);
                self.charge.resize(
                    self.charge.bytes() + (overhead + len * unit + extra_bytes) as u64,
                )?;
                fn buffer<T>(len: usize) -> Result<Vec<T>, AdapterError> {
                    let mut v = Vec::new();
                    v.try_reserve_exact(len)
                        .map_err(|_| AdapterError::Allocation)?;
                    Ok(v)
                }
                let object = match info.kind {
                    ObjectKind::String => Object::String(buffer(len)?),
                    ObjectKind::Bytes => Object::Bytes(buffer(len)?),
                    ObjectKind::Array => Object::Array(buffer(len)?),
                    ObjectKind::Tuple => Object::Tuple(buffer(len)?),
                    ObjectKind::Dict => Object::Dict(buffer(len)?),
                    ObjectKind::Instance => match class_name {
                        Some(class) => Object::Instance {
                            class,
                            fields: buffer(len)?,
                        },
                        None => Object::Dict(buffer(len)?),
                    },
                    _ => unreachable!(),
                };
                let id = u32::try_from(self.document.objects.len())
                    .map_err(|_| AdapterError::Allocation)?;
                let source = Source {
                    value,
                    version: info.content_version,
                    len: len as u32,
                    object: id,
                };
                self.ids
                    .try_reserve(1)
                    .map_err(|_| AdapterError::Allocation)?;
                self.sources
                    .try_reserve(1)
                    .map_err(|_| AdapterError::Allocation)?;
                self.document
                    .objects
                    .try_reserve(1)
                    .map_err(|_| AdapterError::Allocation)?;
                self.document.payload_bytes += object.bytes();
                self.document.objects.push(object);
                self.sources.push(source);
                self.ids.insert(handle, id);
                Atom::Object(id)
            }
        })
    }

    fn field_name(
        &mut self,
        field: &InstanceField<'_>,
        chunk: usize,
    ) -> Result<(Atom, bool), AdapterError> {
        let id = if let Some(&id) = self.names.get(&field.symbol) {
            id
        } else {
            let overhead = 4 * (size_of::<Object>() + size_of::<(SymbolId, u32)>() + 16);
            self.charge
                .resize(self.charge.bytes() + (overhead + field.name.len()) as u64)?;
            let mut bytes = Vec::new();
            bytes
                .try_reserve_exact(field.name.len())
                .map_err(|_| AdapterError::Allocation)?;
            self.names
                .try_reserve(1)
                .map_err(|_| AdapterError::Allocation)?;
            self.document
                .objects
                .try_reserve(1)
                .map_err(|_| AdapterError::Allocation)?;
            let id =
                u32::try_from(self.document.objects.len()).map_err(|_| AdapterError::Allocation)?;
            self.document.payload_bytes += bytes.capacity();
            self.document.objects.push(Object::String(bytes));
            self.names.insert(field.symbol, id);
            id
        };
        let Object::String(bytes) = &mut self.document.objects[id as usize] else {
            unreachable!()
        };
        let end = field.name.len().min(bytes.len() + chunk);
        bytes.extend_from_slice(&field.name.as_bytes()[bytes.len()..end]);
        Ok((Atom::Object(id), end == field.name.len()))
    }

    pub fn step(
        &mut self,
        heap: &Heap,
        work: u32,
        chunk: usize,
    ) -> Result<(bool, u32), AdapterError> {
        let chunk = chunk.min(MAX_TRANSFER_BYTES);
        for used in 1..=work {
            if self.cursor == self.sources.len() {
                if self.validation == self.sources.len() {
                    return Ok((true, used));
                }
                let source = &self.sources[self.validation];
                if heap.info(source.value)?.content_version != source.version {
                    return Err(AdapterError::Input(
                        "persistent data changed during capture",
                    ));
                }
                self.validation += 1;
                continue;
            }
            let source = &self.sources[self.cursor];
            let info = heap.info(source.value)?;
            if info.content_version != source.version {
                return Err(AdapterError::Input(
                    "persistent data changed during capture",
                ));
            }
            let object = source.object as usize;
            if source.len == 0 || self.document.objects[object].len() == source.len as usize {
                self.cursor += 1;
                continue;
            }
            let offset = self.document.objects[object].len();
            let value = source.value;
            match &mut self.document.objects[object] {
                Object::String(bytes) | Object::Bytes(bytes) => {
                    let count = chunk.min(source.len as usize - offset);
                    let end = offset + count;
                    while bytes.len() < end {
                        let part = heap.byte_segment(value, bytes.len() as u32)?;
                        bytes.extend_from_slice(&part[..part.len().min(end - bytes.len())]);
                    }
                }
                Object::Dict(_) | Object::Instance { .. } => {
                    let (key, value) = if info.kind == ObjectKind::Instance {
                        let field = heap.instance_field(value, offset as u32)?;
                        let (key, complete) = self.field_name(&field, chunk)?;
                        if !complete {
                            continue;
                        }
                        (key, field.value)
                    } else {
                        let (key, value) = heap.dict_entry(value, offset as u32)?;
                        (self.atom(heap, key)?, value)
                    };
                    let value = self.atom(heap, value)?;
                    match &mut self.document.objects[object] {
                        Object::Dict(entries) | Object::Instance { fields: entries, .. } => {
                            entries.push((key, value));
                        }
                        _ => unreachable!(),
                    }
                }
                Object::Array(_) | Object::Tuple(_) => {
                    let value = self.atom(heap, heap.sequence_get(value, offset as u32)?)?;
                    let values = match &mut self.document.objects[object] {
                        Object::Array(values) | Object::Tuple(values) => values,
                        _ => unreachable!(),
                    };
                    values.push(value);
                }
            }
        }
        Ok((false, work))
    }
    pub fn finish(self) -> Result<(Arc<DataDocument>, HeapReservation), AdapterError> {
        let Self {
            document,
            sources,
            ids,
            names,
            mut charge,
            ..
        } = self;
        drop((sources, ids, names));
        charge.resize(document.retained_bytes() + (2 * size_of::<usize>()) as u64)?;
        Ok((Arc::new(document), charge))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RestorePhase {
    Sequences,
    Fields,
    Validate,
}

pub(super) struct Restore {
    document: Arc<DataDocument>,
    classes: Vec<Option<Value>>,
    existing: HashMap<u32, Value>,
    root: RootToken,
    cursor: usize,
    offset: usize,
    phase: RestorePhase,
    _charge: HeapReservation,
}
impl Restore {
    pub fn new(
        vm: &mut Vm,
        owner: RootOwner,
        document: Arc<DataDocument>,
        preserve_classes: bool,
    ) -> Result<Self, AdapterError> {
        let mut classes = Vec::new();
        classes
            .try_reserve_exact(document.objects.len())
            .map_err(|_| AdapterError::Allocation)?;
        for object in &document.objects {
            let class = match object {
                Object::Instance { class, .. } if preserve_classes => Some(
                    vm.class_by_name(class)
                        .ok_or(AdapterError::Input("unknown saved data class"))?,
                ),
                _ => None,
            };
            classes.push(class);
        }
        let heap = vm.heap_mut();
        let charge = heap.budget_usage().reserve(document.retained_bytes())?;
        let values = heap.alloc_array(&[])?;
        let root = heap.add_root(owner, RootKind::Host, values)?;
        Ok(Self {
            document,
            classes,
            root,
            existing: HashMap::new(),
            cursor: 0,
            offset: 0,
            phase: RestorePhase::Sequences,
            _charge: charge,
        })
    }
    fn value(&self, heap: &mut Heap, values: Value, atom: Atom) -> Result<Value, AdapterError> {
        Ok(match atom {
            Atom::Null => Value::NULL,
            Atom::Bool(v) => Value::bool(v),
            Atom::Int(v) => heap.int(v)?,
            Atom::Float(v) => Value::float(f64::from_bits(v)),
            Atom::Object(id) => match self.existing.get(&id) {
                Some(&value) => value,
                None => heap.sequence_get(values, id)?,
            },
        })
    }
    // The graph roots its result until release. A host request can settle
    // directly from this value within the same turn, without a second root.
    pub fn step(
        &mut self,
        heap: &mut Heap,
        work: u32,
        chunk: usize,
    ) -> Result<Option<Value>, AdapterError> {
        let chunk = chunk.min(MAX_TRANSFER_BYTES);
        let values = heap.root_value(self.root)?;
        for _ in 0..work {
            let len = heap.sequence_len(values)? as usize;
            if len < self.document.objects.len() {
                let value = match &self.document.objects[len] {
                    Object::String(_) | Object::Bytes(_) => heap.alloc_byte_buffer(&[])?,
                    Object::Array(_) | Object::Tuple(_) => heap.alloc_array(&[])?,
                    Object::Dict(_) => heap.alloc_dict()?,
                    Object::Instance { .. } => match self.classes[len] {
                        Some(class) => heap.alloc_ready_instance(class)?,
                        None => heap.alloc_dict()?,
                    },
                };
                heap.array_push(values, value)?;
                continue;
            }
            if self.cursor == len {
                match self.phase {
                    RestorePhase::Sequences => {
                        self.phase = RestorePhase::Fields;
                        self.cursor = 0;
                        continue;
                    }
                    RestorePhase::Fields => {
                        self.phase = RestorePhase::Validate;
                        self.cursor = 0;
                        continue;
                    }
                    RestorePhase::Validate => {
                        return self.value(heap, values, self.document.root).map(Some);
                    }
                }
            }
            let value = heap.sequence_get(values, self.cursor as u32)?;
            let object = &self.document.objects[self.cursor];
            if self.phase == RestorePhase::Validate {
                if self.classes[self.cursor].is_some() {
                    heap.validate_instance_fields(value)?;
                }
                self.cursor += 1;
                continue;
            }
            // dict_store indexes string and byte keys at insertion. Fill and
            // seal every sequence before installing fields, including forward
            // references and class records materialized as dictionaries.
            let fields = matches!(object, Object::Dict(_) | Object::Instance { .. });
            if fields != (self.phase == RestorePhase::Fields) {
                self.cursor += 1;
                continue;
            }
            if self.offset == object.len() {
                match object {
                    Object::String(_) => heap.seal_string(value)?,
                    Object::Bytes(_) => heap.seal_bytes(value)?,
                    Object::Tuple(_) => heap.seal_tuple(value)?,
                    _ => {}
                }
                self.cursor += 1;
                self.offset = 0;
                continue;
            }
            match object {
                Object::String(bytes) | Object::Bytes(bytes) => {
                    let end = bytes.len().min(self.offset + chunk);
                    heap.bytes_append(value, &bytes[self.offset..end])?;
                    self.offset = end;
                }
                Object::Array(entries) | Object::Tuple(entries) => {
                    let item = self.value(heap, values, entries[self.offset])?;
                    heap.array_push(value, item)?;
                    self.offset += 1;
                }
                Object::Dict(entries) => {
                    let (key, entry) = entries[self.offset];
                    let key = self.value(heap, values, key)?;
                    let item = self.value(heap, values, entry)?;
                    heap.dict_store(value, self.offset as u32, key, item)?;
                    self.offset += 1;
                }
                Object::Instance { fields, .. } => {
                    let (key, entry) = fields[self.offset];
                    if let Some(class) = self.classes[self.cursor] {
                        let Atom::Object(key_id) = key else {
                            return Err(AdapterError::Input("invalid class field name"));
                        };
                        let Object::String(bytes) = &self.document.objects[key_id as usize] else {
                            return Err(AdapterError::Input("invalid class field name"));
                        };
                        let name = std::str::from_utf8(bytes)
                            .map_err(|_| AdapterError::Input("invalid class field name"))?;
                        if let Some(index) = heap.class_field_index(class, name)? {
                            let item = self.value(heap, values, entry)?;
                            heap.init_instance_field(value, index, item)?;
                        }
                    } else {
                        let key = self.value(heap, values, key)?;
                        let item = self.value(heap, values, entry)?;
                        heap.dict_store(value, self.offset as u32, key, item)?;
                    }
                    self.offset += 1;
                }
            }
        }
        Ok(None)
    }
    pub fn release(self, heap: &mut Heap) -> Result<(), AdapterError> {
        heap.release_root(self.root)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aside_vm::{HeapLimits, SessionEpoch};

    fn root(heap: &mut Heap, items: &[Value]) -> RootToken {
        let state = heap.alloc_array(items).unwrap();
        heap.add_root(RootOwner(1), RootKind::Host, state).unwrap()
    }

    #[test]
    fn chapter_text_sharing_does_not_change_a_site_or_create_an_edit() {
        for text in ["", "秀明"] {
            let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
            let name = heap.alloc_string(text).unwrap();
            let copy = heap.alloc_string(text).unwrap();
            assert!(!name.same_bits(copy));
            let state = root(&mut heap, &[name, name]);
            let original = StateIndex::capture(&heap, state).unwrap();
            let array = heap.root_value(state).unwrap();
            heap.set_field(array, 1, copy).unwrap();
            assert!(!original.unchanged(&heap));
            let replay = StateIndex::capture(&heap, state).unwrap();
            assert_eq!(original.digest, replay.digest);
            assert!(
                Edit::capture(&heap, state, &original, original.digest.unwrap())
                    .unwrap()
                    .is_none()
            );

            let other = heap.alloc_string("和奏").unwrap();
            heap.set_field(array, 1, other).unwrap();
            assert_ne!(
                original.digest,
                StateIndex::capture(&heap, state).unwrap().digest
            );
            assert!(
                Edit::capture(&heap, state, &original, original.digest.unwrap())
                    .unwrap()
                    .is_some()
            );
        }
    }

    #[test]
    fn chapter_retains_the_correct_shared_child_after_equal_strings() {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let a = heap.alloc_string("a").unwrap();
        let b = heap.alloc_string("a").unwrap();
        let child = heap.alloc_array(&[a]).unwrap();
        let other = heap.alloc_array(&[a]).unwrap();
        let state = root(&mut heap, &[a, b, child, child]);
        let replay = root(&mut heap, &[a, a, child, child]);
        let separate = root(&mut heap, &[a, a, child, other]);
        let before = StateIndex::capture(&heap, state).unwrap();
        let again = StateIndex::capture(&heap, replay).unwrap();
        assert_eq!(before.digest, again.digest);
        assert_ne!(
            before.digest,
            StateIndex::capture(&heap, separate).unwrap().digest
        );
        heap.set_field(child, 0, Value::NULL).unwrap();
        assert!(!before.unchanged(&heap));
        let edit = Edit::capture(&heap, state, &before, before.digest.unwrap())
            .unwrap()
            .unwrap();
        let &(next, old) = edit
            .retained
            .iter()
            .find(|&&(next, _)| {
                next != 0 && matches!(edit.data.objects[next as usize], Object::Array(_))
            })
            .unwrap();
        let retained = again.sources.iter().find(|s| s.object == old).unwrap();
        assert!(retained.value.same_bits(child));
        let Object::Array(items) = &edit.data.objects[0] else {
            panic!()
        };
        for atom in &items[2..] {
            assert!(matches!(*atom, Atom::Object(id) if id == next));
        }
    }
}
