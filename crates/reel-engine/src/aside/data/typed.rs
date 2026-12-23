//! Versioned State metadata layered over the existing detached data graph.
use super::*;
use aside_vm::typed_data::{DefaultBuild, FieldSchema, Registry, SchemaError, StateSchema};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

mod inspection;
pub use inspection::GraphInspection;

const VERSION: u32 = 1;
/// Engine-owned identity for a resource reconstructed by an adapter in a candidate heap.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogicalReference {
    pub kind: String,
    pub version: u32,
    pub fields: u32,
    /// Portable adapter-owned data; graph references remain named field edges.
    pub payload: Vec<u8>,
}

impl LogicalReference {
    /// A version 1 descriptor with named graph edges and no payload yet.
    pub(in crate::aside) fn v1(kind: impl Into<String>, fields: u32) -> Self {
        Self {
            kind: kind.into(),
            version: 1,
            fields,
            payload: Vec::new(),
        }
    }
}

// Generate both directions so adding a new portable resource cannot leave
// capture and restoration with different names.
macro_rules! resource_names {
    ($kind:ty { $($variant:ident $(($payload:path))? => $name:literal,)+ }) => {
        impl $kind {
            fn saved_name(self) -> &'static str {
                match self {
                    $(Self::$variant $(($payload))? => $name,)+
                }
            }

            pub(in crate::aside) fn from_saved_name(name: &str) -> Option<Self> {
                match name {
                    $($name => Some(Self::$variant $(($payload))?),)+
                    _ => None,
                }
            }
        }
    };
}
pub(in crate::aside) use resource_names;

/// Read native identities and their named edges from a frozen session.
pub trait CaptureReferences {
    /// Translate a public property or a named model field without flattening its binding chain.
    fn property_name(
        &self,
        _: &Heap,
        _: aside_vm::PropertyId,
    ) -> Result<Option<std::borrow::Cow<'static, str>>, TypedDataError> {
        Ok(None)
    }
    /// Return the portable identity of a recognized native value.
    fn capture(
        &self,
        heap: &Heap,
        value: Value,
    ) -> Option<Result<LogicalReference, TypedDataError>>;
    /// Enumerate one named edge using the descriptor returned by `capture`.
    fn capture_field(
        &self,
        heap: &Heap,
        value: Value,
        reference: &LogicalReference,
        index: u32,
    ) -> Result<(std::borrow::Cow<'static, str>, Value), TypedDataError>;
}

/// Rebuild logical references in the candidate session, without mounting them.
pub trait RestoreReferences {
    /// Resolve the saved name of a public native property on its new owner.
    fn property_index(&self, _: &Heap, _: Value, _: &str) -> Result<u32, TypedDataError> {
        Err(TypedDataError::Contract(
            "native property adapter is missing",
        ))
    }
    /// Allocate a current native identity. The graph roots it before yielding.
    fn allocate(
        &mut self,
        heap: &mut Heap,
        object: u32,
        reference: &LogicalReference,
    ) -> Result<Value, TypedDataError>;
    /// Connect one resolved edge using the same descriptor passed to `allocate`.
    fn connect(
        &mut self,
        heap: &mut Heap,
        value: Value,
        reference: &LogicalReference,
        name: &str,
        field: Value,
    ) -> Result<(), TypedDataError>;
    /// Finish one bounded unit for this descriptor. No resource is mounted here.
    fn finish(
        &mut self,
        heap: &mut Heap,
        value: Value,
        reference: &LogicalReference,
        cursor: &mut u32,
    ) -> Result<bool, TypedDataError>;
}
/// Reject native values when no logical-resource adapter was provided.
pub struct NoReferences;
impl CaptureReferences for NoReferences {
    fn capture(&self, _: &Heap, _: Value) -> Option<Result<LogicalReference, TypedDataError>> {
        None
    }
    fn capture_field(
        &self,
        _: &Heap,
        _: Value,
        _: &LogicalReference,
        _: u32,
    ) -> Result<(std::borrow::Cow<'static, str>, Value), TypedDataError> {
        Err(TypedDataError::Contract(
            "logical resource adapter is missing",
        ))
    }
}

impl RestoreReferences for NoReferences {
    fn allocate(
        &mut self,
        _: &mut Heap,
        _: u32,
        _: &LogicalReference,
    ) -> Result<Value, TypedDataError> {
        Err(TypedDataError::Contract(
            "logical resource adapter is missing",
        ))
    }
    fn connect(
        &mut self,
        _: &mut Heap,
        _: Value,
        _: &LogicalReference,
        _: &str,
        _: Value,
    ) -> Result<(), TypedDataError> {
        Err(TypedDataError::Contract(
            "logical resource adapter is missing",
        ))
    }
    fn finish(
        &mut self,
        _: &mut Heap,
        _: Value,
        _: &LogicalReference,
        _: &mut u32,
    ) -> Result<bool, TypedDataError> {
        Err(TypedDataError::Contract(
            "logical resource adapter is missing",
        ))
    }
}
#[derive(Debug)]
pub enum TypedDataError {
    Schema(SchemaError),
    Data(AdapterError),
    Contract(&'static str),
    Field { path: String, reason: String },
}
impl From<SchemaError> for TypedDataError {
    fn from(e: SchemaError) -> Self {
        Self::Schema(e)
    }
}
impl From<AdapterError> for TypedDataError {
    fn from(e: AdapterError) -> Self {
        Self::Data(e)
    }
}
impl From<aside_vm::HeapError> for TypedDataError {
    fn from(e: aside_vm::HeapError) -> Self {
        Self::Schema(e.into())
    }
}
impl std::fmt::Display for TypedDataError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Schema(e) => write!(f, "{e}"),
            Self::Data(e) => write!(f, "{e}"),
            Self::Contract(e) => f.write_str(e),
            Self::Field { path, reason } => write!(f, "{path}: {reason}"),
        }
    }
}
impl std::error::Error for TypedDataError {}

#[derive(Default, Debug, Serialize, Deserialize)]
struct Metadata {
    schemas: Vec<StateSchema>,
    instances: BTreeMap<u32, u32>,
    observable: Vec<u32>,
    references: BTreeMap<u32, LogicalReference>,
    properties: BTreeMap<u32, super::bindings::Property>,
    #[serde(skip)]
    bytes: usize,
}
/// A typed graph with an independent version envelope. The embedded plain graph's
/// encoding remains the same format used by persistent system records.
#[derive(Debug, Serialize, Deserialize)]
pub struct TypedDocument {
    version: u32,
    data: Arc<DataDocument>,
    metadata: Metadata,
    #[serde(skip)]
    validated: bool,
}
impl TypedDocument {
    pub fn write_to(&self, writer: impl std::io::Write) -> Result<(), postcard::Error> {
        postcard::to_io(self, writer).map(|_| ())
    }
    pub fn decode(bytes: &[u8]) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let (mut value, tail): (Self, _) = postcard::take_from_bytes(bytes)?;
        if value.version != VERSION || !tail.is_empty() {
            return Err("unsupported typed State document".into());
        }
        let count = value.data.objects.len();
        let mut types = BTreeSet::new();
        for schema in &value.metadata.schemas {
            if !types.insert(&schema.key) {
                return Err("saved State repeats a type key".into());
            }
            let mut fields = BTreeSet::new();
            for field in &schema.fields {
                if !fields.insert(&field.key) {
                    return Err("saved State repeats a field key".into());
                }
            }
        }
        for (&id, &schema) in &value.metadata.instances {
            if id as usize >= count
                || schema as usize >= value.metadata.schemas.len()
                || !matches!(value.data.objects[id as usize], Object::Dict(_))
            {
                return Err("invalid State object metadata".into());
            }
            if value.data.objects[id as usize].len()
                != value.metadata.schemas[schema as usize].fields.len()
            {
                return Err("State field data does not match its schema".into());
            }
        }
        if value.metadata.observable.windows(2).any(|p| p[0] >= p[1]) {
            return Err("observable object IDs must be unique and ordered".into());
        }
        for &id in &value.metadata.observable {
            if id as usize >= count {
                return Err("invalid observable object metadata".into());
            }
        }
        for &id in value.metadata.references.keys() {
            if id as usize >= count || value.metadata.instances.contains_key(&id) {
                return Err("invalid logical reference metadata".into());
            }
            let reference = &value.metadata.references[&id];
            let model_binding = reference.kind == "aside.property" && reference.version == 2;
            if (!model_binding && reference.version != 1)
                || !matches!(&value.data.objects[id as usize],Object::Dict(v) if v.len() == reference.fields as usize)
            {
                return Err("logical resource fields do not match their header".into());
            }
        }
        for &id in value.metadata.properties.keys() {
            if !value.metadata.references.get(&id).is_some_and(|r| {
                r.kind == "aside.property" && matches!((r.version, r.fields), (1, 1) | (2, 2..))
            }) {
                return Err("invalid property reference metadata".into());
            }
        }
        for (&id, reference) in &value.metadata.references {
            if reference.kind == "aside.property" && !value.metadata.properties.contains_key(&id) {
                return Err("property reference address is missing".into());
            }
        }
        // Reuse graph validation instead of maintaining a second reference decoder.
        Arc::get_mut(&mut value.data).unwrap().validate()?;
        value.metadata.bytes = metadata_bytes(&value.metadata);
        value.validated = true;
        Ok(value)
    }
    /// Return cached retained storage without traversing schemas or field contracts.
    pub fn retained_bytes(&self) -> u64 {
        self.data.retained_bytes() + self.metadata.bytes as u64 + size_of::<Self>() as u64
    }
}
fn schema_bytes(s: &StateSchema) -> usize {
    s.key.module.capacity()
        + s.key.name.capacity()
        + s.fields.capacity() * size_of::<aside_vm::typed_data::FieldSchema>()
        + s.fields
            .iter()
            .map(|f| {
                f.key.owner.module.capacity()
                    + f.key.owner.name.capacity()
                    + f.key.name.capacity()
                    + f.ty.retained_bytes()
            })
            .sum::<usize>()
}
// Include full B-tree node slots and edges, with room for a sparse root.
fn tree_bytes<K, V>(len: usize) -> usize {
    if len == 0 {
        0
    } else {
        (len / 5 + 1) * (128 + 11 * (size_of::<K>() + size_of::<V>()))
    }
}
fn field_bytes(field: &FieldSchema) -> usize {
    field.key.owner.module.capacity()
        + field.key.owner.name.capacity()
        + field.key.name.capacity()
        + field.ty.retained_bytes()
}
fn metadata_bytes(m: &Metadata) -> usize {
    m.schemas.capacity() * size_of::<StateSchema>()
        + m.schemas.iter().map(schema_bytes).sum::<usize>()
        + tree_bytes::<u32, u32>(m.instances.len())
        + m.observable.capacity() * size_of::<u32>()
        + tree_bytes::<u32, LogicalReference>(m.references.len())
        + tree_bytes::<u32, super::bindings::Property>(m.properties.len())
        + m.properties
            .values()
            .map(super::bindings::Property::bytes)
            .sum::<usize>()
        + m.references
            .values()
            .map(|r| r.kind.capacity() + r.payload.capacity())
            .sum::<usize>()
}
pub(super) struct CaptureContext<'a> {
    pub registry: &'a Registry,
    pub references: &'a dyn CaptureReferences,
}
#[derive(Default)]
pub(super) struct CaptureState {
    metadata: Metadata,
    types: BTreeMap<u32, u32>,
    cells: HashMap<HeapHandle, (Value, u32)>,
}
impl CaptureState {
    pub(super) fn add_binding_target(&mut self, id: u32) -> Result<(), AdapterError> {
        let reference = self.metadata.references.get_mut(&id).unwrap();
        reference.version = 2;
        reference.fields = reference
            .fields
            .checked_add(1)
            .ok_or(AdapterError::Allocation)?;
        Ok(())
    }

    pub(super) fn resource(&self, object: u32) -> Option<&LogicalReference> {
        self.metadata.references.get(&object)
    }
    pub(super) fn binding_source(
        &self,
        heap: &Heap,
        context: &CaptureContext<'_>,
        reference: Value,
    ) -> Result<(Value, super::bindings::Property), TypedDataError> {
        use super::bindings::{Address, Property};
        let (source, writable) = heap.property_ref(reference)?;
        if heap.is_derived(source.host)? {
            return Err(TypedDataError::Field {
                path: "binding.source".into(),
                reason: "derive must be rebuilt by the current view factory".into(),
            });
        }
        if let Some(&(owner, index)) = self.cells.get(&heap.handle(source.host)?) {
            return Ok((
                owner,
                Property {
                    address: match heap.property_mapping(reference)? {
                        Some((scale, offset)) => Address::MappedState(index, scale, offset),
                        None => Address::State(index),
                    },
                    writable,
                },
            ));
        }
        if let Some(name) = context.references.property_name(heap, source)? {
            return Ok((
                source.host,
                Property {
                    address: match heap.property_mapping(reference)? {
                        Some((scale, offset)) => Address::MappedNative(name.into(), scale, offset),
                        None => Address::Native(name.into()),
                    },
                    writable,
                },
            ));
        }
        Err(TypedDataError::Contract(
            "binding source must be a State field, named model field, or public scene property",
        ))
    }
    pub(super) fn record_property(
        &mut self,
        id: u32,
        property: super::bindings::Property,
        charge: &mut HeapReservation,
    ) -> Result<(), TypedDataError> {
        let before = tree_bytes::<u32, super::bindings::Property>(self.metadata.properties.len());
        let after =
            tree_bytes::<u32, super::bindings::Property>(self.metadata.properties.len() + 1);
        charge.resize(charge.bytes() + (after - before + property.bytes()) as u64)?;
        self.metadata.bytes += after - before + property.bytes();
        self.metadata.properties.insert(id, property);
        Ok(())
    }
    pub(super) fn record(
        &mut self,
        heap: &Heap,
        context: &CaptureContext<'_>,
        source: &Source,
        kind: ObjectKind,
        reference: Option<LogicalReference>,
        charge: &mut HeapReservation,
    ) -> Result<(), SchemaError> {
        let Source {
            value, object: id, ..
        } = *source;
        charge.resize(charge.bytes() + 512)?;
        if kind != ObjectKind::Host && heap.data_is_observable(value)? {
            let before = self.metadata.observable.capacity();
            self.metadata.observable.push(id);
            self.metadata.bytes +=
                (self.metadata.observable.capacity() - before) * size_of::<u32>();
        }
        if kind == ObjectKind::Instance {
            let class = context.registry.class_for_instance(heap, value)?;
            let schema = if let Some(&schema) = self.types.get(&class) {
                schema
            } else {
                let key = &context.registry.schema(class)?.key;
                charge.resize(charge.bytes() + (key.module.len() + key.name.len()) as u64)?;
                let index = self.metadata.schemas.len() as u32;
                let before = self.metadata.schemas.capacity();
                self.metadata.schemas.push(StateSchema {
                    key: key.clone(),
                    fields: Vec::new(),
                });
                let key = &self.metadata.schemas[index as usize].key;
                self.metadata.bytes += (self.metadata.schemas.capacity() - before)
                    * size_of::<StateSchema>()
                    + key.module.capacity()
                    + key.name.capacity();
                self.types.insert(class, index);
                index
            };
            let before = tree_bytes::<u32, u32>(self.metadata.instances.len());
            self.metadata.instances.insert(id, schema);
            self.metadata.bytes += tree_bytes::<u32, u32>(self.metadata.instances.len()) - before;
        }
        if let Some(reference) = reference {
            charge.resize(
                charge.bytes() + (reference.kind.capacity() + reference.payload.capacity()) as u64,
            )?;
            let before = tree_bytes::<u32, LogicalReference>(self.metadata.references.len());
            self.metadata.bytes += reference.kind.capacity() + reference.payload.capacity();
            self.metadata.references.insert(id, reference);
            self.metadata.bytes +=
                tree_bytes::<u32, LogicalReference>(self.metadata.references.len()) - before;
        }
        Ok(())
    }
    pub fn field(
        &mut self,
        heap: &Heap,
        context: &CaptureContext<'_>,
        value: Value,
        index: usize,
        charge: &mut HeapReservation,
    ) -> Result<(), SchemaError> {
        let class = context.registry.class_for_instance(heap, value)?;
        let cell = heap.instance_field(value, index as u32)?.cell;
        charge.resize(charge.bytes() + 256)?;
        self.cells
            .try_reserve(1)
            .map_err(|_| SchemaError::Allocation)?;
        self.cells.insert(heap.handle(cell)?, (value, index as u32));
        let schema = self.types[&class] as usize;
        if self.metadata.schemas[schema].fields.len() == index {
            let field = &context.registry.schema(class)?.fields[index];
            charge.resize(
                charge.bytes()
                    + 512
                    + (field.key.owner.module.len()
                        + field.key.owner.name.len()
                        + field.key.name.len()
                        + field.ty.retained_bytes()) as u64,
            )?;
            let fields = &mut self.metadata.schemas[schema].fields;
            let before = fields.capacity();
            fields.push(field.clone());
            self.metadata.bytes += (fields.capacity() - before) * size_of::<FieldSchema>()
                + field_bytes(fields.last().unwrap());
        }
        Ok(())
    }
}
/// Frozen-root typed capture. Finish or cancel explicitly releases its source root.
pub struct TypedCapture {
    inner: Option<Capture>,
    root: RootToken,
    done: bool,
}
impl TypedCapture {
    /// Detached graph storage accumulated by the current bounded capture.
    pub fn retained_bytes(&self) -> u64 {
        self.inner.as_ref().map_or(0, |inner| inner.charge.bytes())
    }
    pub fn new(heap: &mut Heap, owner: RootOwner, value: Value) -> Result<Self, TypedDataError> {
        let root = heap.add_root(owner, RootKind::Host, value)?;
        Ok(Self {
            inner: None,
            root,
            done: false,
        })
    }
    /// Capture at most the granted work from the current graph and its native references.
    pub fn step(
        &mut self,
        heap: &Heap,
        registry: &Registry,
        references: &dyn CaptureReferences,
        work: u32,
        chunk: usize,
    ) -> Result<(bool, u32), TypedDataError> {
        let value = heap.root_value(self.root)?;
        let context = CaptureContext {
            registry,
            references,
        };
        let mut remaining = work;
        if self.inner.is_none() {
            if remaining == 0 {
                return Ok((false, 0));
            }
            self.inner = Some(Capture::new_inner(heap, value, Some(&context))?);
            remaining -= 1;
        }
        let (done, used) =
            self.inner
                .as_mut()
                .unwrap()
                .step_inner(heap, remaining, chunk, Some(&context))?;
        self.done = done;
        Ok((done, used + (work - remaining)))
    }
    pub fn finish(
        mut self,
        heap: &mut Heap,
    ) -> Result<(Arc<TypedDocument>, HeapReservation), TypedDataError> {
        heap.release_root(self.root)?;
        if !self.done {
            return Err(TypedDataError::Contract(
                "typed State capture is incomplete",
            ));
        }
        let mut inner = self.inner.take().unwrap();
        let metadata = inner.typed.take().unwrap().metadata;
        let extra = (metadata.bytes + size_of::<TypedDocument>() + 2 * size_of::<usize>()) as u64;
        let (data, charge) = inner.finish_inner(extra)?;
        let document = TypedDocument {
            version: VERSION,
            data,
            metadata,
            validated: true,
        };
        Ok((Arc::new(document), charge))
    }
    pub fn cancel(self, heap: &mut Heap) -> Result<(), TypedDataError> {
        heap.release_root(self.root)?;
        Ok(())
    }
}

struct ClassMapping {
    class: u32,
    fields: Vec<Option<u32>>,
    present: BTreeSet<u32>,
}
pub(super) fn reserve_slot<T>(
    values: &mut Vec<T>,
    charge: &mut HeapReservation,
) -> Result<(), TypedDataError> {
    if values.len() < values.capacity() {
        return Ok(());
    }
    let capacity = values.capacity().saturating_mul(2).max(4);
    let requested = capacity
        .checked_mul(size_of::<T>())
        .ok_or(TypedDataError::Contract("State mapping capacity overflow"))?;
    let before = charge.bytes();
    charge.resize(
        before
            .checked_add(requested as u64)
            .ok_or(TypedDataError::Contract("State mapping capacity overflow"))?,
    )?;
    let mut data = Vec::new();
    data.try_reserve_exact(capacity)
        .map_err(|_| TypedDataError::Data(AdapterError::Allocation))?;
    let actual = data.capacity() * size_of::<T>();
    charge.resize(before + actual as u64)?;
    data.append(values);
    let old = std::mem::replace(values, data);
    let released = old.capacity() * size_of::<T>();
    drop(old);
    charge.resize(before + actual as u64 - released as u64)?;
    Ok(())
}
pub(super) struct RestoreContext<'a> {
    pub registry: &'a Registry,
    pub references: &'a mut dyn RestoreReferences,
    pub state: &'a mut RestoreState,
}

pub(super) struct RestoreState {
    document: Arc<TypedDocument>,
    mappings: Vec<ClassMapping>,
    schema: usize,
    matching_type: bool,
    prepared: bool,
    field: u32,
    old: usize,
    default: Option<DefaultBuild>,
    default_field: u32,
    owner: RootOwner,
    connecting: bool,
    next_instance: u32,
    sealing_field: u32,
    filled: bool,
    next_resource: u32,
    resource_field: u32,
    resource_finish: u32,
    next_property: u32,
    resources_connected: bool,
}
impl RestoreState {
    fn connect_model_binding(
        &self,
        heap: &mut Heap,
        values: Value,
        reference: u32,
        entry: (Atom, Atom),
    ) -> Result<(), TypedDataError> {
        let invalid = TypedDataError::Contract("invalid model binding target");
        let (Atom::Int(position), Atom::Object(owner)) = entry else {
            return Err(invalid);
        };
        let Ok(position) = u32::try_from(position) else {
            return Err(invalid);
        };
        let value = heap.sequence_get(values, owner)?;
        let target = if let Some(&schema) = self.document.metadata.instances.get(&owner) {
            let Some(&current) = self.mappings[schema as usize].fields.get(position as usize)
            else {
                return Err(invalid);
            };
            let Some(current) = current else {
                // The current State schema dropped this destination.
                return Ok(());
            };
            aside_vm::PropertyId {
                host: heap.instance_field(value, current)?.cell,
                field: 0,
            }
        } else {
            if !heap.is_model_dict(value)? || position >= heap.dict_len(value)? {
                return Err(invalid);
            }
            aside_vm::PropertyId {
                host: value,
                field: heap.model_field(value, position)?,
            }
        };
        if !heap.property_binding(target)?.same_bits(Value::NULL) {
            return Err(TypedDataError::Contract("duplicate model binding target"));
        }
        heap.bind_host_property(target, heap.sequence_get(values, reference)?)?;
        Ok(())
    }

    fn connect_property(
        &self,
        heap: &mut Heap,
        values: Value,
        id: u32,
        property: &super::bindings::Property,
        references: &dyn RestoreReferences,
    ) -> Result<(), TypedDataError> {
        use super::bindings::Address;
        let Object::Dict(entries) = &self.document.data.objects[id as usize] else {
            unreachable!()
        };
        let Some(&(_, Atom::Object(source_id))) = entries.first() else {
            return Err(TypedDataError::Contract(
                "property source must be a graph object",
            ));
        };
        let source = heap.sequence_get(values, source_id)?;
        let address = match &property.address {
            Address::Native(name) | Address::MappedNative(name, ..) => aside_vm::PropertyId {
                host: source,
                field: references.property_index(heap, source, name)?,
            },
            Address::State(old) | Address::MappedState(old, ..) => {
                let schema = *self
                    .document
                    .metadata
                    .instances
                    .get(&source_id)
                    .ok_or(TypedDataError::Contract("property source is not a State"))?;
                let current = self.mappings[schema as usize]
                    .fields
                    .get(*old as usize)
                    .copied()
                    .flatten()
                    .ok_or(TypedDataError::Contract(
                        "binding source State field was removed",
                    ))?;
                aside_vm::PropertyId {
                    host: heap.instance_field(source, current)?.cell,
                    field: 0,
                }
            }
        };
        heap.initialize_property_ref(heap.sequence_get(values, id)?, address, property.writable)?;
        Ok(())
    }
    fn prepare(
        &mut self,
        registry: &Registry,
        charge: &mut HeapReservation,
    ) -> Result<(), TypedDataError> {
        if self.schema == self.document.metadata.schemas.len() {
            self.prepared = true;
            return Ok(());
        }
        let saved = &self.document.metadata.schemas[self.schema];
        if !self.matching_type {
            let class = registry.find(&saved.key)?;
            reserve_slot(&mut self.mappings, charge)?;
            self.mappings.push(ClassMapping {
                class,
                fields: Vec::new(),
                present: BTreeSet::new(),
            });
            self.matching_type = true;
            return Ok(());
        }
        let mapping = &mut self.mappings[self.schema];
        if mapping.fields.len() == saved.fields.len() {
            self.schema += 1;
            self.matching_type = false;
            self.prepared = self.schema == self.document.metadata.schemas.len();
            return Ok(());
        }
        let field = &saved.fields[mapping.fields.len()];
        let current = registry.match_field(mapping.class, field)?;
        reserve_slot(&mut mapping.fields, charge)?;
        if let Some(index) = current {
            if mapping.present.contains(&index) {
                return Err(SchemaError::Field {
                    key: field.key.clone(),
                    reason: "saved schema repeats a field key",
                }
                .into());
            }
            let before = tree_bytes::<u32, ()>(mapping.present.len());
            let after = tree_bytes::<u32, ()>(mapping.present.len() + 1);
            charge.resize(charge.bytes() + (after - before) as u64)?;
            mapping.present.insert(index);
        }
        mapping.fields.push(current);
        Ok(())
    }
    pub fn allocate(
        &self,
        heap: &mut Heap,
        id: u32,
        registry: &Registry,
        references: &mut dyn RestoreReferences,
    ) -> Result<Option<Value>, TypedDataError> {
        if let Some(&schema) = self.document.metadata.instances.get(&id) {
            return Ok(Some(
                registry.begin_instance(heap, self.mappings[schema as usize].class)?,
            ));
        }
        if let Some(reference) = self.document.metadata.references.get(&id) {
            if reference.kind == "aside.property" {
                use super::bindings::Address;
                let property = &self.document.metadata.properties[&id];
                if let Address::MappedState(_, scale, offset)
                | Address::MappedNative(_, scale, offset) = property.address
                {
                    if property.writable {
                        return Err(TypedDataError::Contract(
                            "numeric binding must be read-only",
                        ));
                    }
                    return Ok(Some(heap.alloc_numeric_property_ref_shell(scale, offset)?));
                }
                return Ok(Some(heap.alloc_property_ref_shell()?));
            }
            return Ok(Some(references.allocate(heap, id, reference)?));
        }
        Ok(None)
    }
    pub fn fill(
        &mut self,
        heap: &mut Heap,
        values: Value,
        id: u32,
        entries: &[(Atom, Atom)],
        registry: &Registry,
    ) -> Result<Option<bool>, TypedDataError> {
        let Some(&schema) = self.document.metadata.instances.get(&id) else {
            if self.document.metadata.references.contains_key(&id) {
                return Ok(Some(true));
            }
            return Ok(None);
        };
        let mapping = &self.mappings[schema as usize];
        let class = mapping.class;
        let count = registry.schema(class)?.fields.len() as u32;
        let instance = heap.sequence_get(values, id)?;
        if !self.connecting {
            if self.field < count {
                registry.allocate_field(heap, class, instance, self.field)?;
                self.field += 1;
                return Ok(Some(false));
            }
            self.field = 0;
            return Ok(Some(true));
        }
        if self.old < entries.len() {
            let index = self.old;
            self.old += 1;
            if let Some(Some(current)) = mapping.fields.get(index) {
                registry.initialize_field(
                    heap,
                    class,
                    instance,
                    *current,
                    Restore::value(heap, values, entries[index].1)?,
                )?;
            }
            return Ok(Some(false));
        }
        if self.default_field < count {
            let index = self.default_field;
            if mapping.present.contains(&index) {
                self.default_field += 1;
                return Ok(Some(false));
            }
            let plan = registry.default(class, index)?;
            if self.default.is_none() {
                let mut build = plan.begin(heap, self.owner)?;
                if self.document.metadata.observable.binary_search(&id).is_ok() {
                    build.observe_containers();
                }
                self.default = Some(build);
                return Ok(Some(false));
            }
            let build = self.default.as_mut().unwrap();
            if build.step(heap, plan, 1)? {
                registry.initialize_field(
                    heap,
                    class,
                    instance,
                    index,
                    build.value(heap, plan)?,
                )?;
                self.default.take().unwrap().release(heap)?;
                self.default_field += 1;
            }
            return Ok(Some(false));
        }
        Ok(Some(true))
    }
    pub fn seal(&self, heap: &mut Heap, values: Value, id: u32) -> Result<(), TypedDataError> {
        let observable = self.document.metadata.observable.binary_search(&id).is_ok();
        let value = heap.sequence_get(values, id)?;
        if !self.document.metadata.instances.contains_key(&id) && observable {
            heap.observe_restored_data(value)?;
        }
        Ok(())
    }
    pub fn complete(
        &mut self,
        heap: &mut Heap,
        values: Value,
        registry: &Registry,
        references: &mut dyn RestoreReferences,
    ) -> Result<bool, TypedDataError> {
        self.connecting = true;
        let Some((&id, &schema)) = self
            .document
            .metadata
            .instances
            .range(self.next_instance..)
            .next()
        else {
            return self.complete_resources(heap, values, references);
        };
        if !self.filled {
            let document = self.document.clone();
            let Object::Dict(entries) = &document.data.objects[id as usize] else {
                unreachable!()
            };
            if self.fill(heap, values, id, entries, registry)? == Some(true) {
                self.filled = true;
            }
            return Ok(false);
        }
        let class = self.mappings[schema as usize].class;
        if registry.finish_instance(
            heap,
            class,
            heap.sequence_get(values, id)?,
            self.document.metadata.observable.binary_search(&id).is_ok(),
            &mut self.sealing_field,
            1,
        )? {
            self.next_instance = id + 1;
            self.old = 0;
            self.default_field = 0;
            self.sealing_field = 0;
            self.filled = false;
        }
        Ok(false)
    }
    fn complete_resources(
        &mut self,
        heap: &mut Heap,
        values: Value,
        references: &mut dyn RestoreReferences,
    ) -> Result<bool, TypedDataError> {
        if let Some((&id, property)) = self
            .document
            .metadata
            .properties
            .range(self.next_property..)
            .next()
        {
            if self.resources_connected {
                // Node fields and model values must all be populated before a
                // binding can read a source. Reconnect before activity claims.
                let Object::Dict(entries) = &self.document.data.objects[id as usize] else {
                    unreachable!()
                };
                if let Some(&entry) = entries.get(self.resource_field as usize + 1) {
                    self.connect_model_binding(heap, values, id, entry)?;
                    self.resource_field += 1;
                    return Ok(false);
                }
                self.resource_field = 0;
            } else {
                self.connect_property(heap, values, id, property, references)?;
            }
            self.next_property = id + 1;
            return Ok(false);
        }
        let Some((&id, reference)) = self
            .document
            .metadata
            .references
            .range(self.next_resource..)
            .next()
        else {
            if !self.resources_connected {
                self.resources_connected = true;
                self.next_property = 0;
                self.next_resource = 0;
                return Ok(false);
            }
            return Ok(true);
        };
        if self.document.metadata.properties.contains_key(&id) {
            self.next_resource = id + 1;
            return Ok(false);
        }
        let Object::Dict(entries) = &self.document.data.objects[id as usize] else {
            unreachable!()
        };
        let value = heap.sequence_get(values, id)?;
        if self.resources_connected {
            if references.finish(heap, value, reference, &mut self.resource_finish)? {
                self.next_resource = id + 1;
                self.resource_finish = 0;
            }
        } else if let Some(&(key, field)) = entries.get(self.resource_field as usize) {
            let key = Restore::value(heap, values, key)?;
            let name = crate::aside::text::read_string(heap, key)?;
            references.connect(
                heap,
                value,
                reference,
                &name,
                Restore::value(heap, values, field)?,
            )?;
            self.resource_field += 1;
        } else {
            self.next_resource = id + 1;
            self.resource_field = 0;
            self.resource_finish = 0;
        }
        Ok(false)
    }
}
/// A candidate graph restore; release or cancel before releasing its class Registry.
pub struct TypedRestore {
    inner: Restore,
    state: RestoreState,
    done: bool,
    _charge: HeapReservation,
}
impl TypedRestore {
    /// Retain a validated document and create the fixed graph root. Compatibility
    /// lookup and mapping allocation advance only through `step`.
    pub fn new(
        heap: &mut Heap,
        owner: RootOwner,
        document: Arc<TypedDocument>,
    ) -> Result<Self, TypedDataError> {
        Self::begin(heap, owner, document, size_of::<Self>() as u64)
    }

    /// The enclosing cursor already accounts for the restore's inline storage.
    pub(in crate::aside) fn embedded(
        heap: &mut Heap,
        owner: RootOwner,
        document: Arc<TypedDocument>,
    ) -> Result<Self, TypedDataError> {
        Self::begin(heap, owner, document, 0)
    }

    fn begin(
        heap: &mut Heap,
        owner: RootOwner,
        document: Arc<TypedDocument>,
        cursor_bytes: u64,
    ) -> Result<Self, TypedDataError> {
        if document.version != VERSION || !document.validated {
            return Err(TypedDataError::Contract("unsupported typed State document"));
        }
        let metadata_charge =
            document.retained_bytes() - document.data.retained_bytes() + cursor_bytes;
        let charge = heap.budget_usage().reserve(metadata_charge)?;
        let prepared = document.metadata.schemas.is_empty();
        let inner = Restore::new(heap, owner, document.data.clone())?;
        Ok(Self {
            inner,
            done: false,
            _charge: charge,
            state: RestoreState {
                document,
                mappings: Vec::new(),
                schema: 0,
                matching_type: false,
                prepared,
                field: 0,
                old: 0,
                default: None,
                default_field: 0,
                owner,
                connecting: false,
                next_instance: 0,
                sealing_field: 0,
                filled: false,
                next_resource: 0,
                resource_field: 0,
                resource_finish: 0,
                next_property: 0,
                resources_connected: false,
            },
        })
    }
    /// Advance type, field, graph or default work units. Schema preparation finishes
    /// before instance allocation; each field uses the current stable-key index.
    pub fn step(
        &mut self,
        heap: &mut Heap,
        registry: &Registry,
        references: &mut dyn RestoreReferences,
        work: u32,
        chunk: usize,
    ) -> Result<bool, TypedDataError> {
        if self.done {
            return Ok(true);
        }
        let mut remaining = work;
        while remaining > 0 && !self.state.prepared {
            self.state.prepare(registry, &mut self._charge)?;
            remaining -= 1;
        }
        if !self.state.prepared {
            return Ok(false);
        }
        let context = RestoreContext {
            state: &mut self.state,
            registry,
            references,
        };
        let done = self
            .inner
            .step_inner(heap, remaining, chunk, Some(context))?;
        self.done = done;
        Ok(done)
    }
    pub fn value_root(
        &self,
        heap: &mut Heap,
        owner: RootOwner,
    ) -> Result<RootToken, TypedDataError> {
        if !self.done {
            return Err(TypedDataError::Contract(
                "typed State restore is incomplete",
            ));
        }
        Ok(self.inner.value_root(heap, owner)?)
    }
    pub fn release(self, heap: &mut Heap) -> Result<(), TypedDataError> {
        let Self {
            inner,
            mut state,
            _charge,
            ..
        } = self;
        if let Some(default) = state.default.take() {
            default.release(heap)?;
        }
        drop(state);
        drop(_charge);
        inner.release(heap)?;
        Ok(())
    }
}
