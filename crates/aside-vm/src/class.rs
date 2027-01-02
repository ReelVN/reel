//! One traced layout shared by execution, model copying and property access.
use crate::{
    CellContract, Heap, HeapError, ObjectKind, Value,
    bytecode::{BuiltinType, SymbolId, TypeDef, TypeId},
    payload::Payload,
};

#[derive(Clone, Copy)]
#[repr(u32)]
pub(crate) enum ClassSlot {
    Base,
    Function,
    Definition,
    Members,
    Fields,
    Statics,
    Closures,
    Types,
    State,
}
// The traced Class is the canonical layout, including all inherited fields.
#[derive(Clone, Copy)]
pub(crate) struct ShapeId(pub(crate) crate::slots::ObjRef);

impl ShapeId {
    #[inline]
    pub(crate) fn class(self) -> Value {
        use slotmap::Key;
        Value::object(self.0.data().as_ffi())
    }
}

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
#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(u8)]
pub(crate) enum State {
    Constructing,
    Ready,
    Failed,
}

impl Heap {
    pub(crate) fn alloc_instance(
        &mut self,
        class: Value,
        field_count: u32,
        state: State,
    ) -> Result<Value, HeapError> {
        let shape = ShapeId(self.key(class)?);
        if self.object(shape.0)?.kind != ObjectKind::Class {
            return Err(HeapError::WrongKind);
        }
        self.ensure_object_slot()?;
        let bytes = crate::payload::Values::allocation_bytes(u64::from(field_count));
        self.ensure_bytes(bytes)?;
        let mut fields = Vec::new();
        fields
            .try_reserve_exact(field_count as usize)
            .map_err(|_| HeapError::AllocationFailure)?;
        fields.resize(field_count as usize, Value::UNINIT);
        let payload = Payload::Instance {
            shape,
            state,
            fields: fields.into_boxed_slice(),
        };
        Ok(self.allocate(ObjectKind::Instance, payload, None, bytes))
    }

    pub(crate) fn instance_initializers(&self, instance: Value) -> Result<Value, HeapError> {
        Ok(self
            .object(self.key(instance)?)?
            .extras(&self.changes)
            .initializers)
    }

    pub(crate) fn set_initializers(
        &mut self,
        instance: Value,
        calls: Value,
    ) -> Result<(), HeapError> {
        self.root_insertion_barrier(calls)?;
        let key = self.key(instance)?;
        self.metadata_mut(key)?.initializers = calls;
        Ok(())
    }

    pub(crate) fn set_instance_state(
        &mut self,
        instance: Value,
        next: State,
    ) -> Result<(), HeapError> {
        let key = self.key(instance)?;
        let object = self.begin_write(key, false)?;
        let Payload::Instance { state, .. } = &mut object.payload else {
            return Err(HeapError::WrongKind);
        };
        *state = next;
        if !self.instance_initializers(instance)?.same_bits(Value::NULL) {
            self.metadata_mut(key)?.initializers = Value::NULL;
        }
        Ok(())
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

    /// Return the canonical `module::Name` identity of a named class, if any.
    pub fn class_name(&self, class: Value) -> Result<Option<String>, HeapError> {
        if self.object(self.key(class)?)?.kind != ObjectKind::Class {
            return Err(HeapError::WrongKind);
        }
        let Some(function) = self.get_field(class, ClassSlot::Function as u32)?.as_int() else {
            return Ok(None);
        };
        let Some(descriptor) = self
            .get_field(class, ClassSlot::Definition as u32)?
            .as_int()
        else {
            return Ok(None);
        };
        let Some(code) = self.code.as_ref() else {
            return Ok(None);
        };
        let p = code.package();
        let Some(nominal) = p.functions[function as usize].classes[descriptor as usize].nominal
        else {
            return Ok(None);
        };
        let TypeDef::Named { module, name, .. } = p.types[nominal.index()] else {
            return Ok(None);
        };
        Ok(Some(format!(
            "{}::{}",
            p.symbols[p.modules[module.index()].path.index()],
            p.symbols[name.index()]
        )))
    }

    /// Return the canonical `module::Name` identity of an instance's class, if named.
    pub fn instance_class_name(&self, instance: Value) -> Result<Option<String>, HeapError> {
        let (class, _) = self.instance_data(instance)?;
        self.class_name(class)
    }

    /// Look up an instance data field index by name on a Class value.
    pub fn class_field_index(&self, class: Value, name: &str) -> Result<Option<u32>, HeapError> {
        if self.object(self.key(class)?)?.kind != ObjectKind::Class {
            return Err(HeapError::WrongKind);
        }
        let layout = self.get_field(class, ClassSlot::Fields as u32)?;
        let count = self.sequence_len(layout)?;
        let code = self.code.as_ref().ok_or(HeapError::WrongKind)?;
        for index in 0..count {
            let member = self.get_field(layout, index)?;
            let key = self
                .get_field(member, MemberSlot::Key as u32)?
                .as_int()
                .unwrap();
            let symbol = SymbolId((key / 2) as u32);
            if code.package().symbols[symbol.index()] == name {
                return Ok(Some(index));
            }
        }
        Ok(None)
    }

    /// Allocate a Ready instance of a Class with uninitialized field slots for host materialization.
    pub fn alloc_ready_instance(&mut self, class: Value) -> Result<Value, HeapError> {
        if self.object(self.key(class)?)?.kind != ObjectKind::Class {
            return Err(HeapError::WrongKind);
        }
        let layout = self.get_field(class, ClassSlot::Fields as u32)?;
        let count = self.sequence_len(layout)?;
        self.alloc_instance(class, count, State::Ready)
    }

    /// Store one field of a newly materialized instance before dependent values are sealed.
    pub fn init_instance_field(
        &mut self,
        instance: Value,
        index: u32,
        value: Value,
    ) -> Result<(), HeapError> {
        let read = self.read_object(instance)?;
        if read.kind() != ObjectKind::Instance {
            return Err(HeapError::WrongKind);
        }
        if !read.field(index)?.is_uninit() {
            return Err(HeapError::AlreadyInitialized);
        }
        self.store_instance_field_value(instance, index, value)
    }

    /// Verify every data field on a materialized instance is initialized and matches its contract.
    pub fn validate_instance_fields(&self, instance: Value) -> Result<(), HeapError> {
        let (_, count) = self.instance_data(instance)?;
        for index in 0..count {
            if !self.instance_field_initialized(instance, index)? {
                return Err(HeapError::UninitializedField);
            }
            let value = self.instance_field_value(instance, index)?;
            let contract = self.instance_field_contract(instance, index)?;
            if !self.accepts_builtin(contract.ty, value)? {
                return Err(HeapError::TypeMismatch);
            }
        }
        Ok(())
    }

    /// Append method and field-initializer IDs and the static field cells of a class
    /// and its bases. The caller keeps the class alive while inspecting the cells.
    pub fn class_dependencies(
        &self,
        mut class: Value,
        functions: &mut Vec<crate::bytecode::FunctionId>,
        statics: &mut Vec<Value>,
    ) -> Result<(), HeapError> {
        let Some(code) = self.code.as_ref() else {
            return Ok(());
        };
        let p = code.package();
        while !class.same_bits(Value::NULL) {
            if self.object(self.key(class)?)?.kind != ObjectKind::Class {
                return Err(HeapError::WrongKind);
            }
            if let (Some(function), Some(descriptor)) = (
                self.get_field(class, ClassSlot::Function as u32)?.as_int(),
                self.get_field(class, ClassSlot::Definition as u32)?
                    .as_int(),
            ) {
                let desc = &p.functions[function as usize].classes[descriptor as usize];
                functions.extend(desc.methods.iter().map(|method| method.function));
                let fields = self.get_field(class, ClassSlot::Statics as u32)?;
                for (index, field) in desc.fields.iter().enumerate() {
                    if let Some(init) = field.initializer {
                        functions.push(init);
                    }
                    if field.is_static {
                        statics.push(self.get_field(fields, index as u32)?);
                    }
                }
            }
            class = self.get_field(class, ClassSlot::Base as u32)?;
        }
        Ok(())
    }

    /// Read an initialized instance field directly (respecting any active property proposal).
    pub fn instance_field_value(&self, instance: Value, index: u32) -> Result<Value, HeapError> {
        let read = self.read_object(instance)?;
        if read.kind() != ObjectKind::Instance {
            return Err(HeapError::WrongKind);
        }
        let stored = read.field(index)?;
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
        Ok(!read.field(index)?.is_uninit())
    }

    /// Whether the heap object is an Instance adopted by an observable model.
    pub fn is_model_instance(&self, value: Value) -> Result<bool, HeapError> {
        let object = self.object(self.key(value)?)?;
        Ok(object.kind == ObjectKind::Instance && object.model())
    }

    /// Store precomputed field contracts on a finished Class object.
    pub(crate) fn set_class_fields(
        &mut self,
        class: Value,
        contracts: Box<[CellContract]>,
        has_initializers: bool,
    ) -> Result<(), HeapError> {
        let key = self.key(class)?;
        let old = self
            .metadata_mut(key)?
            .class_fields
            .as_deref()
            .map_or(0, std::mem::size_of_val);
        self.charge_delta(old as u64, std::mem::size_of_val(&*contracts) as u64)?;
        let extras = self
            .objects
            .get_mut(key)
            .unwrap()
            .extras_mut(&mut self.changes);
        extras.class_fields = Some(contracts);
        extras.class_has_initializers = has_initializers;
        Ok(())
    }

    pub(crate) fn class_has_initializers(&self, class: Value) -> Result<bool, HeapError> {
        let obj = self.object(self.key(class)?)?;
        let extras = obj.extras(&self.changes);
        if extras.class_fields.is_some() {
            return Ok(extras.class_has_initializers);
        }
        Ok(true)
    }

    /// Look up the CellContract for an instance's field `index`.
    /// O(1) when the class has cached field contracts.
    pub(crate) fn class_field_contract(
        &self,
        class: Value,
        index: u32,
    ) -> Result<CellContract, HeapError> {
        let obj = self.object(self.key(class)?)?;
        if let Some(fields) = obj.extras(&self.changes).class_fields.as_deref() {
            return fields
                .get(index as usize)
                .copied()
                .ok_or(HeapError::OutOfBounds);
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
        let Some(function) = self.get_field(owner, ClassSlot::Function as u32)?.as_int() else {
            return Ok(CellContract::untyped_mutable());
        };
        let Some(descriptor) = self
            .get_field(owner, ClassSlot::Definition as u32)?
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
        let desc = &func.classes[descriptor as usize];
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

    /// Read a field's declared type and mutability, including inherited fields.
    pub fn instance_field_contract(
        &self,
        instance: Value,
        index: u32,
    ) -> Result<CellContract, HeapError> {
        let class = self.read_object(instance)?.instance_class()?;
        self.class_field_contract(class, index)
    }

    /// Read an initialized instance field and record its reactive dependency if evaluating.
    pub(crate) fn peek_instance_field(
        &self,
        instance: Value,
        index: u32,
    ) -> Result<Option<Value>, HeapError> {
        let read = self.read_object(instance)?;
        let stored = read.field(index)?;
        if stored.is_uninit() {
            return Ok(None);
        }
        Ok(Some(
            self.proposed_property(instance, index).unwrap_or(stored),
        ))
    }

    pub(crate) fn observed_instance_field(
        &mut self,
        instance: Value,
        index: u32,
    ) -> Result<Option<Value>, HeapError> {
        let read = self.read_object(instance)?;
        let stored = read.field(index)?;
        if stored.is_uninit() {
            return Ok(None);
        }
        if self.reactive_evaluating() {
            self.observe_read(instance, Some(index))?;
        }
        Ok(Some(
            self.proposed_property(instance, index).unwrap_or(stored),
        ))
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
        if !read.field(index)?.is_uninit() {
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
        if read.field(index)?.is_uninit() {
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
        let object = self.object(key)?;
        if index >= object.payload.len() {
            return Err(HeapError::OutOfBounds);
        }
        let is_model = object.model();
        if is_model {
            self.adopt_model_value(instance, value)?;
        }
        self.store_field_slot(key, index, value)?;
        if is_model {
            self.invalidate_reactive(instance, Some(index))?;
        }
        Ok(())
    }

    /// Return the class and field count of a fully constructed instance.
    pub fn instance_data(&self, instance: Value) -> Result<(Value, u32), HeapError> {
        let read = self.read_object(instance)?;
        match read.construction_state()? {
            State::Ready => Ok((read.instance_class()?, read.len())),
            State::Failed => Err(HeapError::ConstructionFailed),
            State::Constructing => Err(HeapError::UninitializedCell),
        }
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
    let class = heap.read_object(value)?.instance_class()?;
    let types = heap.get_field(class, ClassSlot::Types as u32)?;
    let bits = heap.get_field(types, ty.0 / 32)?.as_int().unwrap();
    Ok(bits & (1i64 << (ty.0 % 32)) != 0)
}
