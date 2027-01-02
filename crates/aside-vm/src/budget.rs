//! Heap accounting shared with long-lived external owners.
use crate::{Heap, HeapError};
use std::cell::{Cell, OnceCell};
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

pub(crate) struct ByteBook {
    limit: u64,
    used: Cell<u64>,
    peak: Cell<u64>,
    shared_refunds: OnceCell<Arc<AtomicUsize>>,
    shared_bytes: Cell<usize>,
}
// Rc's two counts plus value; conservative stack/slot accounting is separate.
pub(crate) const BOOK_BYTES: u64 =
    (std::mem::size_of::<ByteBook>() + 2 * std::mem::size_of::<usize>()) as u64;

/// A live accounting observation and reservation source; cloning allocates nothing.
#[derive(Clone)]
pub struct HeapBudgetUsage(pub(crate) Rc<ByteBook>);
impl HeapBudgetUsage {
    pub(crate) fn new(limit: u64) -> Self {
        Self(Rc::new(ByteBook {
            limit,
            used: Cell::new(BOOK_BYTES),
            peak: Cell::new(BOOK_BYTES),
            shared_refunds: OnceCell::new(),
            shared_bytes: Cell::new(0),
        }))
    }
    pub fn charged_bytes(&self) -> u64 {
        self.collect_shared_refunds();
        self.0.used.get()
    }
    pub fn peak_charged_bytes(&self) -> u64 {
        self.collect_shared_refunds();
        self.0.peak.get()
    }
    pub fn remaining_bytes(&self) -> u64 {
        self.collect_shared_refunds();
        self.0.limit.saturating_sub(self.0.used.get())
    }
    pub fn limit(&self) -> u64 {
        self.0.limit
    }
    /// Charge host-owned temporary storage against the same heap budget.
    /// Keep the reservation until the corresponding allocation has been released.
    pub fn reserve(&self, bytes: u64) -> Result<Reservation, HeapError> {
        Reservation::new(self, bytes)
    }
    /// Admit storage whose final owner may be released by another thread.
    /// Ordinary VM allocations retain their non-atomic fast path.
    pub fn reserve_shared(&self, bytes: u64) -> Result<SharedHeapReservation, HeapError> {
        self.collect_shared_refunds();
        self.reserve(bytes)?.into_shared()
    }
    fn collect_shared_refunds(&self) {
        if let Some(refunds) = self.0.shared_refunds.get() {
            let bytes = refunds.swap(0, Ordering::Acquire);
            self.0.shared_bytes.set(self.0.shared_bytes.get() - bytes);
            self.refund(bytes as u64);
        }
    }
    pub(crate) fn ensure(&self, bytes: u64) -> Result<(), HeapError> {
        if bytes <= self.0.limit.saturating_sub(self.0.used.get()) {
            return Ok(());
        }
        self.collect_shared_refunds();
        if bytes > self.0.limit.saturating_sub(self.0.used.get()) {
            Err(HeapError::ResourceLimit {
                requested: bytes,
                used: self.charged_bytes(),
                limit: self.limit(),
            })
        } else {
            Ok(())
        }
    }
    pub(crate) fn charge(&self, bytes: u64) {
        let used = self
            .0
            .used
            .get()
            .checked_add(bytes)
            .expect("checked byte reservation");
        assert!(used <= self.0.limit);
        self.0.used.set(used);
        self.0.peak.set(self.0.peak.get().max(used));
    }
    pub(crate) fn refund(&self, bytes: u64) {
        self.0.used.set(
            self.0
                .used
                .get()
                .checked_sub(bytes)
                .expect("owned byte reservation"),
        );
    }
}

pub struct Reservation {
    pub(crate) usage: HeapBudgetUsage,
    bytes: u64,
}
impl Reservation {
    pub fn new(usage: &HeapBudgetUsage, bytes: u64) -> Result<Self, HeapError> {
        usage.ensure(bytes)?;
        usage.charge(bytes);
        Ok(Self {
            usage: usage.clone(),
            bytes,
        })
    }
    pub fn bytes(&self) -> u64 {
        self.bytes
    }
    /// Transfer this charge to a sendable final-owner token without refunding it.
    pub fn into_shared(mut self) -> Result<SharedHeapReservation, HeapError> {
        self.usage.collect_shared_refunds();
        let bytes = usize::try_from(self.bytes).map_err(|_| HeapError::InvalidLimits)?;
        let outstanding = self
            .usage
            .0
            .shared_bytes
            .get()
            .checked_add(bytes)
            .ok_or(HeapError::InvalidLimits)?;
        if self.usage.0.shared_refunds.get().is_none() {
            let overhead = (size_of::<AtomicUsize>() + 2 * size_of::<usize>()) as u64;
            self.usage.ensure(overhead)?;
            self.usage
                .0
                .shared_refunds
                .set(Arc::new(AtomicUsize::new(0)))
                .unwrap();
            self.usage.charge(overhead);
        }
        let refunds = self.usage.0.shared_refunds.get().unwrap().clone();
        self.usage.0.shared_bytes.set(outstanding);
        self.bytes = 0;
        Ok(SharedHeapReservation { refunds, bytes })
    }
    /// Adjust accounting before growing or after releasing host-owned storage.
    pub fn resize(&mut self, bytes: u64) -> Result<(), HeapError> {
        if bytes > self.bytes {
            self.usage.ensure(bytes - self.bytes)?;
            self.usage.charge(bytes - self.bytes);
        } else {
            self.usage.refund(self.bytes - bytes);
        }
        self.bytes = bytes;
        Ok(())
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        self.usage.refund(self.bytes);
    }
}

/// A storage charge released with its last owning allocation. It contains no VM
/// handles and keeps the refund mailbox alive after the original heap is dropped.
pub struct SharedHeapReservation {
    refunds: Arc<AtomicUsize>,
    bytes: usize,
}
impl SharedHeapReservation {
    /// Bytes retained by this allocation owner.
    pub fn bytes(&self) -> u64 {
        self.bytes as u64
    }
}
impl Drop for SharedHeapReservation {
    fn drop(&mut self) {
        self.refunds.fetch_add(self.bytes, Ordering::Release);
    }
}

// Field order is intentional: data deallocates before its reservation is refunded.
pub(crate) struct ChargedVec<T> {
    pub data: Vec<T>,
    charge: Reservation,
}
impl<T> ChargedVec<T> {
    pub fn new(usage: &HeapBudgetUsage, capacity: usize) -> Result<Self, HeapError> {
        let bytes = (capacity as u64)
            .checked_mul(std::mem::size_of::<T>() as u64)
            .filter(|&n| n <= isize::MAX as u64)
            .ok_or(HeapError::InvalidLimits)?;
        let charge = Reservation::new(usage, bytes)?;
        let mut data = Vec::new();
        data.try_reserve_exact(capacity)
            .map_err(|_| HeapError::AllocationFailure)?;
        // The pinned Rust 1.96 Global allocator requests exactly this layout.
        // Refuse an adapter change instead of publishing under-accounted capacity.
        if data.capacity() != capacity {
            return Err(HeapError::AllocationFailure);
        }
        Ok(Self { data, charge })
    }

    pub fn charged_bytes(&self) -> u64 {
        self.charge.bytes()
    }

    pub fn from_vec(usage: &HeapBudgetUsage, data: Vec<T>) -> Result<Self, HeapError> {
        let mut vec = Self::new(usage, data.len())?;
        vec.data.extend(data);
        Ok(vec)
    }

    // Callers check the logical limit before mutating a task. Account for
    // both allocations during growth and keep the original on failure.
    #[inline]
    pub fn reserve_slot(&mut self, limit: u32) -> Result<(), HeapError> {
        debug_assert!(self.data.len() < limit as usize);
        if self.data.len() == self.data.capacity() {
            self.grow(limit as usize)?;
        }
        Ok(())
    }

    #[cold]
    fn grow(&mut self, limit: usize) -> Result<(), HeapError> {
        let next = self.data.len().saturating_mul(2).clamp(1, limit);
        let mut buffer = Self::new(&self.charge.usage, next)?;
        buffer.data.append(&mut self.data);
        *self = buffer;
        Ok(())
    }
}

impl Heap {
    pub fn budget_usage(&self) -> HeapBudgetUsage {
        self.usage.clone()
    }
}

#[cfg(test)]
mod shared_reservation_tests {
    use super::*;

    #[test]
    fn ordinary_reservations_keep_the_refund_mailbox_unallocated() {
        let usage = HeapBudgetUsage::new(4096);
        let before = usage.charged_bytes();
        let mut charge = usage.reserve(256).unwrap();
        charge.resize(512).unwrap();
        drop(charge);
        assert_eq!(usage.charged_bytes(), before);
        assert!(usage.0.shared_refunds.get().is_none());
    }

    #[test]
    fn shared_final_release_refunds_statistics_and_allocation_pressure() {
        let usage = HeapBudgetUsage::new(4096);
        let shared = usage.reserve_shared(1024).unwrap();
        let before = usage.charged_bytes();
        std::thread::spawn(move || drop(shared)).join().unwrap();
        assert_eq!(usage.charged_bytes(), before - 1024);
        let shared = usage.reserve_shared(1024).unwrap();
        let fill = usage.reserve(usage.remaining_bytes()).unwrap();
        std::thread::spawn(move || drop(shared)).join().unwrap();
        // No statistics read between the final release and the allocation.
        let reused = usage.reserve(1024).unwrap();
        assert_eq!(usage.charged_bytes(), usage.limit());
        drop((fill, reused));
        let final_owner = usage.reserve_shared(64).unwrap();
        drop(usage);
        std::thread::spawn(move || drop(final_owner))
            .join()
            .unwrap();
    }
}
