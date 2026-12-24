//! Native response storage is the top of the issuing task's stack.
use super::*;

#[cfg(test)]
mod tests;

impl NativeFrame {
    // Result, callback closure, pending fault, then the continuation and
    // callback arguments. A scheduled observer starts with one continuation.
    pub(super) const CONTINUATION_START: u32 = 3;
    pub(super) const MIN_ROOTS: u32 = Self::CONTINUATION_START + 1;

    pub(super) fn callback_base(&self) -> u32 {
        Self::CONTINUATION_START + self.continuation_len
    }
}

impl Vm {
    pub(super) fn native_pending_slot(&self) -> u32 {
        2
    }

    pub(super) fn clear_native_pending(&mut self, roots: StackSlice) -> Result<(), VmError> {
        self.clear(roots, self.native_pending_slot())
    }

    pub(super) fn prepare_native_continuation(
        &mut self,
        native: &mut NativeFrame,
        continuation: Continuation<'_>,
        callback: Option<(Value, &[Value])>,
    ) -> Result<(), VmError> {
        let (closure, args) = callback.unwrap_or((Value::UNINIT, &[]));
        if continuation.values.len() > self.limits.max_continuation_values as usize
            || args.len() > self.limits.max_arguments as usize
        {
            return Err(VmError::Limit);
        }
        if callback.is_some() {
            self.closure_function(closure)?;
            self.heap.root_insertion_barrier(closure)?;
        }
        if let FaultRetention::Replace(ids) = continuation.faults {
            self.validate_native_faults(native, ids)?;
        }
        for &value in continuation.values.iter().chain(args) {
            self.heap.root_insertion_barrier(value)?;
        }

        let start = NativeFrame::CONTINUATION_START as usize;
        let len =
            (start + continuation.values.len() + args.len()).max(NativeFrame::MIN_ROOTS as usize);
        let base = native.roots.base as usize;
        if base + len > self.limits.max_stack_values as usize {
            return Err(HeapError::WindowCapacity.into());
        }
        let stack = &mut self.active.stack;
        debug_assert_eq!(base + native.roots.len as usize, stack.len());
        stack.resize(base + len, Value::UNINIT);
        native.roots.len = len as u32;
        let roots = &mut stack[base..];
        roots[1] = closure;
        roots[start..].fill(Value::UNINIT);
        let split = start + continuation.values.len();
        roots[start..split].copy_from_slice(continuation.values);
        roots[split..split + args.len()].copy_from_slice(args);
        Ok(())
    }

    pub(super) fn append_native_fault(
        &mut self,
        native: &mut NativeFrame,
        id: FaultId,
    ) -> Result<bool, VmError> {
        if self.native_fault_slot_holds(native, id)? {
            return Ok(true);
        }
        if native.fault_count == native.faults.len.min(self.limits.max_native_faults) {
            let count = u64::from(native.fault_count);
            self.block(
                BlockedResource::NativeFaultSlots { frame: native.id },
                count,
                count + 1,
            );
            return Ok(false);
        }
        self.put(native.faults, native.fault_count, id.as_value())?;
        native.fault_count += 1;
        Ok(true)
    }
}
