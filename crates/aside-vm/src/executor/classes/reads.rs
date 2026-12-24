//! Class point reads retain validated metadata only during synchronous planning.
use super::*;
use crate::heap::ObjectRead;
mod context;
pub(in crate::executor) use context::ClassReadContext;

#[derive(Clone, Copy)]
pub(in crate::executor) enum FieldStorage {
    InstanceField {
        instance: Value,
        offset: u32,
        contract: Option<(bool, BuiltinType, Option<TypeId>)>,
    },
    StaticCell(Value),
    Method,
}

/// Logical owners for one admission only; no borrowed storage crosses a yield.
pub(in crate::executor) struct ClassRead {
    receiver: Value,
    member: Value,
    storage: FieldStorage,
    work: u64,
    method_cache: Option<(u64, u64)>,
}

impl ClassRead {
    pub(in crate::executor) fn receiver(&self) -> Value {
        self.receiver
    }
    pub(in crate::executor) fn member(&self) -> Value {
        self.member
    }
    pub(in crate::executor) fn storage(&self) -> FieldStorage {
        self.storage
    }
    pub(in crate::executor) fn work(&self) -> u64 {
        self.work
    }
    pub(in crate::executor) fn method_cache(&self) -> Option<(u64, u64)> {
        self.method_cache
    }
}

struct ReadTarget<'a> {
    receiver: Value,
    receiver_read: ObjectRead<'a>,
    member: Value,
    member_read: ObjectRead<'a>,
    work: u64,
}

impl Vm {
    pub(in crate::executor) fn class_read_context(&self) -> ClassReadContext<'_> {
        ClassReadContext {
            heap: &self.heap,
            class_member_hints: &self.class_member_hints,
            class_ic: &self.class_ic,
        }
    }

    pub(super) fn member_find(&self, class: Value, key: i64) -> Result<(Value, u32), HeapError> {
        let members = self.class_slot(class, ClassSlot::Members)?;
        let read = self.heap.read_object(members)?;
        self.class_read_context()
            .member_find_in(read, read.len(), key)
    }

    pub(super) fn member_target(
        &self,
        object: Value,
        name: SymbolId,
    ) -> Result<(Value, Value), FaultKind> {
        let object_read = self.heap.read_object(object).map_err(heap_fault)?;
        let context = self.class_read_context();
        let target = context.read_member_target(object, object_read, name, None)?;
        Ok((target.receiver, target.member))
    }

    pub(super) fn member_storage(
        &self,
        receiver: Value,
        member: Value,
    ) -> Result<FieldStorage, HeapError> {
        let member = self.heap.read_object(member)?;
        let index = member.field(MemberSlot::Offset as u32)?.as_int().unwrap() as u32;
        let receiver_read = self.heap.read_object(receiver)?;
        self.class_read_context()
            .member_storage_from(receiver, receiver_read, member, index)
    }

    pub(in crate::executor) fn class_read_plan(
        &self,
        object: Value,
        name: SymbolId,
        site: Option<(FunctionId, Pc)>,
    ) -> Result<(ClassRead, Option<crate::PropertyId>), FaultKind> {
        let read = self.heap.read_object(object).map_err(heap_fault)?;
        self.class_read_from(object, read, name, site)
    }

    pub(in crate::executor) fn class_read_from(
        &self,
        object: Value,
        read: ObjectRead<'_>,
        name: SymbolId,
        site: Option<(FunctionId, Pc)>,
    ) -> Result<(ClassRead, Option<crate::PropertyId>), FaultKind> {
        self.class_read_context().class_read_from(
            object,
            read,
            name,
            site,
        )
    }

    #[inline(always)]
    pub(super) fn class_method_value(
        &mut self,
        receiver: Value,
        member: Value,
        effects: Effects,
    ) -> Result<Value, FaultKind> {
        let result = self.class_method_value_inner(receiver, member, effects);
        result
    }
    fn class_method_value_inner(
        &mut self,
        receiver: Value,
        member: Value,
        effects: Effects,
    ) -> Result<Value, FaultKind> {
        if effects.0 & Effects::ALLOCATE == 0 {
            return Err(FaultKind::Effect);
        }
        let member = self.heap.read_object(member).map_err(heap_fault)?;
        let owner = member.field(MemberSlot::Owner as u32).map_err(heap_fault)?;
        let index = member
            .field(MemberSlot::Index as u32)
            .map_err(heap_fault)?
            .as_int()
            .unwrap() as u32;
        let closures = self
            .class_slot(owner, ClassSlot::Closures)
            .map_err(heap_fault)?;
        let closure = self.heap.get_field(closures, index).map_err(heap_fault)?;
        let receiver =
            if self.heap.read_object(receiver).map_err(heap_fault)?.kind() == ObjectKind::Class {
                Value::NULL
            } else {
                receiver
            };
        self.bind_script(closure, receiver, owner)
            .map_err(heap_fault)
    }

    pub(super) fn class_cell_value(&mut self, cell: Value) -> Result<Value, FaultKind> {
        self.heap
            .observed_cell_value(cell)
            .map_err(heap_fault)?
            .ok_or(FaultKind::UninitializedField)
    }

    pub(in crate::executor) fn execute_class_read(
        &mut self,
        s: &mut ScriptFrame,
        target: ClassRead,
        dest: Reg,
        next: Pc,
    ) -> Result<bool, FaultKind> {
        let value = match target.storage {
            FieldStorage::InstanceField {
                instance, offset, ..
            } => self
                .heap
                .observed_instance_field(instance, offset)
                .map_err(heap_fault)?
                .ok_or(FaultKind::UninitializedField)?,
            FieldStorage::StaticCell(cell) => self.class_cell_value(cell)?,
            FieldStorage::Method => {
                self.class_method_value(target.receiver, target.member, s.effects)?
            }
        };
        self.write(s.regs, dest, value)?;
        s.pc = next;
        Ok(true)
    }
}
