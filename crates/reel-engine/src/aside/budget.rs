use super::{AdapterError, NativeDispatch, RunOutcome, SliceBudget, TaskId, VmError};
use aside_vm::{
    GcPhase,
    executor::{SliceUsage, Vm},
};

// One host transfer unit bounds copying even on heaps with larger mutation windows.
pub(super) const MAX_TRANSFER_BYTES: usize = 4096;

pub(super) fn transfer_bytes(vm: &Vm) -> usize {
    (vm.limits().heap.max_mutation_bytes as usize).min(MAX_TRANSFER_BYTES)
}

/// Explicit policy for a session's next VM slice.
#[derive(Clone, Copy, Debug)]
pub enum SessionBudget {
    /// Preserve every supplied limit, including work and allocation.
    Exact(SliceBudget),
    /// Grant the interrupted VM operation's last reported minimum work and allocation.
    /// Instruction limits, deadlines and hard heap quotas remain unchanged.
    RetryMinimum(SliceBudget),
}

/// Explicit work policy for one native continuation.
#[derive(Clone, Copy, Debug)]
pub enum NativeBudget {
    /// Keep the supplied work limit and report the next required minimum.
    Exact(u32),
    /// Admit the current continuation's next indivisible step when necessary.
    RetryMinimum(u32),
}

impl NativeBudget {
    // Admit one indivisible step and charge it at the quoted cost.
    pub(super) fn run_atomic(
        self,
        cost: u32,
        execute: impl FnOnce() -> Result<(), AdapterError>,
    ) -> Result<NativeDispatch, AdapterError> {
        if self.with_minimum(cost) < cost {
            return Ok(NativeDispatch::need_work(cost));
        }
        execute()?;
        Ok(NativeDispatch::Ready { work: cost })
    }

    pub(super) fn with_minimum(self, required: u32) -> u32 {
        match self {
            Self::Exact(work) => work,
            Self::RetryMinimum(work) => work.max(required),
        }
    }
}

/// Whether a hard-capacity interruption can be retried after a collection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CollectionRetry {
    /// Finish the current collection before resuming this task.
    Collecting,
    /// The same step has already used its retry.
    Exhausted,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Capacity {
    Clear,
    Blocked,
    RetryRequested,
}

// A minimum belongs to the interrupted VM operation.
#[derive(Clone, Copy, Default)]
pub(super) struct SliceMinimum {
    work: u64,
    allocation: u64,
}

impl SliceMinimum {
    pub(super) fn grant(&self, policy: SessionBudget) -> SliceBudget {
        match policy {
            SessionBudget::Exact(budget) => budget,
            SessionBudget::RetryMinimum(mut budget) => {
                budget.work = budget.work.max(self.work);
                budget.allocation_bytes = budget.allocation_bytes.max(self.allocation);
                budget
            }
        }
    }

    pub(super) fn record(&mut self, usage: SliceUsage) {
        // A deadline can interrupt the retry before the VM attempts any work.
        if usage.consumed_budget() || usage.required_work != 0 || usage.required_allocation != 0 {
            self.work = usage.required_work;
            self.allocation = usage.required_allocation;
        }
    }
}

/// Both the soft grant and the hard-capacity retry belong to one task step.
#[derive(Clone, Copy)]
pub(super) struct TaskSlice {
    pub(super) id: TaskId,
    minimum: SliceMinimum,
    capacity: Capacity,
}

impl TaskSlice {
    pub(super) fn new(id: TaskId) -> Self {
        Self {
            id,
            minimum: SliceMinimum::default(),
            capacity: Capacity::Clear,
        }
    }

    pub(super) fn reset_retries(&mut self) {
        self.minimum = SliceMinimum::default();
        self.capacity = Capacity::Clear;
    }

    pub(super) fn collect_for_retry(
        &mut self,
        vm: &mut Vm,
    ) -> Result<CollectionRetry, AdapterError> {
        match self.capacity {
            Capacity::Clear => return Err(AdapterError::Input("task has no capacity block")),
            Capacity::RetryRequested => return Ok(CollectionRetry::Exhausted),
            Capacity::Blocked => {}
        }
        if vm.heap().phase() == GcPhase::Idle {
            let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::SessionGc);
            vm.begin_collection()?;
        }
        self.capacity = Capacity::RetryRequested;
        Ok(CollectionRetry::Collecting)
    }

    pub(super) fn run(
        &mut self,
        vm: &mut Vm,
        policy: SessionBudget,
        now: impl FnMut() -> u64,
    ) -> Result<RunOutcome, VmError> {
        let budget = self.minimum.grant(policy);
        let outcome = {
            let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::VmSlice);
            vm.run_slice(self.id, budget, now)
        };
        match &outcome {
            Ok(RunOutcome::BudgetYield(usage)) => {
                self.minimum.record(*usage);
                if usage.consumed_budget() {
                    self.capacity = Capacity::Clear;
                }
            }
            Ok(RunOutcome::ResourceBlocked(blocked))
                if blocked.resource != aside_vm::executor::BlockedResource::Program =>
            {
                self.minimum = SliceMinimum::default();
                if blocked.progressed || self.capacity != Capacity::RetryRequested {
                    self.capacity = Capacity::Blocked;
                }
            }
            _ => self.reset_retries(),
        }
        outcome
    }

    pub(super) fn cleanup(
        &mut self,
        vm: &mut Vm,
        budget: SessionBudget,
        now: impl FnMut() -> u64,
        unexpected: &'static str,
    ) -> Result<bool, AdapterError> {
        match self.run(vm, budget, now) {
            Err(VmError::Idle) => Ok(true),
            Ok(RunOutcome::BudgetYield(_) | RunOutcome::ResourceBlocked(_)) => Ok(false),
            Err(error) => Err(error.into()),
            Ok(_) => Err(AdapterError::Input(unexpected)),
        }
    }
}
