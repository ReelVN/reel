//! One traced layout shared by execution, model copying and property access.
use crate::{
    CellContract, Heap, HeapError, ObjectKind, Value,
    bytecode::{BuiltinType, Descriptor, SymbolId, TypeDef, TypeId},
    payload::Payload,
};

#[derive(Clone, Copy)]
#[repr(u32)]
pub(crate) enum ClassSlot {
    Base,
    Function,
    Descriptor,
    Members,
    Fields,
    Statics,
    Closures,
    Types,
    State,
}
#[derive(Clone, Copy)]
#[repr(u32)]
pub(crate) enum InstanceSlot {
    Class = 0,
    State = 1,
    Initializers = 2,
}
/// Flat Instance values layout: `[class, state, initializers, field_0, ..., field_{n-1}]`.
pub(crate) const INSTANCE_HEADER_LEN: u32 = 3;

#[derive(Clone, Copy)]
#[repr(u32)]
pub(crate) enum MemberSlot {
    Key,
    Owner,
    Index,
    Offset,
    Method,
}

/// A borrowed data-field name and its current value on an Instance.
pub struct InstanceField<'a> {
    pub name: &'a str,
    pub symbol: SymbolId,
    pub value: Value,
}
#[derive(Clone, Copy, PartialEq)]
#[repr(i64)]
pub(crate) enum State {
    Constructing,
    Ready,
    Failed,
}

impl Heap {
    /// Allocate a flat Instance directly with `[class, state, NULL, UNINIT * field_count]`.
    pub(crate) fn alloc_instance(
        &mut self,
        class: Value,
        field_count: u32,
        state: State,
    ) -> Result<Value, HeapError> {
        self.validate_value(class)?;
        self.ensure_object_slot()?;
        let total = u64::from(INSTANCE_HEADER_LEN) + u64::from(field_count);
        let bytes = crate::payload::Values::allocation_bytes(total);
        self.ensure_bytes(bytes)?;
        if self.gc.phase == crate::GcPhase::Mark {
            self.shade(class);
        }
        let mut values = crate::payload::Values::with_capacity(total as usize);
        values.extend_from_slice(&[class, Value::int(state as i64), Value::NULL]);
        values.extend_repeated(Value::UNINIT, field_count as usize);
        Ok(self.allocate(ObjectKind::Instance, Payload::Values(values), None, bytes))
    }

    /// Count data fields, including inherited fields, of a completed instance.
    pub fn instance_field_count(&self, instance: Value) -> Result<u32, HeapError> {
        let (_, count) = self.instance_data(instance)?;
        Ok(count)
    }

    /// Read the fixed field layout and current value without allocating or invoking script methods.
    pub fn instance_field(
        &self,
        instance: Value,
        index: u32,
    ) -> Result<InstanceField<'_>, HeapError> {
        let (class, count) = self.instance_data(instance)?;
        if index >= count {
            return Err(HeapError::OutOfBounds);
        }
        let layout = self.get_field(class, ClassSlot::Fields as u32)?;
        let member = self.get_field(layout, index)?;
        let key = self
            .get_field(member, MemberSlot::Key as u32)?
            .as_int()
            .unwrap();
        let symbol = SymbolId((key / 2) as u32);
        let code = self.code.as_ref().ok_or(HeapError::WrongKind)?;
        let value = self.instance_field_value(instance, index)?;
        Ok(InstanceField {
            name: &code.package().symbols[symbol.index()],
            symbol,
            value,
        })
    }

    /// Read an initialized instance field directly (respecting any active property proposal).
    pub fn instance_field_value(&self, instance: Value, index: u32) -> Result<Value, HeapError> {
        let read = self.read_object(instance)?;
        if read.kind() != ObjectKind::Instance {
            return Err(HeapError::WrongKind);
        }
        let stored = read.field(INSTANCE_HEADER_LEN + index)?;
        if stored.is_uninit() {
            return Err(HeapError::UninitializedField);
        }
        Ok(self.proposed_property(instance, index).unwrap_or(stored))
    }

    /// Check whether an instance field slot has been initialized.
    pub(crate) fn instance_field_initialized(
        &self,
        instance: Value,
        index: u32,
    ) -> Result<bool, HeapError> {
        let read = self.read_object(instance)?;
        if read.kind() != ObjectKind::Instance {
            return Err(HeapError::WrongKind);
        }
        Ok(!read.field(INSTANCE_HEADER_LEN + index)?.is_uninit())
    }

    /// Whether the heap object is an Instance adopted by an observable model.
    pub fn is_model_instance(&self, value: Value) -> Result<bool, HeapError> {
        let object = self.object(self.key(value)?)?;
        Ok(object.kind == ObjectKind::Instance && object.model)
    }

    /// Store precomputed field contracts on a finished Class object.
    pub(crate) fn set_class_fields(
        &mut self,
        class: Value,
        contracts: Box<[CellContract]>,
        has_initializers: bool,
    ) -> Result<(), HeapError> {
        let key = self.key(class)?;
        let obj = self.objects.get_mut(key).unwrap();
        let extras = obj.extras_mut();
        extras.class_fields = Some(contracts);
        extras.class_has_initializers = has_initializers;
        Ok(())
    }

    pub(crate) fn class_has_initializers(&self, class: Value) -> Result<bool, HeapError> {
        let obj = self.object(self.key(class)?)?;
        if let Some(extras) = obj.extras.as_deref()
            && extras.class_fields.is_some()
        {
            return Ok(extras.class_has_initializers);
        }
        Ok(true)
    }

    /// Look up the CellContract for an instance's field `index`.
    /// O(1) when the Class cached its field contracts; falls back to the Class descriptor
    /// for snapshots or synthetic test classes.
    pub(crate) fn class_field_contract(
        &self,
        class: Value,
        index: u32,
    ) -> Result<CellContract, HeapError> {
        let obj = self.object(self.key(class)?)?;
        if let Some(extras) = obj.extras.as_deref()
            && let Some(fields) = extras.class_fields.as_deref()
        {
            return fields.get(index as usize).copied().ok_or(HeapError::OutOfBounds);
        }
        let layout = self.get_field(class, ClassSlot::Fields as u32)?;
        if layout.same_bits(Value::NULL) {
            return Ok(CellContract::untyped_mutable());
        }
        let member = self.get_field(layout, index)?;
        if self.read_object(member)?.kind() != ObjectKind::Tuple {
            return Ok(CellContract::untyped_mutable());
        }
        let owner = self.get_field(member, MemberSlot::Owner as u32)?;
        let Some(function) = self
            .get_field(owner, ClassSlot::Function as u32)?
            .as_int()
        else {
            return Ok(CellContract::untyped_mutable());
        };
        let Some(descriptor) = self
            .get_field(owner, ClassSlot::Descriptor as u32)?
            .as_int()
        else {
            return Ok(CellContract::untyped_mutable());
        };
        let field_index = self
            .get_field(member, MemberSlot::Index as u32)?
            .as_int()
            .ok_or(HeapError::WrongKind)? as usize;
        let Some(code) = &self.code else {
            return Ok(CellContract::untyped_mutable());
        };
        let package = code.package();
        let func = &package.functions[function as usize];
        let Descriptor::Class(desc) = &func.descriptors[descriptor as usize] else {
            return Err(HeapError::WrongKind);
        };
        let field = desc.fields.get(field_index).ok_or(HeapError::OutOfBounds)?;
        let kind = match package.types[field.ty.index()] {
            TypeDef::Builtin(kind) => kind,
            _ => BuiltinType::Any,
        };
        Ok(CellContract {
            mutable: field.mutable,
            ty: kind,
            type_id: Some(field.ty),
            module: func.module,
            code_version: package.content_version,
            module_version: package.content_version,
        })
    }

    pub(crate) fn instance_field_contract(
        &self,
        instance: Value,
        index: u32,
    ) -> Result<CellContract, HeapError> {
        let class = self.get_field(instance, InstanceSlot::Class as u32)?;
        self.class_field_contract(class, index)
    }

    /// Read an initialized instance field and record its reactive dependency if evaluating.
    pub(crate) fn observed_instance_field(
        &mut self,
        instance: Value,
        index: u32,
    ) -> Result<Option<Value>, HeapError> {
        let key = self.key(instance)?;
        let obj = self.object(key)?;
        if obj.kind != ObjectKind::Instance {
            return Err(HeapError::WrongKind);
        }
        let Payload::Values(values) = &obj.payload else {
            return Err(HeapError::WrongKind);
        };
        let stored = values
            .get(INSTANCE_HEADER_LEN + index)
            .ok_or(HeapError::OutOfBounds)?;
        if stored.is_uninit() {
            return Ok(None);
        }
        if self.reactive_evaluating() {
            self.observe_read(instance, Some(index))?;
        }
        Ok(Some(self.proposed_property(instance, index).unwrap_or(stored)))
    }

    /// Write an instance field during initial construction (allows writing immutable fields once).
    pub(crate) fn initialize_instance_field(
        &mut self,
        instance: Value,
        index: u32,
        value: Value,
    ) -> Result<(), HeapError> {
        let read = self.read_object(instance)?;
        if read.kind() != ObjectKind::Instance {
            return Err(HeapError::WrongKind);
        }
        if !read.field(INSTANCE_HEADER_LEN + index)?.is_uninit() {
            return Err(HeapError::AlreadyInitialized);
        }
        let contract = self.instance_field_contract(instance, index)?;
        if !self.accepts_builtin(contract.ty, value)? {
            return Err(HeapError::TypeMismatch);
        }
        self.store_instance_field_value(instance, index, value)
    }

    /// Write an already-initialized mutable instance field, preserving model property semantics.
    pub fn instance_field_write(
        &mut self,
        instance: Value,
        index: u32,
        value: Value,
    ) -> Result<(), HeapError> {
        let read = self.read_object(instance)?;
        if read.kind() != ObjectKind::Instance {
            return Err(HeapError::WrongKind);
        }
        if read.field(INSTANCE_HEADER_LEN + index)?.is_uninit() {
            return Err(HeapError::UninitializedField);
        }
        let contract = self.instance_field_contract(instance, index)?;
        if !contract.mutable {
            return Err(HeapError::ReadOnly);
        }
        if read.is_model() {
            return self.write_host_property(
                crate::PropertyId {
                    host: instance,
                    field: index,
                },
                value,
                true,
            );
        }
        if !self.accepts_builtin(contract.ty, value)? {
            return Err(HeapError::TypeMismatch);
        }
        self.store_instance_field_value(instance, index, value)
    }

    /// Commit an already-validated value directly into an instance field slot.
    pub(crate) fn store_instance_field_value(
        &mut self,
        instance: Value,
        index: u32,
        value: Value,
    ) -> Result<(), HeapError> {
        let key = self.key(instance)?;
        let is_model = self.object(key)?.model;
        if is_model {
            self.adopt_model_value(instance, value)?;
        }
        self.root_insertion_barrier(value)?;
        let obj = self.objects.get_mut(key).unwrap();
        let Payload::Values(values) = &mut obj.payload else {
            unreachable!()
        };
        let slot = INSTANCE_HEADER_LEN + index;
        if slot >= values.len {
            return Err(HeapError::OutOfBounds);
        }
        values.set(slot, value);
        self.changes.record_content_write(key, obj);
        if obj.model {
            self.invalidate_reactive(instance, Some(index))?;
        }
        Ok(())
    }

    /// Fast direct write for an already-checked non-model mutable instance field.
    #[inline]
    pub(crate) fn write_plain_instance_field(
        &mut self,
        instance: Value,
        index: u32,
        value: Value,
    ) -> Result<(), HeapError> {
        let key = self.key(instance)?;
        self.root_insertion_barrier(value)?;
        let obj = self.objects.get_mut(key).unwrap();
        let Payload::Values(values) = &mut obj.payload else {
            unreachable!()
        };
        values.set(INSTANCE_HEADER_LEN + index, value);
        self.changes.record_content_write(key, obj);
        Ok(())
    }

    pub(crate) fn instance_data(&self, instance: Value) -> Result<(Value, u32), HeapError> {
        let instance_read = self.read_object(instance)?;
        if instance_read.kind() != ObjectKind::Instance {
            return Err(HeapError::WrongKind);
        }
        match instance_read.field(InstanceSlot::State as u32)?.as_int() {
            Some(state) if state == State::Ready as i64 => {}
            Some(state) if state == State::Failed as i64 => {
                return Err(HeapError::ConstructionFailed);
            }
            _ => return Err(HeapError::UninitializedCell),
        }
        let len = instance_read.len();
        if len < INSTANCE_HEADER_LEN {
            return Err(HeapError::WrongKind);
        }
        Ok((
            instance_read.field(InstanceSlot::Class as u32)?,
            len - INSTANCE_HEADER_LEN,
        ))
    }
}

pub(crate) fn accepts_nominal(heap: &Heap, value: Value, ty: TypeId) -> Result<bool, HeapError> {
    if value.tag() != crate::ValueTag::Object {
        return Ok(false);
    }
    match heap.read_object(value)?.kind() {
        ObjectKind::Host => return heap.accepts_host_nominal(value, ty),
        ObjectKind::Instance => {}
        _ => return Ok(false),
    }
    if heap
        .code
        .as_ref()
        .is_some_and(|code| code.checks.host_types.contains(ty))
    {
        return Ok(false);
    }
    let class = heap.get_field(value, InstanceSlot::Class as u32)?;
    let types = heap.get_field(class, ClassSlot::Types as u32)?;
    let bits = heap.get_field(types, ty.0 / 64)?.as_int().unwrap();
    Ok(bits & (1i64 << (ty.0 % 64)) != 0)
}
