//! Native roots grow through the last occupied region of the sparse v1 layout.
use super::*;
#[cfg(test)]
mod tests;

// Only valid for this attempt. A blocked caller can change retention before retrying.
pub(super) struct NativeFaultGrowth {
    pub(super) len: u32,
    append: Option<FaultId>,
}

impl NativeFrame {
    // 0 holds the result, 1 the closure or inline argument. A leaf also
    // reserves the first continuation slot for scheduled observers.
    pub(super) const CONTINUATION_START: u32 = 2;
    pub(super) const MIN_ROOTS: u32 = Self::CONTINUATION_START + 1;
}

impl VmLimits {
    // Check the whole layout in wide offsets before loading a VM. All
    // physical slot indices in a running VM then fit in a window's u32.
    fn callback_base(&self) -> u64 {
        u64::from(NativeFrame::CONTINUATION_START) + u64::from(self.max_continuation_values)
    }

    fn pending_slot(&self) -> u64 {
        self.callback_base() + u64::from(self.max_arguments)
    }

    pub(super) fn native_root_capacity(&self) -> u64 {
        self.pending_slot() + 1 + u64::from(self.max_native_faults)
    }
}

impl Vm {
    pub(super) fn native_callback_base(&self) -> u32 {
        self.limits.callback_base() as u32
    }

    pub(super) fn native_pending_slot(&self) -> u32 {
        self.limits.pending_slot() as u32
    }

    pub(super) fn native_fault_base(&self) -> u32 {
        self.native_pending_slot() + 1
    }

    // Counts have passed their own limits. Empty regions do not require
    // allocating the gap up to their start, even for a zero-argument callback.
    fn native_root_len(&self, continuation: u32, arguments: u32, faults: u32) -> u32 {
        if faults != 0 {
            self.native_fault_base() + faults
        } else if arguments != 0 {
            self.native_callback_base() + arguments
        } else {
            NativeFrame::MIN_ROOTS.max(NativeFrame::CONTINUATION_START + continuation)
        }
    }

    pub(super) fn native_roots_fit(&self, frame: &NativeFrame, len: u32) -> bool {
        let arguments = match frame.phase {
            NativePhase::Callback { count } => count,
            _ => 0,
        };
        if frame.continuation_len > self.limits.max_continuation_values
            || arguments > self.limits.max_arguments
            || frame.fault_count > self.limits.max_native_faults
        {
            return false;
        }
        let mut required =
            self.native_root_len(frame.continuation_len, arguments, frame.fault_count);
        if frame
            .pending_fault
            .and_then(FaultSeed::pending_root)
            .is_some()
        {
            required = required.max(self.native_pending_slot() + 1);
        }
        // A prior response can have grown this window beyond the current use.
        required <= len && u64::from(len) <= self.limits.native_root_capacity()
    }

    pub(super) fn clear_native_pending(&mut self, roots: RootRangeToken) -> Result<(), VmError> {
        let slot = self.native_pending_slot();
        if slot < self.slots.len(roots)? {
            self.clear(roots, slot)?;
        }
        Ok(())
    }

    /// Validate borrowed inputs and admit their entire window before changing
    /// continuation contents or consuming the issued ticket. Growth preserves
    /// the root descriptor identity and can relocate the pool at this safe point.
    pub(super) fn prepare_native_continuation(
        &mut self,
        native: &mut NativeFrame,
        continuation: Continuation<'_>,
        callback: Option<(Value, &[Value])>,
    ) -> Result<(), VmError> {
        let arguments = if let Some((closure, arguments)) = callback {
            if arguments.len() > self.limits.max_arguments as usize {
                return Err(VmError::Limit);
            }
            self.closure_function(closure)?;
            self.heap.root_insertion_barrier(closure)?;
            for &value in arguments {
                self.heap.root_insertion_barrier(value)?;
            }
            arguments.len() as u32
        } else {
            0
        };
        if continuation.values.len() > self.limits.max_continuation_values as usize {
            return Err(VmError::Limit);
        }
        let faults = match continuation.faults {
            FaultRetention::Preserve => native.fault_count,
            FaultRetention::Replace(ids) => {
                self.validate_native_faults(ids)?;
                ids.len() as u32
            }
        };
        for &value in continuation.values {
            self.heap.root_insertion_barrier(value)?;
        }
        let len = self.native_root_len(continuation.values.len() as u32, arguments, faults);
        self.slots.grow(&mut self.heap, native.roots, len)?;
        if native.inline_argument && callback.is_some() {
            // Root 1 will hold the new callback. Preserve the original supplied
            // argument in ordinary windows before that root is overwritten.
            let value = self.value(native.roots, 1)?;
            self.slots.grow(&mut self.heap, native.args, 2)?;
            self.slots.grow(&mut self.heap, native.bound, 1)?;
            self.put(native.args, 0, Value::int(0))?;
            self.put(native.args, 1, value)?;
            self.put(native.bound, 0, value)?;
            native.inline_argument = false;
        }
        Ok(())
    }

    pub(super) fn native_root_admission(
        &mut self,
        roots: RootRangeToken,
        len: u32,
    ) -> Result<Option<crate::frame_slots::WindowAdmission>, VmError> {
        match self.slots.growth_admission(&self.heap, roots, len) {
            Ok(plan) => Ok(Some(plan)),
            Err(error) => {
                self.block_heap(error)?;
                Ok(None)
            }
        }
    }

    // Admission and commit run on either side of metering. Each checks the
    // retained prefix once and reserves only the pending slot for a default.
    pub(super) fn native_fault_growth(
        &self,
        native: &NativeFrame,
        fault: Option<FaultId>,
    ) -> Result<NativeFaultGrowth, VmError> {
        let Some(id) = fault else {
            return Ok(NativeFaultGrowth {
                len: self.native_pending_slot() + 1,
                append: None,
            });
        };
        let append = (!self.native_fault_slot_holds(native, id)?).then_some(id);
        let count = native.fault_count + u32::from(append.is_some());
        Ok(NativeFaultGrowth {
            len: self.native_fault_base() + count.min(self.limits.max_native_faults),
            append,
        })
    }

    pub(super) fn commit_root_admission(
        &mut self,
        ret: ReturnTo,
        error: Option<FaultSeed>,
    ) -> Result<Option<(u64, u64)>, VmError> {
        let (frame, fault) = match (ret, error) {
            (ReturnTo::Native { frame }, Some(seed)) => (frame, seed.fault),
            (ReturnTo::NativeDefault { frame, .. }, Some(_)) => (frame, None),
            _ => return Ok(Some((0, 0))),
        };
        let Frame::Native(native) = &self.active.frames.data[self.index(frame)?] else {
            return Err(VmError::Contract("native return target"));
        };
        let growth = self.native_fault_growth(native, fault)?;
        Ok(self
            .native_root_admission(native.roots, growth.len)?
            .map(|p| (p.work, p.allocation_bytes)))
    }

    pub(super) fn grow_native_faults(
        &mut self,
        native: &NativeFrame,
        growth: &NativeFaultGrowth,
    ) -> Result<bool, VmError> {
        if growth.append.is_some() && native.fault_count == self.limits.max_native_faults {
            let count = u64::from(native.fault_count);
            self.block(
                BlockedResource::NativeFaultSlots { frame: native.id },
                count,
                count + 1,
            );
            return Ok(false);
        }
        if let Err(error) = self.slots.grow(&mut self.heap, native.roots, growth.len) {
            self.block_heap(error)?;
            return Ok(false);
        }
        Ok(true)
    }

    pub(super) fn publish_native_fault(
        &mut self,
        native: &mut NativeFrame,
        growth: NativeFaultGrowth,
    ) -> Result<(), VmError> {
        if let Some(id) = growth.append {
            let slot = self.native_fault_base() + native.fault_count;
            self.put(native.roots, slot, id.as_value())?;
            native.fault_count += 1;
        }
        Ok(())
    }
}
