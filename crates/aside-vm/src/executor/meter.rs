//! Per-slice admission and bounded soft-clock checks.
use super::{SliceBudget, SliceUsage};

pub(super) struct Meter {
    pub(super) budget: SliceBudget,
    pub(super) usage: SliceUsage,
    pub(super) clock_steps: u8,
    pre_admitted_invalidation: u64,
    pub(super) deferred_work: u64,
}

impl Meter {
    pub(super) fn new(budget: SliceBudget) -> Self {
        Self {
            budget,
            usage: SliceUsage::default(),
            clock_steps: 0,
            pre_admitted_invalidation: 0,
            deferred_work: 0,
        }
    }

    #[inline(always)]
    pub(super) fn note_invalidation(&mut self, work: u64) {
        self.pre_admitted_invalidation = self.pre_admitted_invalidation.saturating_add(work);
    }

    #[inline(always)]
    pub(super) fn take_pre_admitted_invalidation(&mut self) -> u64 {
        std::mem::take(&mut self.pre_admitted_invalidation)
    }

    // A rejected probe leaves its instruction pending. Charge the available
    // part of the lookup, keeping the full retry grant from admits().
    #[inline]
    pub(super) fn charge_rejected_probe(&mut self, work: u64) {
        self.charge_extra_work(work.min(self.budget.work - self.usage.work));
    }

    #[inline(always)]
    pub(super) fn charge_extra_work(&mut self, work: u64) {
        if work == 0 {
            return;
        }
        // A committed traversal can reveal its exact cost only after the step.
        // Account for the remainder on this task before executing further code.
        let charged = work.min(self.budget.work - self.usage.work);
        self.usage.work += charged;
        self.deferred_work = self.deferred_work.saturating_add(work - charged);
        if work >= 32 {
            self.clock_steps = 0;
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
        instructions <= self.budget.instructions.saturating_sub(self.usage.instructions)
            && work <= self.budget.work.saturating_sub(self.usage.work)
            && allocation
                <= self
                    .budget
                    .allocation_bytes
                    .saturating_sub(self.usage.allocation_bytes)
    }

    /// The first byte is included in the admitted comparison. Charge the
    /// remaining borrowed bytes together. A large chunk ends the clock batch.
    pub(super) fn comparison_bytes(&mut self, available: usize) -> usize {
        let room = self
            .budget
            .work
            .saturating_sub(self.usage.work)
            .min(1023) as usize
            + 1;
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
