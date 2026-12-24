//! Initialization-aware language cells share the storage/GC Cell object kind.
use crate::bytecode::{BuiltinType, ModuleId, TypeId};
use crate::payload::Payload;
use crate::{Heap, HeapError, ObjectKind, Value, ValueTag};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CellContract {
    pub mutable: bool,
    pub ty: BuiltinType,
    /// None denotes a standalone heap contract without a bytecode type identity.
    pub type_id: Option<TypeId>,
    pub module: ModuleId,
    pub code_version: u64,
    pub module_version: u64,
}
impl CellContract {
    pub const fn untyped_mutable() -> Self {
        Self {
            mutable: true,
            ty: BuiltinType::Any,
            type_id: None,
            module: ModuleId(0),
            code_version: 0,
            module_version: 0,
        }
    }
}
#[derive(Clone, Copy, Debug)]
pub struct CellInfo {
    pub initialized: bool,
    pub contract: CellContract,
}
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(crate) struct OpenSlot {
    pub task: u32,
    pub reg: u32,
    pub slot: u32,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct CellState {
    /// Owner task slot and stack offset, restored with the owning task.
    pub open: Option<OpenSlot>,
    pub value: Option<Value>,
    pub contract: CellContract,
}
pub(crate) const CELL_BYTES: u64 = size_of::<CellState>() as u64;

impl Heap {
    /// Shared builtin value contract for script bindings and host properties.
    #[inline]
    pub fn accepts_builtin(&self, ty: BuiltinType, value: Value) -> Result<bool, HeapError> {
        use BuiltinType::*;
        let tag = value.tag();
        Ok(match ty {
            Any => {
                self.validate_value(value)?;
                true
            }
            Null => tag == ValueTag::Null,
            Bool => tag == ValueTag::Bool,
            Int => tag == ValueTag::Int,
            Float => tag == ValueTag::Float,
            _ if tag != ValueTag::Object => false,
            _ => {
                let kind = self.read_object(value)?.kind();
                matches!(
                    (ty, kind),
                    (String, ObjectKind::String)
                        | (Bytes, ObjectKind::Bytes)
                        | (Array, ObjectKind::Array)
                        | (Dict, ObjectKind::Dict)
                        | (Tuple, ObjectKind::Tuple)
                        | (Class, ObjectKind::Class)
                        | (Instance, ObjectKind::Instance)
                        | (Closure, ObjectKind::Closure)
                        | (Closure, ObjectKind::BoundBuiltin)
                        | (Closure, ObjectKind::BoundNative)
                        | (Closure, ObjectKind::BoundScript)
                        | (Generator, ObjectKind::Generator)
                        | (Thread, ObjectKind::Thread)
                        | (Future, ObjectKind::Future)
                        | (WeakRef, ObjectKind::WeakRef)
                        | (PropertyRef, ObjectKind::PropertyRef)
                )
            }
        })
    }
    /// Allocate an initialized mutable cell with no script type constraint.
    pub fn alloc_cell(&mut self, value: Value) -> Result<Value, HeapError> {
        self.validate_value(value)?;
        self.allocate_cell(CellContract::untyped_mutable(), Some(value))
    }

    /// Allocate a script cell that must be initialized before its first read.
    pub fn alloc_language_cell(&mut self, contract: CellContract) -> Result<Value, HeapError> {
        self.allocate_cell(contract, None)
    }

    fn allocate_cell(
        &mut self,
        contract: CellContract,
        value: Option<Value>,
    ) -> Result<Value, HeapError> {
        self.ensure_object_slot()?;
        self.ensure_bytes(CELL_BYTES)?;
        if let Some(value) = value {
            self.shade(value);
        }
        Ok(self.allocate(
            ObjectKind::Cell,
            Payload::Cell(Box::new(CellState {
                open: None,
                value,
                contract,
            })),
            None,
            CELL_BYTES,
        ))
    }
    pub(crate) fn cell_slot(&self, cell: Value) -> Result<Option<OpenSlot>, HeapError> {
        let Payload::Cell(state) = &self.object(self.key(cell)?)?.payload else {
            return Err(HeapError::WrongKind);
        };
        Ok(state.open)
    }

    pub(crate) fn open_cell(&mut self, cell: Value, location: OpenSlot) -> Result<(), HeapError> {
        let key = self.key(cell)?;
        let Payload::Cell(state) = &mut self
            .objects
            .get_mut(key)
            .ok_or(HeapError::WrongKind)?
            .payload
        else {
            return Err(HeapError::WrongKind);
        };
        if state.open.is_some() || state.value.is_some() {
            return Err(HeapError::AlreadyInitialized);
        }
        state.open = Some(location);
        Ok(())
    }

    pub(crate) fn close_cell(&mut self, cell: Value, value: Value) -> Result<(), HeapError> {
        let key = self.key(cell)?;
        if !value.is_uninit() {
            self.shade(value);
        }
        let obj = self.objects.get_mut(key).expect("live open cell");
        let Payload::Cell(state) = &mut obj.payload else {
            return Err(HeapError::WrongKind);
        };
        state.open = None;
        state.value = (!value.is_uninit()).then_some(value);
        self.changes.record_content_write(key, obj);
        Ok(())
    }

    pub fn cell_info(&self, cell: Value) -> Result<CellInfo, HeapError> {
        let Payload::Cell(state) = &self.object(self.key(cell)?)?.payload else {
            return Err(HeapError::WrongKind);
        };
        Ok(CellInfo {
            initialized: state.value.is_some(),
            contract: state.contract,
        })
    }
    pub fn cell_read(&self, cell: Value) -> Result<Value, HeapError> {
        let stored = self.cell_value(cell)?;
        let proposed = self.proposed_property(cell, 0);
        // A proposal never makes an uninitialized stored Cell readable.
        let stored = stored.ok_or(HeapError::UninitializedCell)?;
        Ok(proposed.unwrap_or(stored))
    }
    /// Read an initialized language field and record its semantic dependency.
    /// An uninitialized Cell returns `None` before observation. Observation can
    /// grow its dependency buffer, but cannot run script or collect the heap;
    /// the original Cell edge retains the copied value throughout this call.
    pub(crate) fn observed_cell_value(&mut self, cell: Value) -> Result<Option<Value>, HeapError> {
        let Some(stored) = self.cell_value(cell)? else {
            return Ok(None);
        };
        self.observe_read(cell, Some(0))?;
        Ok(Some(self.proposed_property(cell, 0).unwrap_or(stored)))
    }
    fn cell_value(&self, cell: Value) -> Result<Option<Value>, HeapError> {
        let Payload::Cell(state) = &self.object(self.key(cell)?)?.payload else {
            return Err(HeapError::WrongKind);
        };
        Ok(state.value)
    }
    fn cell_publish(
        &mut self,
        cell: Value,
        value: Value,
        initialize: bool,
    ) -> Result<(), HeapError> {
        let key = self.key(cell)?;
        let Payload::Cell(state) = &self.object(key)?.payload else {
            return Err(HeapError::WrongKind);
        };
        if initialize && (state.open.is_some() || state.value.is_some()) {
            return Err(HeapError::AlreadyInitialized);
        }
        if !initialize {
            if state.value.is_none() {
                return Err(HeapError::UninitializedCell);
            }
            if !state.contract.mutable {
                return Err(HeapError::ReadOnly);
            }
            if self.is_model_cell(cell)? {
                return self.write_host_property(
                    crate::PropertyId {
                        host: cell,
                        field: 0,
                    },
                    value,
                    true,
                );
            }
        }
        if !self.accepts_builtin(state.contract.ty, value)? {
            return Err(HeapError::TypeMismatch);
        }
        self.store_cell_value(cell, value)
    }

    /// Commit only after language-cell or complete property-graph validation.
    pub(crate) fn store_cell_value(&mut self, cell: Value, value: Value) -> Result<(), HeapError> {
        let key = self.key(cell)?;
        self.root_insertion_barrier(value)?;
        let obj = self.objects.get_mut(key).unwrap();
        let Payload::Cell(state) = &mut obj.payload else {
            unreachable!()
        };
        state.value = Some(value);
        self.changes.record_content_write(key, obj);
        if obj.model {
            self.invalidate_reactive(cell, Some(0))?;
        }
        Ok(())
    }
    pub fn cell_initialize(&mut self, cell: Value, value: Value) -> Result<(), HeapError> {
        self.cell_publish(cell, value, true)
    }
    pub fn cell_write(&mut self, cell: Value, value: Value) -> Result<(), HeapError> {
        self.cell_publish(cell, value, false)
    }
}
