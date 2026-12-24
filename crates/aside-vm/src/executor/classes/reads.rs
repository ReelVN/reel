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
    Method([Value; 3]),
}

/// Logical owners for one admission only; no borrowed storage crosses a yield.
pub(in crate::executor) struct ClassRead {
    storage: FieldStorage,
    work: u64,
}

impl ClassRead {
    pub(in crate::executor) fn storage(&self) -> FieldStorage {
        self.storage
    }
    pub(in crate::executor) fn work(&self) -> u64 {
        self.work
    }
}

struct ReadTarget<'a> {
    receiver: Value,
    receiver_read: ObjectRead<'a>,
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

    pub(in crate::executor) fn class_read_plan(
        &self,
        object: Value,
        name: SymbolId,
        site: Option<(FunctionId, Pc)>,
    ) -> Result<(ClassRead, Option<crate::PropertyId>), FaultKind> {
        let read = self.heap.read_object(object).map_err(heap_fault)?;
        self.class_read_context()
            .class_read_from(object, read, name, site)
    }

    #[inline]
    pub(in crate::executor) fn cached_method(&self, target: &ClassRead) -> Option<Value> {
        let FieldStorage::Method(values) = target.storage else {
            return None;
        };
        self.cached_script(values)
    }

    #[inline]
    pub(in crate::executor) fn class_value(
        &mut self,
        target: ClassRead,
        effects: Effects,
        cached: Option<Value>,
    ) -> Result<Value, FaultKind> {
        let value = match target.storage {
            FieldStorage::InstanceField {
                instance, offset, ..
            } => self.heap.observed_instance_field(instance, offset),
            FieldStorage::StaticCell(cell) => self.heap.observed_cell_value(cell),
            FieldStorage::Method(values) => {
                if effects.0 & Effects::ALLOCATE == 0 {
                    return Err(FaultKind::Effect);
                }
                return self.bind_script(values, cached).map_err(heap_fault);
            }
        };
        value
            .map_err(heap_fault)?
            .ok_or(FaultKind::UninitializedField)
    }
}
