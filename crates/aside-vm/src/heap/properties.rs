//! Stable host properties. Forward connections are traced; subscribers are weak.
//! Cached values are committed only after validating the entire affected graph.
use super::*;
mod batch;
mod bindings;
#[cfg(test)]
mod cell_reads;
mod cursor;
mod source;
pub(super) use batch::PreparedProperty;
pub use batch::{PropertyRead, PropertyWrites};
use bindings::Disconnects;
pub(super) use bindings::PreparedBinding;
pub use cursor::{PropertyBatch, PropertyBatchProgress};
pub(in crate::heap) use source::{SOURCE_WORK, SourceWalkProgress};

#[derive(Clone, Copy, Debug)]
pub struct PropertyId {
    pub host: Value,
    pub field: u32,
}

impl PropertyId {
    // Both property indexes use the full object key and stable field identity.
    fn index_key(self) -> (u64, u32) {
        let key = self.host.object_key().expect("validated property host");
        (key, self.field)
    }

    pub(super) fn same(self, other: Self) -> bool {
        self.host.same_bits(other.host) && self.field == other.field
    }
}

#[derive(Clone, Copy)]
#[repr(u32)]
enum Slot {
    Binding,
    Subscribers,
    Claim,
    RequiresWrite,
    Proposed,
}

// Subscriber pairs already reserve a full i64 for the stable u32 field.
// Keep direct bindings on the original path without looking up their reference.
const MAPPED: i64 = 1 << 32;

// Explicit writes and new connections are resolved before walking subscribers.
// A replaced edge must be skipped before applying its old numeric mapping.
#[derive(Clone, Copy)]
enum Proposal {
    Input { rebound: bool },
    Subscriber { mapped: bool },
}

// Immediate writes can prune dead edges in place. A proposal must leave
// the published list untouched, and a resumable proposal must keep its
// targets alive across collections between slices.
enum SubscriberVisit {
    Prune,
    Peek,
    Upgrade,
}

impl Proposal {
    fn rebound(self) -> bool {
        matches!(self, Self::Input { rebound: true })
    }

    fn resolve(self, heap: &Heap, property: PropertyId, value: Value) -> Result<Value, HeapError> {
        match self {
            Self::Subscriber { mapped: true } => {
                heap.map_property_value(heap.property_binding(property)?, value)
            }
            _ => Ok(value),
        }
    }
}

// Replacing an edge publishes one disconnection and one new connection.
// Admit both revisions before changing either subscriber list.
fn replacement_revisions(previous: Value) -> u64 {
    1 + u64::from(!previous.same_bits(Value::NULL))
}

fn binding_number(heap: &Heap, value: Value) -> Result<f64, HeapError> {
    heap.as_number(value)
        .filter(|v| v.is_finite())
        .ok_or(HeapError::PropertyInput(
            "numeric binding requires finite numbers",
        ))
}

impl Heap {
    fn charge_property_work(&self, amount: u64) {
        self.property_work_used
            .set(self.property_work_used.get() + amount);
    }

    fn charge_property_index(&self, amount: u64) {
        self.property_index_work
            .set(self.property_index_work.get() + amount);
    }

    /// Identify a reactive producer without exposing its executable closure.
    pub fn is_derived(&self, value: Value) -> Result<bool, HeapError> {
        Ok(self.object(self.key(value)?)?.derived())
    }
    /// Allocate an unpublished reference identity for a graph restore. It cannot
    /// be read or bound until `initialize_property_ref` connects its current address.
    pub fn alloc_property_ref_shell(&mut self) -> Result<Value, HeapError> {
        self.alloc_record(ObjectKind::PropertyRef, &[Value::NULL; 4])
    }
    /// Allocate an unpublished read-only reference with captured numeric coefficients.
    pub fn alloc_numeric_property_ref_shell(
        &mut self,
        scale: f64,
        offset: f64,
    ) -> Result<Value, HeapError> {
        if !scale.is_finite() || !offset.is_finite() {
            return Err(HeapError::PropertyInput(
                "numeric binding requires finite coefficients",
            ));
        }
        self.alloc_record(
            ObjectKind::PropertyRef,
            &[
                Value::NULL,
                Value::NULL,
                Value::NULL,
                Value::NULL,
                Value::float(scale),
                Value::float(offset),
            ],
        )
    }
    /// Connect an unpublished reference once, preserving its object identity.
    pub fn initialize_property_ref(
        &mut self,
        reference: Value,
        property: PropertyId,
        writable: bool,
    ) -> Result<(), HeapError> {
        let binding = self.binding_object(reference).ok_or(HeapError::WrongKind)?;
        if !binding.field(0)?.same_bits(Value::NULL) {
            return Err(HeapError::WrongKind);
        }
        let writable = writable && self.property_access(property)? && binding.len() == 4;
        let (owner, _) = self.property_location(property)?;
        let generation = self.int(owner.extras(&self.changes).property_generation as i64)?;
        self.barrier(property.host)?;
        let key = self.key(reference)?;
        let object = self.begin_write(key, false)?;
        let Payload::Values(values, _) = &mut object.payload else {
            return Err(HeapError::WrongKind);
        };
        for (i, value) in [
            property.host,
            Value::int(i64::from(property.field)),
            Value::bool(writable),
            generation,
        ]
        .into_iter()
        .enumerate()
        {
            values.set(i as u32, value);
        }
        Ok(())
    }
    /// Register a writable prefix followed by read-only observable outputs. Other fields
    /// (for example methods) remain ordinary, non-observable host properties.
    pub fn observe_host_properties(
        &mut self,
        host: Value,
        writable: u32,
        readonly: u32,
    ) -> Result<(), HeapError> {
        let count = writable
            .checked_add(readonly)
            .ok_or(HeapError::OutOfBounds)?;
        let fields = self.host_fields(host)?;
        if count > self.dict_len(fields)? {
            return Err(HeapError::OutOfBounds);
        }
        let owner = self.key(host)?;
        let key = self.key(fields)?;
        self.metadata_mut(key)?;
        let extras = self.metadata_mut(owner)?;
        extras.observable_fields = count;
        extras.observable_writable = writable;
        self.metadata_mut(key)?.property_owner = Some(owner);
        self.changes.invalidate();
        Ok(())
    }

    fn property_location(&self, property: PropertyId) -> Result<(&Object, u32), HeapError> {
        let receiver = self.read_object(property.host)?;
        receiver.property_fields(property.host)?;
        if property.field >= receiver.object.extras(&self.changes).observable_fields {
            return Err(HeapError::WrongKind);
        }
        let position = receiver.model_position(self, property.field)?;
        Ok((receiver.object, position))
    }

    fn property_access(&self, property: PropertyId) -> Result<bool, HeapError> {
        let (owner, _) = self.property_location(property)?;
        if owner.kind == ObjectKind::Instance {
            return Ok(self
                .instance_field_contract(property.host, property.field)?
                .mutable);
        }
        Ok(property.field < owner.extras(&self.changes).observable_writable)
    }

    #[inline]
    fn binding_object(&self, value: Value) -> Option<ObjectRead<'_>> {
        if value.tag() != crate::ValueTag::Object {
            return None;
        }
        self.read_object(value)
            .ok()
            .filter(|object| object.kind() == ObjectKind::PropertyRef)
    }

    /// Whether the argument is a live property reference in this heap.
    pub fn is_property_ref(&self, value: Value) -> bool {
        self.binding_object(value).is_some()
    }

    pub fn alloc_property_ref(
        &mut self,
        property: PropertyId,
        writable: bool,
    ) -> Result<Value, HeapError> {
        let writable = writable && self.property_access(property)?;
        let generation = self.int(
            self.object(self.key(property.host)?)?
                .extras(&self.changes)
                .property_generation as i64,
        )?;
        self.alloc_record(
            ObjectKind::PropertyRef,
            &[
                property.host,
                Value::int(i64::from(property.field)),
                Value::bool(writable),
                generation,
            ],
        )
    }

    /// Read the referenced property and its write permission.
    pub fn property_ref(&self, reference: Value) -> Result<(PropertyId, bool), HeapError> {
        self.read_property_ref(self.binding_object(reference).ok_or(HeapError::WrongKind)?)
    }

    fn read_property_ref(
        &self,
        reference: ObjectRead<'_>,
    ) -> Result<(PropertyId, bool), HeapError> {
        let property = PropertyId {
            host: reference.field(0)?,
            field: reference.field(1)?.as_int().unwrap() as u32,
        };
        let (owner, _) = self.property_location(property)?;
        if self.as_int(reference.field(3)?)
            != Some(owner.extras(&self.changes).property_generation as i64)
        {
            return Err(HeapError::RetiredHost);
        }
        Ok((property, reference.field(2)?.as_bool().unwrap()))
    }

    pub(crate) fn alloc_numeric_property_ref(
        &mut self,
        property: PropertyId,
        scale: Value,
        offset: Value,
    ) -> Result<Value, HeapError> {
        let reference = self.alloc_numeric_property_ref_shell(
            binding_number(self, scale)?,
            binding_number(self, offset)?,
        )?;
        self.initialize_property_ref(reference, property, false)?;
        self.map_property_value(reference, self.host_property(property)?)?;
        Ok(reference)
    }

    /// Return the scale and offset captured by a numeric binding, if present.
    pub fn property_mapping(&self, reference: Value) -> Result<Option<(f64, f64)>, HeapError> {
        let object = self.read_object(reference)?;
        if object.kind() != ObjectKind::PropertyRef {
            return Err(HeapError::WrongKind);
        }
        if object.len() == 4 {
            return Ok(None);
        }
        let scale = object.field(4)?.as_float().ok_or(HeapError::TypeMismatch)?;
        let offset = object.field(5)?.as_float().ok_or(HeapError::TypeMismatch)?;
        Ok(Some((scale, offset)))
    }

    pub(crate) fn map_property_value(
        &self,
        reference: Value,
        value: Value,
    ) -> Result<Value, HeapError> {
        let Some((scale, offset)) = self.property_mapping(reference)? else {
            return Ok(value);
        };
        let result = binding_number(self, value)? * scale + offset;
        if !result.is_finite() {
            return Err(HeapError::PropertyInput(
                "numeric binding result must be finite",
            ));
        }
        Ok(Value::float(result))
    }

    fn subscriber_field(&self, field: u32, reference: Value) -> Result<Value, HeapError> {
        let mapped = self.property_mapping(reference)?.is_some();
        Ok(Value::int(
            i64::from(field) | if mapped { MAPPED } else { 0 },
        ))
    }

    /// Resolve the current value of a binding, including its scale and offset.
    /// Returns `None` for plain arguments so the host can retain only the bindings.
    pub fn resolve_binding(&self, value: Value) -> Result<Option<Value>, HeapError> {
        let Some(reference) = self.binding_object(value) else {
            return Ok(None);
        };
        let (property, _) = self.read_property_ref(reference)?;
        self.map_property_value(value, self.host_property(property)?)
            .map(Some)
    }

    /// Resolve a binding with its captured coefficients. Ordinary arguments pass through.
    pub fn property_argument(&self, value: Value) -> Result<Value, HeapError> {
        Ok(self.resolve_binding(value)?.unwrap_or(value))
    }

    pub fn host_property(&self, property: PropertyId) -> Result<Value, HeapError> {
        let receiver = self.read_object(property.host)?;
        let (dict, position) = match receiver.kind() {
            ObjectKind::Cell if receiver.is_model() => {
                self.property_access(property)?;
                return self.cell_read(property.host);
            }
            ObjectKind::Instance if receiver.is_model() => {
                self.property_access(property)?;
                return self.instance_field_value(property.host, property.field);
            }
            ObjectKind::Dict if receiver.is_model() => (
                property.host,
                receiver.model_position(self, property.field)?,
            ),
            _ => (receiver.host_fields()?, property.field),
        };
        self.dict_read(dict)?.value(position)
    }

    fn property_metadata(&self, property: PropertyId) -> Result<Value, HeapError> {
        let metadata = self.property_metadata_array(property.host)?;
        if metadata.same_bits(Value::NULL) {
            return Ok(Value::NULL);
        }
        let position = match self.model_position(property) {
            Ok(position) => position,
            Err(HeapError::RetiredHost) => return Ok(Value::NULL),
            Err(error) => return Err(error),
        };
        let metadata = self.read_object(metadata)?;
        if position >= metadata.len() {
            return Ok(Value::NULL);
        }
        metadata.sequence_get(position)
    }

    fn property_metadata_slot(&self, property: PropertyId, slot: Slot) -> Result<Value, HeapError> {
        let entry = self.property_metadata(property)?;
        if entry.same_bits(Value::NULL) {
            Ok(Value::NULL)
        } else {
            self.sequence_get(entry, slot as u32)
        }
    }

    fn property_requires_write(&self, property: PropertyId) -> Result<bool, HeapError> {
        Ok(self
            .property_metadata_slot(property, Slot::RequiresWrite)?
            .as_bool()
            == Some(true))
    }

    fn ensure_property_metadata(&mut self, property: PropertyId) -> Result<Value, HeapError> {
        let (_, position) = self.property_location(property)?;
        let mut metadata = self.property_metadata_array(property.host)?;
        if metadata.same_bits(Value::NULL) {
            metadata = self.alloc_array(&[])?;
            for _ in 0..self.property_storage_len(property.host)? {
                self.property_traversal_work
                    .set(self.property_traversal_work.get() + 4);
                self.array_push(metadata, Value::NULL)?;
            }
            self.set_property_metadata_array(property.host, metadata)?;
        }
        while self.sequence_len(metadata)? <= position {
            self.property_traversal_work
                .set(self.property_traversal_work.get() + 4);
            self.array_push(metadata, Value::NULL)?;
        }
        let mut entry = self.sequence_get(metadata, position)?;
        if entry.same_bits(Value::NULL) {
            entry = self.alloc_array(&[Value::NULL; 5])?;
            self.set_field(metadata, position, entry)?;
        }
        Ok(entry)
    }

    /// Return the directly stored binding reference, or null. This preserves each
    /// connection in a chain; `property_source` instead resolves its final source.
    pub fn property_binding(&self, property: PropertyId) -> Result<Value, HeapError> {
        self.property_metadata_slot(property, Slot::Binding)
    }

    pub fn property_source(
        &self,
        mut property: PropertyId,
    ) -> Result<(PropertyId, bool), HeapError> {
        let mut writable = self.property_access(property)?;
        loop {
            let binding = self.property_binding(property)?;
            if binding.same_bits(Value::NULL) {
                return Ok((property, writable));
            }
            let (source, permission) = self.property_ref(binding)?;
            writable &= permission && self.property_access(source)?;
            property = source;
        }
    }

    pub(super) fn subscribers(&self, property: PropertyId) -> Result<Value, HeapError> {
        self.property_metadata_slot(property, Slot::Subscribers)
    }

    fn ensure_subscriber_list(&mut self, source: PropertyId) -> Result<Value, HeapError> {
        let source_meta = self.ensure_property_metadata(source)?;
        let mut list = self.sequence_get(source_meta, Slot::Subscribers as u32)?;
        if list.same_bits(Value::NULL) {
            list = self.alloc_array(&[])?;
            self.set_field(source_meta, Slot::Subscribers as u32, list)?;
        }
        Ok(list)
    }

    pub(super) fn work_push(&mut self, property: PropertyId) -> Result<(), HeapError> {
        self.push_property_value(property, Value::NULL)
    }

    pub(super) fn push_property_value(
        &mut self,
        property: PropertyId,
        value: Value,
    ) -> Result<(), HeapError> {
        if self.property_work.len() == self.property_work.capacity() {
            let old = self.property_work.capacity();
            let new = (old * 2).max(8);
            let bytes = ((new - old) * size_of::<(PropertyId, Value)>()) as u64;
            self.ensure_bytes(bytes)?;
            self.property_work
                .try_reserve_exact(new - old)
                .map_err(|_| HeapError::AllocationFailure)?;
            let bytes =
                ((self.property_work.capacity() - old) * size_of::<(PropertyId, Value)>()) as u64;
            self.usage.charge(bytes);
            self.reserved += bytes;
        }
        self.property_work.push((property, value));
        Ok(())
    }

    // Internal subscription traversal must not shade weak targets. Upgrading
    // during every marking cycle would keep abandoned views alive indefinitely.
    // No collection step runs inside a property transaction and these values
    // never escape it; live unmarked targets still receive their cached update.
    pub(super) fn subscriber_target(&self, reference: Value) -> Result<Option<Value>, HeapError> {
        self.peek_weakref(reference)
    }

    fn visit_subscriber(
        &mut self,
        list: Value,
        index: u32,
        visit: SubscriberVisit,
    ) -> Result<Option<(PropertyId, Proposal)>, HeapError> {
        let entries = self.read_object(list)?;
        let weak = entries.sequence_get(index)?;
        let field = entries.sequence_get(index + 1)?.as_int();
        let (field, target) = match visit {
            SubscriberVisit::Prune => (field.unwrap(), self.subscriber_target(weak)?),
            SubscriberVisit::Peek => (
                field.ok_or(HeapError::TypeMismatch)?,
                self.subscriber_target(weak)?,
            ),
            SubscriberVisit::Upgrade => (
                field.ok_or(HeapError::TypeMismatch)?,
                self.upgrade_weakref(weak)?,
            ),
        };
        if let Some(host) = target
            && self.property_fields(host).is_ok()
        {
            let property = PropertyId {
                host,
                field: field as u32,
            };
            let mapped = field & MAPPED != 0;
            return Ok(Some((property, Proposal::Subscriber { mapped })));
        }
        if matches!(visit, SubscriberVisit::Prune) {
            self.remove_subscriber(list, index)?;
        }
        Ok(None)
    }

    fn collect_properties(&mut self, property: PropertyId, value: Value) -> Result<(), HeapError> {
        self.property_work.clear();
        self.push_property_value(property, value)?;
        let mut cursor = 0;
        while cursor < self.property_work.len() {
            let (source, value) = self.property_work[cursor];
            cursor += 1;
            let subscribers = self.subscribers(source)?;
            if subscribers.same_bits(Value::NULL) {
                continue;
            }
            let mut index = 0;
            while index < self.sequence_len(subscribers)? {
                // Pruning moves the last pair into this slot. Only live targets advance.
                if let Some((target, proposal)) =
                    self.visit_subscriber(subscribers, index, SubscriberVisit::Prune)?
                {
                    let mapped = proposal.resolve(self, target, value)?;
                    self.push_property_value(target, mapped)?;
                    index += 2;
                }
            }
        }
        Ok(())
    }

    fn remove_subscriber(&mut self, list: Value, index: u32) -> Result<(), HeapError> {
        let last = self.sequence_len(list)? - 2;
        if index != last {
            for offset in 0..2 {
                self.set_field(
                    list,
                    index + offset,
                    self.sequence_get(list, last + offset)?,
                )?;
            }
        }
        self.array_pop(list)?;
        self.array_pop(list)?;
        Ok(())
    }

    pub(crate) fn proposed_property(&self, dict: Value, field: u32) -> Option<Value> {
        if !self.validating_properties {
            return None;
        }
        let owner = self
            .object(self.key(dict).ok()?)
            .ok()?
            .extras(&self.changes)
            .property_owner?;
        let host = Value::object(owner.data().as_ffi());
        let field = self.model_field(host, field).ok()?;
        let property = PropertyId { host, field };
        let (source, value) = self.property_work[0];
        if source.same(property) {
            return Some(value);
        }
        let index = self
            .property_metadata_slot(property, Slot::Proposed)
            .ok()?
            .as_int()?;
        self.property_work
            .get(index as usize)
            .map(|&(_, value)| value)
    }

    fn validate_properties(&mut self) -> Result<(), HeapError> {
        // The source is always first and need not have binding metadata.
        for i in 1..self.property_work.len() {
            let metadata = self.property_metadata(self.property_work[i].0)?;
            if !metadata.same_bits(Value::NULL) {
                self.set_field(metadata, Slot::Proposed as u32, Value::int(i as i64))?;
            }
        }
        self.validating_properties = true;
        let result = self
            .property_work
            .iter()
            .try_for_each(|&(p, proposed)| self.validate_host_property(p.host, p.field, proposed));
        self.validating_properties = false;
        for i in 1..self.property_work.len() {
            let metadata = self.property_metadata(self.property_work[i].0)?;
            if !metadata.same_bits(Value::NULL) {
                self.set_field(metadata, Slot::Proposed as u32, Value::NULL)?;
            }
        }
        result
    }

    fn prepare_properties(&mut self, script: bool) -> Result<(), HeapError> {
        for i in 0..self.property_work.len() {
            let (property, value) = self.property_work[i];
            let host = property.host;
            if script && !self.property_versions(host)?.same_bits(Value::NULL) {
                self.track_host_writes(host)?;
            }
            self.adopt_model_value(host, value)?;
        }
        Ok(())
    }

    fn commit_prepared_properties(&mut self, script: bool) -> Result<(), HeapError> {
        for i in 0..self.property_work.len() {
            let (property, value) = self.property_work[i];
            self.commit_property_value(property, value, script)?;
        }
        self.property_work.clear();
        Ok(())
    }

    fn commit_property_value(
        &mut self,
        property: PropertyId,
        value: Value,
        script: bool,
    ) -> Result<(), HeapError> {
        let receiver = self.read_object(property.host)?;
        let fields = receiver.property_fields(property.host)?;
        if receiver.kind() == ObjectKind::Cell {
            if !self.same_value(self.cell_read(property.host)?, value) {
                self.store_cell_value(property.host, value)?;
            }
        } else if receiver.kind() == ObjectKind::Instance {
            if !self.same_value(
                self.instance_field_value(property.host, property.field)?,
                value,
            ) {
                self.store_instance_field_value(property.host, property.field, value)?;
            }
        } else {
            let position = receiver.model_position(self, property.field)?;
            let old = self.dict_read(fields)?.value(position)?;
            if !self.same_value(old, value) {
                self.store_prepared_property_value(fields, position, value)?;
            }
        }
        if script {
            self.record_host_write(property.host, property.field)?;
        }
        Ok(())
    }

    /// Publish an authoritative host value, including read-only service data.
    /// Script/control/animation writers use `write_host_property` instead.
    pub fn publish_host_property(
        &mut self,
        property: PropertyId,
        value: Value,
    ) -> Result<(), HeapError> {
        let (source, writable) = self.property_source(property)?;
        if !writable && !source.same(property) {
            PropertyRead::current(self).check_publication_path(property, source)?;
        }
        self.collect_properties(source, value)?;
        self.validate_properties()?;
        self.prepare_properties(false)?;
        self.commit_prepared_properties(false)
    }

    /// Preflight an animation endpoint against every connected constraint.
    pub fn validate_property_write(
        &mut self,
        property: PropertyId,
        value: Value,
    ) -> Result<(), HeapError> {
        let (source, writable) = self.property_source(property)?;
        if !writable {
            return Err(HeapError::ReadOnly);
        }
        self.collect_properties(source, value)?;
        self.validate_properties()
    }

    /// Script and control writes preserve connections. Animation producers pass
    /// `script = false`, so their own samples do not cancel their reservation.
    pub fn write_host_property(
        &mut self,
        property: PropertyId,
        value: Value,
        script: bool,
    ) -> Result<(), HeapError> {
        if self.is_property_ref(value) {
            return self.bind_host_property(property, value);
        }
        // Non-observable host fields still use their original validation contract.
        if property.field
            >= self
                .object(self.key(property.host)?)?
                .extras(&self.changes)
                .observable_fields
        {
            self.validate_host_property(property.host, property.field, value)?;
            let fields = self.property_fields(property.host)?;
            let key = self.dict_entry(fields, property.field)?.0;
            self.store_dict_entry(fields, property.field, key, value)?;
            return self.record_host_write(property.host, property.field);
        }
        let (source, writable) = self.property_source(property)?;
        if !writable {
            return Err(HeapError::ReadOnly);
        }
        self.collect_properties(source, value)?;
        self.validate_properties()?;
        self.prepare_properties(script)?;
        self.commit_prepared_properties(script)
    }

    pub fn bind_host_property(
        &mut self,
        target: PropertyId,
        reference: Value,
    ) -> Result<(), HeapError> {
        if !self.property_access(target)? {
            return Err(HeapError::ReadOnly);
        }
        let (source, permission) = self.property_ref(reference)?;
        let (_, source_writable) =
            PropertyRead::current(self).source_avoiding(source, Some(target))?;
        let writable = permission && source_writable;
        self.check_derived_cycle(target, source)?;
        let value = self.map_property_value(reference, self.host_property(source)?)?;
        self.collect_properties(target, value)?;
        if !writable {
            for (property, _) in &self.property_work {
                if self.property_requires_write(*property)? {
                    return Err(HeapError::ReadOnly);
                }
            }
        }
        self.validate_properties()?;
        self.prepare_properties(true)?;
        let target_meta = self.ensure_property_metadata(target)?;
        let previous = self.sequence_get(target_meta, Slot::Binding as u32)?;
        let revision = self.binding_revision_after(replacement_revisions(previous))?;
        if !previous.same_bits(Value::NULL) {
            self.prepare_direct_disconnect(self.property_ref(previous)?.0, Some(source))?;
        }
        let list = self.ensure_subscriber_list(source)?;
        let weak = self.alloc_weakref(target.host)?;
        // Append before disconnecting the old edge; all allocations precede
        // publication, so allocation failure cannot destroy the old connection.
        self.array_push(list, weak)?;
        if let Err(error) = self.array_push(list, self.subscriber_field(target.field, reference)?) {
            self.array_pop(list)?;
            return Err(error);
        }
        self.detach_property(target, Disconnects::Prepared)?;
        self.binding_revision = revision;
        self.set_field(target_meta, Slot::Binding as u32, reference)?;
        self.reconnect_derived(source.host)?;
        self.commit_prepared_properties(true)
    }

    fn binding_revision_after(&self, changes: u64) -> Result<u64, HeapError> {
        self.binding_revision
            .checked_add(changes)
            .ok_or(HeapError::IdentityExhausted)
    }

    fn detach_property(
        &mut self,
        target: PropertyId,
        disconnects: Disconnects,
    ) -> Result<(), HeapError> {
        let binding = self.property_binding(target)?;
        if binding.same_bits(Value::NULL) {
            return Ok(());
        }
        let (source, _) = self.property_ref(binding)?;
        let list = self.subscribers(source)?;
        let revision = self.binding_revision_after(1)?;
        if matches!(disconnects, Disconnects::Check) {
            self.prepare_direct_disconnect(source, None)?;
        }
        for index in (0..self.sequence_len(list)?).step_by(2) {
            self.property_traversal_work
                .set(self.property_traversal_work.get() + 8);
            let entries = self.read_object(list)?;
            let weak = entries.sequence_get(index)?;
            if self
                .subscriber_target(weak)?
                .is_some_and(|host| host.same_bits(target.host))
                && entries
                    .sequence_get(index + 1)?
                    .as_int()
                    .map(|field| field as u32)
                    == Some(target.field)
            {
                self.remove_subscriber(list, index)?;
                break;
            }
        }
        let entry = self.property_metadata(target)?;
        self.binding_revision = revision;
        self.set_field(entry, Slot::Binding as u32, Value::NULL)?;
        self.disconnect_unobserved_derived(source.host)
    }

    pub fn unbind_property(&mut self, reference: Value) -> Result<Value, HeapError> {
        let (target, writable) = self.property_ref(reference)?;
        if !writable {
            return Err(HeapError::ReadOnly);
        }
        self.unbind_target(target)
    }

    fn unbind_target(&mut self, target: PropertyId) -> Result<Value, HeapError> {
        let value = self.host_property(target)?;
        self.collect_properties(target, value)?;
        self.prepare_properties(true)?;
        self.detach_property(target, Disconnects::Check)?;
        self.commit_prepared_properties(true)?;
        Ok(value)
    }

    /// A control that writes back cannot consume a read-only source.
    pub fn require_writable_property(&mut self, property: PropertyId) -> Result<(), HeapError> {
        if !self.property_source(property)?.1 {
            return Err(HeapError::ReadOnly);
        }
        let entry = self.ensure_property_metadata(property)?;
        self.set_field(entry, Slot::RequiresWrite as u32, Value::bool(true))
    }

    pub fn property_claim(&self, property: PropertyId) -> Result<Value, HeapError> {
        self.property_metadata_slot(property, Slot::Claim)
    }

    pub fn set_property_claim(
        &mut self,
        property: PropertyId,
        claim: Value,
    ) -> Result<(), HeapError> {
        let entry = self.ensure_property_metadata(property)?;
        self.set_field(entry, Slot::Claim as u32, claim)
    }

    pub(super) fn disconnect_host_properties(&mut self, host: Value) -> Result<(), HeapError> {
        let count = self.property_storage_len(host)?;
        if count == 0 {
            return Ok(());
        }
        let metadata = self.property_metadata_array(host)?;
        if metadata.same_bits(Value::NULL) {
            return Ok(());
        }
        let count = count.min(self.sequence_len(metadata)?);
        for position in 0..count {
            if !self
                .sequence_get(metadata, position)?
                .same_bits(Value::NULL)
            {
                let field = self.model_field(host, position)?;
                self.disconnect_property(PropertyId { host, field })?;
            }
        }
        Ok(())
    }

    pub(super) fn disconnect_property(&mut self, source: PropertyId) -> Result<(), HeapError> {
        self.detach_property(source, Disconnects::Check)?;
        let list = self.subscribers(source)?;
        while !list.same_bits(Value::NULL) && self.sequence_len(list)? != 0 {
            if let Some((target, _)) = self.visit_subscriber(list, 0, SubscriberVisit::Prune)? {
                self.unbind_target(target)?;
            }
        }
        if !self.property_metadata(source)?.same_bits(Value::NULL) {
            let metadata = self.property_metadata_array(source.host)?;
            self.set_field(metadata, self.model_position(source)?, Value::NULL)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(heap: &mut Heap, values: &[Value], writable: bool) -> Value {
        let fields = heap.alloc_dict().unwrap();
        for (i, &value) in values.iter().enumerate() {
            heap.dict_store(fields, i as u32, Value::int(i as i64), value)
                .unwrap();
        }
        let host = heap.alloc_host(fields, &[], None).unwrap();
        heap.observe_host_properties(
            host,
            if writable { values.len() as u32 } else { 0 },
            if writable { 0 } else { values.len() as u32 },
        )
        .unwrap();
        host
    }
    fn collect(heap: &mut Heap) {
        heap.begin_collection().unwrap();
        while heap.phase() != GcPhase::Idle {
            heap.gc_step(crate::GcBudget::default()).unwrap();
        }
    }

    #[test]
    fn bindings_preserve_permissions_aliases_and_weak_subscriber_lifetimes() {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let source = host(&mut heap, &[Value::int(7)], false);
        let target = host(&mut heap, &[Value::int(0)], true);
        let source_id = PropertyId {
            host: source,
            field: 0,
        };
        let target_id = PropertyId {
            host: target,
            field: 0,
        };
        let reference = heap.alloc_property_ref(source_id, true).unwrap();
        heap.bind_host_property(target_id, reference).unwrap();
        assert_eq!(heap.host_property(target_id).unwrap().as_int(), Some(7));
        assert_eq!(
            heap.write_host_property(target_id, Value::int(8), true)
                .unwrap_err(),
            HeapError::ReadOnly
        );
        assert_eq!(
            heap.require_writable_property(target_id).unwrap_err(),
            HeapError::ReadOnly
        );
        heap.publish_host_property(source_id, Value::int(9))
            .unwrap();
        assert_eq!(heap.host_property(target_id).unwrap().as_int(), Some(9));
        let root = heap.add_root(RootOwner(0), RootKind::Host, target).unwrap();
        collect(&mut heap);
        assert!(
            heap.host_fields(source).is_ok(),
            "binding must retain its source"
        );
        heap.release_root(root).unwrap();
        let source_root = heap.add_root(RootOwner(0), RootKind::Host, source).unwrap();
        heap.begin_collection().unwrap();
        while heap.phase() != GcPhase::Idle {
            heap.publish_host_property(source_id, Value::int(10))
                .unwrap();
            heap.gc_step(crate::GcBudget {
                units: 1,
                ..Default::default()
            })
            .unwrap();
        }
        assert!(
            heap.info(target).is_err(),
            "updates during marking cannot resurrect weak subscribers"
        );
        heap.release_root(source_root).unwrap();
        collect(&mut heap);
        assert_eq!(
            heap.stats().live_objects,
            0,
            "weak reverse edges cannot retain an abandoned graph"
        );
        assert_eq!(heap.stats().charged_bytes, heap.stats().reserved_bytes);
    }

    #[test]
    fn candidate_graph_is_atomic_and_propagation_reuses_storage() {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let source = host(&mut heap, &[Value::int(1)], true);
        let source = PropertyId {
            host: source,
            field: 0,
        };
        let reference = heap.alloc_property_ref(source, true).unwrap();
        let pair = host(&mut heap, &[Value::int(1), Value::int(1)], true);
        let key = heap.key(pair).unwrap();
        static PAIR: HostPropertyValidator =
            HostPropertyValidator::new("test.pair", 1, |heap, host, _, _| {
                let fields = heap.host_fields(host)?;
                let a = heap.dict_entry(fields, 0)?.1.as_int().unwrap();
                let b = heap.dict_entry(fields, 1)?.1.as_int().unwrap();
                if a != b {
                    Err(HeapError::TypeMismatch)
                } else {
                    Ok(())
                }
            });
        heap.metadata_mut(key).unwrap().host_validator = Some(&PAIR);
        for field in 0..2 {
            heap.bind_host_property(PropertyId { host: pair, field }, reference)
                .unwrap();
        }
        let targets = heap.alloc_array(&[pair]).unwrap();
        for _ in 0..127 {
            let target = host(&mut heap, &[Value::int(1)], true);
            heap.bind_host_property(
                PropertyId {
                    host: target,
                    field: 0,
                },
                reference,
            )
            .unwrap();
            heap.array_push(targets, target).unwrap();
        }
        let root = heap
            .add_root(RootOwner(0), RootKind::Host, targets)
            .unwrap();
        // Updating both pair fields must validate against (2,2), never (2,1).
        heap.write_host_property(source, Value::int(2), true)
            .unwrap();
        collect(&mut heap);
        let chunks = heap.stats().chunk_allocations;
        let charged = heap.stats().charged_bytes;
        let started = std::time::Instant::now();
        for i in 0..2000 {
            heap.write_host_property(source, Value::int(i), true)
                .unwrap();
        }
        println!(
            "2000 writes through 129 connected fields: {:?}; zero additional heap chunks",
            started.elapsed()
        );
        assert_eq!(heap.stats().chunk_allocations, chunks);
        assert_eq!(heap.stats().charged_bytes, charged);
        assert_eq!(
            heap.dict_entry(heap.host_fields(pair).unwrap(), 1)
                .unwrap()
                .1
                .as_int(),
            Some(1999)
        );
        heap.retire_host(source.host).unwrap();
        heap.write_host_property(
            PropertyId {
                host: pair,
                field: 0,
            },
            Value::int(1999),
            true,
        )
        .unwrap();
        assert_eq!(
            heap.property_ref(reference).unwrap_err(),
            HeapError::RetiredHost
        );
        heap.release_root(root).unwrap();
        collect(&mut heap);
        assert_eq!(heap.stats().live_objects, 0);
    }
}
