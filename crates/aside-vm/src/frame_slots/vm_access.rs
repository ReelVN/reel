//! Executor-only root access while one Vm exclusively owns its Heap/provider.
//! Public FrameSlots entry points keep their complete validation. A VM scope
//! carries no physical address; mapping generations, bounds and bits stay live.
use super::*;
use crate::root_ranges::VmAccessGuard;
use std::rc::Rc;

impl FrameSlots {
    pub(crate) fn begin_vm_access(&self, heap: &Heap) -> Option<VmAccessGuard> {
        #[cfg(test)]
        if self.checked_vm_access {
            return None;
        }
        self.check_heap(heap).ok()?;
        if self.vm_access_active() {
            return None;
        }
        Some(VmAccessGuard::enter(&self.usage, self.attachment))
    }

    #[inline]
    pub(super) fn vm_access_active(&self) -> bool {
        self.usage.0.provider_state.get() == RootProviderState::Executing
            && self.usage.0.attachment.get() == Some(self.attachment)
    }

    pub(super) fn check_heap_in<const VM: bool>(&self, heap: &Heap) -> Result<(), HeapError> {
        if VM && self.vm_access_active() && Rc::ptr_eq(&self.usage.0, &heap.usage.0) {
            return Ok(());
        }
        self.check_heap(heap)
    }

    pub(super) fn window_in<const VM: bool>(
        &self,
        token: RootRangeToken,
    ) -> Result<Window, HeapError> {
        if VM && self.vm_access_active() {
            // All executor tokens are published by this Vm's pool or rebased at
            // restore. The exclusive run scope excludes external replacement.
            debug_assert_eq!(token.heap, self.heap);
            debug_assert_eq!(token.epoch, self.epoch);
            return self.window_mapping(token);
        }
        self.window(token)
    }

    pub(super) fn position_in<const VM: bool>(
        &self,
        at: RangePosition,
    ) -> Result<usize, HeapError> {
        let window = self.window_in::<VM>(at.range)?;
        if at.index >= window.len {
            return Err(HeapError::OutOfBounds);
        }
        Ok((window.base + at.index) as usize)
    }

    // These entry points accept only executor-owned tokens. Outside run their
    // scope is absent and they take the same checked path as public operations.
    pub(crate) fn read_vm(&self, at: RangePosition) -> Result<Value, HeapError> {
        self.read_in::<true>(at)
    }
    pub(crate) fn write_vm(
        &mut self,
        heap: &mut Heap,
        at: RangePosition,
        value: Value,
    ) -> Result<(), HeapError> {
        self.write_in::<true>(heap, at, value)
    }
    pub(crate) fn clear_vm(&mut self, heap: &mut Heap, at: RangePosition) -> Result<(), HeapError> {
        self.clear_in::<true>(heap, at)
    }
    pub(crate) fn open_vm(
        &mut self,
        heap: &mut Heap,
        owner: RootOwner,
        kind: RootKind,
        len: u32,
    ) -> Result<RootRangeToken, HeapError> {
        self.open_with_limit::<true>(heap, owner, kind, len, self.limits.max_window_len)
    }

    /// Open a script frame's four root windows in one contiguous span when free
    /// space allows, falling back to individual opens with rollback otherwise.
    pub(crate) fn open_script_windows_vm(
        &mut self,
        heap: &mut Heap,
        owner: RootOwner,
        lengths: [u32; 4],
    ) -> Result<[RootRangeToken; 4], HeapError> {
        if self.vm_access_active() {
            self.open_script_windows_in::<true>(heap, owner, lengths)
        } else {
            self.open_script_windows_in::<false>(heap, owner, lengths)
        }
    }

    fn open_script_windows_in<const VM: bool>(
        &mut self,
        heap: &mut Heap,
        owner: RootOwner,
        lengths: [u32; 4],
    ) -> Result<[RootRangeToken; 4], HeapError> {
        const KINDS: [RootKind; 4] = [
            RootKind::TaskFrame,
            RootKind::TaskFrame,
            RootKind::Arguments,
            RootKind::Arguments,
        ];
        self.check_heap_in::<VM>(heap)?;
        let limit = self.limits.max_window_len;
        let mut total_u64 = 0u64;
        for len in lengths {
            if len > limit {
                return Err(HeapError::OperationLimit {
                    requested: len as u64,
                    limit: limit as u64,
                });
            }
            total_u64 += u64::from(len);
        }
        heap.ensure_range_slots(4)?;
        self.grow_descriptors(heap.range_index.len())?;
        if let Ok(total) = u32::try_from(total_u64)
            && total > 0
            && total <= self.largest_free
            && let Some(free_index) = self
                .free
                .as_ref()
                .unwrap()
                .data
                .iter()
                .position(|span| span.len >= total)
        {
            let base = self.free.as_ref().unwrap().data[free_index].base;
            self.values.as_mut().unwrap().data[base as usize..(base + total) as usize]
                .fill(Value::NULL);
            self.clear_initialized(base as usize, total as usize);
            let mut cursor = base;
            let mut tokens = [None; 4];
            for i in 0..4 {
                let len = lengths[i];
                let token = match heap.register_null_range(owner, KINDS[i], len) {
                    Ok(token) => token,
                    Err(error) => {
                        for prev in tokens[..i].iter().flatten().rev() {
                            let _ = heap.unregister_range(*prev);
                            self.mappings.as_mut().unwrap().data[index(prev.key)] = None;
                        }
                        return Err(error);
                    }
                };
                let window_base = if len == 0 { 0 } else { cursor };
                cursor += len;
                self.mappings.as_mut().unwrap().data[index(token.key)] = Some(Window {
                    key: token.key,
                    base: window_base,
                    len,
                });
                tokens[i] = Some(token);
            }
            let spans = &mut self.free.as_mut().unwrap().data;
            let was_largest = spans[free_index].len == self.largest_free;
            spans[free_index].base += total;
            spans[free_index].len -= total;
            if spans[free_index].len == 0 {
                spans.remove(free_index);
            }
            if was_largest {
                self.largest_free = spans.iter().map(|span| span.len).max().unwrap_or(0);
            }
            self.active_values += total;
            self.active_ranges += 4;
            #[cfg(feature = "execution-counts")]
            {
                let empty = lengths.iter().filter(|&&len| len == 0).count() as u64;
                self.execution_counts.add(SlotCounter::Opens, 4);
                self.execution_counts
                    .add(SlotCounter::OpenValues, u64::from(total));
                self.execution_counts.add(SlotCounter::EmptyOpens, empty);
            }
            return Ok([
                tokens[0].unwrap(),
                tokens[1].unwrap(),
                tokens[2].unwrap(),
                tokens[3].unwrap(),
            ]);
        }
        self.open_script_windows_individually::<VM>(heap, owner, KINDS, lengths)
    }

    fn open_script_windows_individually<const VM: bool>(
        &mut self,
        heap: &mut Heap,
        owner: RootOwner,
        kinds: [RootKind; 4],
        lengths: [u32; 4],
    ) -> Result<[RootRangeToken; 4], HeapError> {
        let mut tokens = [None; 4];
        for i in 0..4 {
            match self.open_with_limit::<VM>(
                heap,
                owner,
                kinds[i],
                lengths[i],
                self.limits.max_window_len,
            ) {
                Ok(token) => tokens[i] = Some(token),
                Err(error) => {
                    for token in tokens[..i].iter().flatten().rev() {
                        let _ = self.release(heap, *token);
                    }
                    return Err(error);
                }
            }
        }
        Ok([
            tokens[0].unwrap(),
            tokens[1].unwrap(),
            tokens[2].unwrap(),
            tokens[3].unwrap(),
        ])
    }

    /// Release multiple frame windows together, coalescing adjacent spans before
    /// updating the free-span list.
    pub(crate) fn release_windows_vm<const N: usize>(
        &mut self,
        heap: &mut Heap,
        ranges: [RootRangeToken; N],
    ) -> Result<(), HeapError> {
        if !self.vm_access_active() {
            for range in ranges {
                self.release(heap, range)?;
            }
            return Ok(());
        }
        self.check_heap_in::<true>(heap)?;
        let mut spans = [Span { base: 0, len: 0 }; N];
        let mut span_count = 0usize;
        let mut total_values = 0u32;
        for (i, range) in ranges.iter().enumerate() {
            for other in &ranges[i + 1..] {
                if range.key == other.key {
                    return Err(HeapError::InvalidRootRange);
                }
            }
            let w = self.window_in::<true>(*range)?;
            let d = heap.range_descriptor(*range)?;
            if d.len != w.len {
                return Err(HeapError::RootRangeLength {
                    expected: d.len,
                    actual: w.len,
                });
            }
            if w.len != 0 {
                spans[span_count] = Span {
                    base: w.base,
                    len: w.len,
                };
                span_count += 1;
                total_values += w.len;
            }
        }
        for range in ranges {
            heap.unregister_range(range)?;
            self.mappings.as_mut().unwrap().data[index(range.key)] = None;
        }
        self.active_values -= total_values;
        self.active_ranges -= N as u32;
        // Insertion sort the small batch, merge adjacent spans, then recycle once per run.
        for i in 1..span_count {
            let mut j = i;
            while j > 0 && spans[j - 1].base > spans[j].base {
                spans.swap(j - 1, j);
                j -= 1;
            }
        }
        if span_count > 0 {
            let mut current = spans[0];
            for &next in &spans[1..span_count] {
                if current.base + current.len == next.base {
                    current.len += next.len;
                } else {
                    self.recycle(current);
                    current = next;
                }
            }
            self.recycle(current);
        }
        #[cfg(feature = "execution-counts")]
        {
            self.execution_counts.add(SlotCounter::Releases, N as u64);
            self.execution_counts
                .add(SlotCounter::ReleaseValues, u64::from(total_values));
        }
        Ok(())
    }

    /// Borrow an initialized sub-window using the active VM access scope.
    pub(crate) fn borrow_initialized_window_vm(
        &self,
        range: RootRangeToken,
        start: u32,
        len: u32,
    ) -> Result<&[Value], HeapError> {
        if !self.vm_access_active() {
            return self.borrow_initialized_window(range, start, len);
        }
        #[cfg(feature = "execution-counts")]
        {
            self.execution_counts.add(SlotCounter::Borrows, 1);
            self.execution_counts
                .add(SlotCounter::BorrowValues, u64::from(len));
        }
        let w = self.window_in::<true>(range)?;
        let end = start
            .checked_add(len)
            .filter(|n| *n <= w.len)
            .ok_or(HeapError::OutOfBounds)?;
        for i in w.base + start..w.base + end {
            if !self.initialized(i as usize) {
                return Err(HeapError::UninitializedSlot);
            }
        }
        Ok(&self.values.as_ref().unwrap().data[(w.base + start) as usize..(w.base + end) as usize])
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(super) fn checked_oracle() -> bool {
    std::env::var_os("ASIDE_VM_CHECKED_ACCESS").is_some_and(|value| value == "1")
}
