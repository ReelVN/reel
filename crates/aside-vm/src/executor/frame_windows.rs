//! Root windows transfer to a frame only after all fallible setup succeeds.
use super::*;

// Script and generator frames need four windows. Native frames need three
// plus an optional binding window. Only the failure path walks this list.
#[derive(Default)]
pub(super) struct OpeningFrame {
    ranges: [Option<RootRangeToken>; 4],
    count: usize,
}

impl OpeningFrame {
    pub(super) fn open(
        &mut self,
        vm: &mut Vm,
        kind: RootKind,
        len: impl TryInto<u32>,
    ) -> Result<RootRangeToken, VmError> {
        let len = len.try_into().map_err(|_| VmError::Limit)?;
        let range = vm.open(kind, len)?;
        self.ranges[self.count] = Some(range);
        self.count += 1;
        Ok(range)
    }

    pub(super) fn open_script(
        &mut self,
        vm: &mut Vm,
        lengths: [u32; 4],
    ) -> Result<[RootRangeToken; 4], VmError> {
        debug_assert_eq!(self.count, 0);
        let owner = vm
            .active
            .identity
            .expect("frame requires a task")
            .frame_owner();
        let ranges = part_cost!(
            vm.step_costs,
            RootOpen,
            vm.slots
                .open_script_windows_vm(&mut vm.heap, owner, lengths)
        )?;
        self.ranges = ranges.map(Some);
        self.count = 4;
        Ok(ranges)
    }
}
impl Vm {
    // Only a complete frame can take ownership of its windows. A generator
    // may install a language fault in its caller and return no frame.
    pub(super) fn push_frame(
        &mut self,
        build: impl FnOnce(&mut Self, &mut OpeningFrame) -> Result<Option<Frame>, VmError>,
    ) -> Result<(), VmError> {
        let mut windows = OpeningFrame::default();
        match build(self, &mut windows) {
            Ok(Some(frame)) => {
                self.active.frames.data.push(frame);
                Ok(())
            }
            rejected => {
                for range in windows.ranges.into_iter().rev().flatten() {
                    self.slots.release(&mut self.heap, range)?;
                }
                rejected.map(|_| ())
            }
        }
    }

    pub(super) fn open(&mut self, kind: RootKind, len: u32) -> Result<RootRangeToken, VmError> {
        Ok(part_cost!(
            self.step_costs,
            RootOpen,
            self.slots.open_vm(
                &mut self.heap,
                self.active
                    .identity
                    .expect("frame requires a task")
                    .frame_owner(),
                kind,
                len
            )
        )?)
    }
    pub(super) fn release_cost(&self, count: u64) -> u64 {
        // Each release can add one span before binary search and up to three
        // Vec shifts/coalesces. Include growth across this entire transaction.
        count * (4 * (self.slots.stats().free_spans as u64 + count) + 8)
    }
    pub(super) fn window_push_cost(&self, windows: u64, values: u64) -> (u64, u64) {
        let spans = self.slots.stats().free_spans as u64;
        let admission = self
            .slots
            .window_admission(&self.heap, windows as usize, values);
        // Initialization can fail after the last open. Reserve one complete
        // rollback, whether failure occurs here or during task/observer setup.
        // Successful frame exit is a separate metered operation.
        (
            values
                + values.div_ceil(64)
                + 8 * windows
                + windows * (3 * spans + 8)
                + self.release_cost(windows)
                + admission.work,
            admission.allocation_bytes,
        )
    }

    // Task entry and reactive reads have one additional admission step after
    // their frame owns the windows. Roll it back through normal frame cleanup.
    pub(super) fn initialize_frame(
        &mut self,
        initialize: impl FnOnce(&mut Self) -> Result<(), VmError>,
    ) -> Result<(), VmError> {
        let result = initialize(self);
        if result.is_err() {
            let frame = self.active.frames.data.pop().expect("newly pushed frame");
            self.release_frame(&frame)?;
        }
        result
    }
}
