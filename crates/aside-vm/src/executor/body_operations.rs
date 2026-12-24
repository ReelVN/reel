//! Binding and closure operands refer to the active task stack.
use super::*;

impl Vm {
    #[inline(always)]
    pub(super) fn bind_local(
        &mut self,
        frame: &ScriptFrame,
        opcode: Opcode,
        binding: u32,
        source: u32,
    ) -> Result<(), FaultKind> {
        let binding = &self.program.package().functions[frame.code.function.index()].bindings
            [binding as usize];
        let storage = binding.storage;
        if opcode == Opcode::BindWrite {
            let allowed = if frame.context.derived {
                match storage {
                    BindingStorage::Value(_) => true,
                    BindingStorage::Cell(reg) => {
                        self.heap.derived_write_allowed(self.read(frame.regs, reg)?)
                    }
                }
            } else {
                frame.effects.0 & Effects::WRITE != 0
            };
            if !allowed {
                return Err(FaultKind::Effect);
            }
        }
        let value = self.read(frame.regs, Reg(source))?;
        self.check_type(binding.ty, value)?;
        match storage {
            BindingStorage::Cell(reg) => {
                let cell = self.read(frame.regs, reg)?;
                if opcode == Opcode::BindInit {
                    self.heap.cell_initialize(cell, value)
                } else {
                    self.heap.cell_write(cell, value)
                }
                .map_err(heap_fault)
            }
            BindingStorage::Value(reg) => {
                let old = self.read(frame.regs, reg);
                if opcode == Opcode::BindInit {
                    if old.is_ok() {
                        return Err(FaultKind::InvalidState);
                    }
                } else {
                    old?;
                    if !binding.mutable {
                        return Err(FaultKind::ReadOnly);
                    }
                }
                self.write(frame.regs, reg, value)
            }
        }
    }

    #[inline]
    pub(super) fn capture_read(
        &self,
        frame: &ScriptFrame,
        capture: u32,
    ) -> Result<Value, FaultKind> {
        if !frame.closure {
            return Err(FaultKind::InvalidState);
        }
        let value = self.read(frame.env, Reg(0))?;
        let closure = classes::script_closure_value(&self.heap, value).map_err(vm_fault)?;
        self.heap
            .get_field(closure, capture + 3)
            .map_err(heap_fault)
    }
    #[inline]
    pub(super) fn read_global(
        &self,
        frame: &ScriptFrame,
        descriptor: u32,
    ) -> Result<Value, FaultKind> {
        let Descriptor::Global { module, global } = self.program.package().functions
            [frame.code.function.index()]
        .descriptors[descriptor as usize] else {
            unreachable!()
        };
        let binding = self
            .program
            .global_binding(module, global)
            .expect("verified global");
        let cell = self
            .slots
            .read_vm(at(self.globals, binding.offset))
            .map_err(heap_fault)?;
        self.heap.cell_read(cell).map_err(|error| {
            if frame.context.init && matches!(error, HeapError::UninitializedCell) {
                FaultKind::ModuleInitializationCycle
            } else {
                heap_fault(error)
            }
        })
    }

    /// Leave tuples and long byte sequences to the resumable comparison.
    #[inline]
    pub(super) fn point_equality(&self, left: Value, right: Value) -> Option<bool> {
        let l = self.heap.read_object(left).ok()?;
        let r = self.heap.read_object(right).ok()?;
        match l.kind() {
            ObjectKind::Tuple => None,
            ObjectKind::String | ObjectKind::Bytes
                if l.kind() != r.kind() || l.len() != r.len() =>
            {
                Some(false)
            }
            ObjectKind::String | ObjectKind::Bytes if l.len() <= 1024 => {
                Some(self.heap.byte_slice(left).ok()? == self.heap.byte_slice(right).ok()?)
            }
            ObjectKind::String | ObjectKind::Bytes => None,
            _ => Some(left.same_bits(right)),
        }
    }
}
