//! A synchronous Body borrow shares one bitmap while its value slices are disjoint.
use super::*;

pub(crate) struct EnvironmentWindow<'a> {
    values: &'a [Value],
    first_bit: usize,
}

impl EnvironmentWindow<'_> {
    // Non-closure Body frames reject CaptureRead before reading their environment.
    pub(crate) fn empty() -> Self {
        Self {
            values: &[],
            first_bit: 0,
        }
    }
}

impl FrameSlots {
    #[cfg(test)]
    pub(crate) fn body_registers_vm<'a>(
        &'a mut self,
        heap: &'a mut Heap,
        registers: RootRangeToken,
        environment: RootRangeToken,
    ) -> Result<(RegisterWindow<'a>, EnvironmentWindow<'a>), HeapError> {
        let (regs, env, _) = self.body_windows_vm(heap, registers, Some(environment), None)?;
        Ok((regs, env))
    }

    pub(crate) fn body_windows_vm<'a>(
        &'a mut self,
        heap: &'a mut Heap,
        registers: RootRangeToken,
        environment: Option<RootRangeToken>,
        globals: Option<RootRangeToken>,
    ) -> Result<
        (
            RegisterWindow<'a>,
            EnvironmentWindow<'a>,
            EnvironmentWindow<'a>,
        ),
        HeapError,
    > {
        self.check_heap_in::<true>(heap)?;
        let registers = self.window_in::<true>(registers)?;
        let environment = environment
            .map(|token| self.window_in::<true>(token))
            .transpose()?;
        let globals = globals
            .map(|token| self.window_in::<true>(token))
            .transpose()?;
        let start = registers.base as usize;
        let end = start + registers.len as usize;
        let values = &mut self.values.as_mut().unwrap().data[..];
        // Prove disjoint physical extents for both immutable windows relative
        // to the exclusive register slice.
        let (before_and_regs, after) = values.split_at_mut(end);
        let (before, reg_values) = before_and_regs.split_at_mut(start);
        let borrow_disjoint = |window: Option<Window>| -> Result<EnvironmentWindow<'a>, HeapError> {
            let Some(window) = window else {
                return Ok(EnvironmentWindow::empty());
            };
            let w_start = window.base as usize;
            let w_end = w_start + window.len as usize;
            let slice = if w_start == w_end {
                &[]
            } else if w_end <= start {
                &before[w_start..w_end]
            } else if w_start >= end {
                &after[w_start - end..w_end - end]
            } else {
                return Err(HeapError::InvalidRootRange);
            };
            Ok(EnvironmentWindow {
                values: slice,
                first_bit: w_start,
            })
        };
        let env_window = borrow_disjoint(environment)?;
        let globals_window = borrow_disjoint(globals)?;
        Ok((
            RegisterWindow {
                values: reg_values,
                // Windows may occupy the same 64-slot bitmap word. Retain one
                // exclusive bitmap borrow; every read tests its own source bit.
                bitmap: &mut self.bitmap.as_mut().unwrap().data,
                first_bit: start,
                heap,
                #[cfg(feature = "execution-counts")]
                counts: &self.execution_counts,
            },
            env_window,
            globals_window,
        ))
    }
}

impl RegisterWindow<'_> {
    pub(crate) fn peek_environment(
        &self,
        environment: &EnvironmentWindow<'_>,
        index: u32,
    ) -> Result<Value, HeapError> {
        let index = index as usize;
        let value = environment
            .values
            .get(index)
            .ok_or(HeapError::OutOfBounds)?;
        let bit = environment.first_bit + index;
        if !self.bitmap[bit / 64].contains(bit) {
            return Err(HeapError::UninitializedSlot);
        }
        Ok(*value)
    }
    pub(crate) fn read_environment(
        &self,
        environment: &EnvironmentWindow<'_>,
        index: u32,
    ) -> Result<Value, HeapError> {
        #[cfg(feature = "execution-counts")]
        self.counts.add(SlotCounter::Reads, 1);
        self.peek_environment(environment, index)
    }
    pub(crate) fn peek(&self, index: u32) -> Result<Value, HeapError> {
        self.read_value(index)
    }
    pub(crate) fn count_peek_read(&self) {
        #[cfg(feature = "execution-counts")]
        self.counts.add(SlotCounter::Reads, 1);
    }
    pub(crate) fn count_peek_pair(&self) {
        #[cfg(feature = "execution-counts")]
        self.counts.add(SlotCounter::PairReads, 1);
    }
}
