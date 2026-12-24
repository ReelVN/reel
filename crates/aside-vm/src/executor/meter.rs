//! Per-slice admission and bounded soft-clock checks.
use super::{SliceBudget, SliceUsage};

pub(super) struct Meter {
    pub(super) budget: SliceBudget,
    pub(super) usage: SliceUsage,
    pub(super) clock_steps: u8,
}

impl Meter {
    pub(super) fn new(budget: SliceBudget) -> Self {
        Self {
            budget,
            usage: SliceUsage::default(),
            clock_steps: 0,
        }
    }

    /// Consume another short internal step before the next clock boundary.
    /// Fused operations retain their individual work admission and root writes.
    pub(super) fn next_short_step(&mut self) -> bool {
        if self.budget.deadline_ns.is_none() {
            return true;
        }
        if self.clock_steps == 0 {
            return false;
        }
        self.clock_steps -= 1;
        true
    }

    /// Check a complete short sequence without consuming or extending the
    /// current soft-clock batch. Insufficient room retains ordinary resumable
    /// dispatch, including its original required-work result.
    pub(super) fn admits_short_steps(&self, steps: u8) -> bool {
        self.budget.deadline_ns.is_none() || self.clock_steps >= steps
    }

    pub(super) fn deadline_reached(&mut self, now: &mut (impl FnMut() -> u64 + ?Sized)) -> bool {
        let Some(deadline) = self.budget.deadline_ns else {
            return false;
        };
        if self.clock_steps != 0 {
            self.clock_steps -= 1;
            return false;
        }
        self.clock_steps = 31;
        let value = now();
        value >= deadline
    }

    pub(super) fn admits(&mut self, instructions: u32, work: u64, allocation: u64) -> bool {
        self.usage.required_work = work;
        self.usage.required_allocation = allocation;
        instructions <= self.budget.instructions - self.usage.instructions
            && work <= self.budget.work - self.usage.work
            && allocation <= self.budget.allocation_bytes - self.usage.allocation_bytes
    }

    pub(super) fn take(&mut self, instructions: u32, work: u64, allocation: u64) -> bool {
        if !self.admits(instructions, work, allocation) {
            return false;
        }
        self.usage.instructions += instructions;
        self.usage.work += work;
        self.usage.allocation_bytes += allocation;
        // Allocations and bulk work end the current clock batch immediately.
        if allocation != 0 || work >= 32 {
            self.clock_steps = 0;
        }
        self.usage.required_work = 0;
        self.usage.required_allocation = 0;
        true
    }

    /// Admit zero-allocation, zero-instruction steps whose individual work
    /// grants are all below 32. Their sum retains the original clock cadence.
    pub(super) fn take_short_sequence(&mut self, work: u64, steps: u8) -> bool {
        let extra = steps - 1;
        if !self.admits_short_steps(extra) || !self.admits(0, work, 0) {
            return false;
        }
        self.usage.work += work;
        self.usage.required_work = 0;
        self.usage.required_allocation = 0;
        if self.budget.deadline_ns.is_some() {
            self.clock_steps -= extra;
        }
        true
    }

    /// Admit one instruction fused with zero-instruction short steps whose
    /// individual work grants are all below 32.
    pub(super) fn take_fused_instruction(&mut self, work: u64, extra_steps: u8) -> bool {
        if !self.admits_short_steps(extra_steps) || !self.admits(1, work, 0) {
            return false;
        }
        self.usage.instructions += 1;
        self.usage.work += work;
        self.usage.required_work = 0;
        self.usage.required_allocation = 0;
        if self.budget.deadline_ns.is_some() {
            self.clock_steps -= extra_steps;
        }
        true
    }
}
