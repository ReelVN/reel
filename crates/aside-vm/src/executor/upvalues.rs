//! Open cells point into the owning task's stack by offset. The register
//! contains a handle and may be reused independently of the captured value.
use super::*;

impl Vm {
    /// Each open local contributes one value above the active frame windows.
    #[inline]
    pub(super) fn upvalue_work(&self, frame: &ScriptFrame) -> u64 {
        if self.active.open.is_empty() || frame.generator {
            return 0;
        }
        let top = (frame.regs.base + frame.regs.len).max(frame.env.base + frame.env.len);
        (self.active.stack.len() - top as usize) as u64
    }

    pub(super) fn open_binding(
        &mut self,
        reg: u32,
        contract: CellContract,
    ) -> Result<(), HeapError> {
        // Stack slots and open cells have the same order. Rebinding a
        // loop variable closes the previous iteration even on an early exit.
        self.close_upvalues(reg)?;
        if self.active.stack.len() >= self.limits.max_stack_values as usize {
            return Err(HeapError::WindowCapacity);
        }
        let slot = self.active.stack.len() as u32;
        let cell = self.heap.alloc_language_cell(contract)?;
        self.heap.open_cell(
            cell,
            crate::cell::OpenSlot {
                task: self.heap.active_slot as u32,
                reg,
                slot,
            },
        )?;
        self.active.open.push(cell);
        self.active.stack.push(Value::UNINIT);
        self.active.stack[reg as usize] = cell;
        Ok(())
    }

    #[inline]
    pub(super) fn close_upvalues(&mut self, base: u32) -> Result<(), HeapError> {
        while let Some(&cell) = self.active.open.last() {
            let location = self.heap.cell_slot(cell)?.expect("open upvalue");
            if location.reg < base {
                break;
            }
            self.heap
                .close_cell(cell, self.active.stack[location.slot as usize])?;
            self.active.open.pop();
            self.active.stack.truncate(location.slot as usize);
        }
        Ok(())
    }

    #[inline]
    pub(super) fn read_upvalue(&self, cell: Value) -> Result<Value, HeapError> {
        let Some(location) = self.heap.cell_slot(cell)? else {
            return self.heap.cell_read(cell);
        };
        let task = self
            .task_at(location.task as usize)
            .expect("open binding owns a task");
        let value = task.stack[location.slot as usize];
        if value.is_uninit() {
            Err(HeapError::UninitializedCell)
        } else {
            Ok(value)
        }
    }

    pub(super) fn store_upvalue(
        &mut self,
        cell: Value,
        value: Value,
        init: bool,
    ) -> Result<(), HeapError> {
        let Some(location) = self.heap.cell_slot(cell)? else {
            return if init {
                self.heap.cell_initialize(cell, value)
            } else {
                self.heap.cell_write(cell, value)
            };
        };
        let task = self.tasks.data[location.task as usize]
            .as_mut()
            .unwrap_or(&mut self.active);
        let target = &mut task.stack[location.slot as usize];
        if init {
            if !target.is_uninit() {
                return Err(HeapError::AlreadyInitialized);
            }
        } else {
            if target.is_uninit() {
                return Err(HeapError::UninitializedCell);
            }
            if !self.heap.cell_info(cell)?.contract.mutable {
                return Err(HeapError::ReadOnly);
            }
        }
        *target = value;
        Ok(())
    }
}
