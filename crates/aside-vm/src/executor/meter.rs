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

    /// The first byte is included in the admitted comparison. Charge the
    /// remaining borrowed bytes together. A large chunk ends the clock batch.
    pub(super) fn comparison_bytes(&mut self, available: usize) -> usize {
        let room = (self.budget.work - self.usage.work).min(1023) as usize + 1;
        let count = available.min(room);
        self.usage.work += count.saturating_sub(1) as u64;
        if count >= 32 {
            self.clock_steps = 0;
        }
        count
    }

    pub(super) fn take(&mut self, instructions: u32, work: u64, allocation: u64) -> bool {
        if !self.admits(instructions, work, allocation) {
            return false;
        }
        self.commit(instructions, work, allocation);
        true
    }

    pub(super) fn commit(&mut self, instructions: u32, work: u64, allocation: u64) {
        self.usage.instructions += instructions;
        self.usage.work += work;
        self.usage.allocation_bytes += allocation;
        // Large allocations and bulk work end the current clock batch immediately.
        if allocation >= 4096 || work >= 32 {
            self.clock_steps = 0;
        }
        self.usage.required_work = 0;
        self.usage.required_allocation = 0;
    }
}
