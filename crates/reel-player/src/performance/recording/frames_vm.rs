//! One VM snapshot at the presentation boundary aligns counts, sampled stages
//! and whole-slice observations. Identity changes invalidate all its differences.
use aside_vm::executor::Vm;
use std::io::{self, Write};

#[derive(Clone, Copy, Default)]
pub(super) struct Observation {
    pub(super) gc: GcCounts,
}

/// Existing heap counters, read at the same presentation boundary as VM counts.
#[derive(Clone, Copy, Default)]
pub(super) struct GcCounts {
    pub(super) collections: u64,
    pub(super) units: u64,
    pub(super) chunk_allocations: u64,
}

impl GcCounts {
    fn checked_delta(self, before: Self) -> Option<Self> {
        Some(Self {
            collections: self.collections.checked_sub(before.collections)?,
            units: self.units.checked_sub(before.units)?,
            chunk_allocations: self
                .chunk_allocations
                .checked_sub(before.chunk_allocations)?,
        })
    }
}

impl Observation {
    pub(super) fn capture(vm: &Vm) -> Self {
        let heap = vm.heap().stats();
        Self {
            gc: GcCounts {
                collections: heap.collections,
                units: heap.gc_units,
                chunk_allocations: heap.chunk_allocations,
            },
        }
    }

    pub(super) fn same_identity(&self, before: &Self) -> bool {
        true
    }

    pub(super) fn checked_delta(&self, before: &Self) -> Option<Self> {
        Some(Self {
            gc: self.gc.checked_delta(before.gc)?,
        })
    }
}


pub(super) fn columns(out: &mut impl Write) -> io::Result<()> {
    Ok(())
}

pub(super) fn values(out: &mut impl Write, sample: Option<&Observation>) -> io::Result<()> {
    Ok(())
}

