//! Queue-ordered scratch targets. Every use is cleared and fully consumed within
//! its command buffer, so subsequent submissions can reuse the same allocations.
use super::{Gpu, GpuError, Quality, targets::Target};
use reel_core::budget::{BudgetPool, Domain};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

pub(super) struct Allocation {
    pub(super) target: Target,
    pub(super) bindings: super::bindings::Bindings,
    quality: Quality,
    pins: AtomicUsize,
    pool: BudgetPool,
    bytes: u64,
}
impl Drop for Allocation {
    fn drop(&mut self) {
        self.bindings.retire(&self.target.view);
        self.pool.release(Domain::Target, self.bytes)
    }
}
impl Allocation {
    pub(super) fn is_pinned(&self) -> bool {
        self.pins.load(Ordering::Acquire) != 0
    }
    pub(super) fn pin(&self) {
        self.pins.fetch_add(1, Ordering::AcqRel);
    }
    pub(super) fn unpin(&self) {
        self.pins.fetch_sub(1, Ordering::AcqRel);
    }
}

#[derive(Default)]
pub(super) struct TargetCache(Mutex<crate::common::target_cache::TargetPool<Arc<Allocation>>>);

pub(super) type Slots = smallvec::SmallVec<[Arc<Allocation>; 6]>;

pub(super) struct Checkout {
    cache: Arc<TargetCache>,
    pub(super) slots: Slots,
    borrowed: smallvec::SmallVec<[usize; 6]>,
}

impl Drop for Checkout {
    fn drop(&mut self) {
        if !self.borrowed.is_empty() {
            let mut cache = self.cache.0.lock().unwrap();
            for &index in &self.borrowed {
                let owner = &self.slots[index];
                cache.put(owner.target.size, owner.clone());
            }
        }
    }
}

impl Checkout {
    pub(super) fn submitted(mut self) -> Slots {
        self.borrowed.clear();
        std::mem::take(&mut self.slots)
    }

    pub(super) fn get(
        &mut self,
        gpu: &Gpu,
        size: [u32; 2],
        quality: Quality,
        pool: &BudgetPool,
        cost: u64,
    ) -> Result<Target, GpuError> {
        let mut cache = self.cache.0.lock().unwrap();
        let slot = self.slots.len();
        let owner = if let Some(owner) =
            cache.take(size, |owner| owner.quality == quality && !owner.is_pinned())
        {
            self.borrowed.push(slot);
            owner
        } else {
            while pool.try_reserve(Domain::Target, cost).is_err() {
                if !cache.evict(|target| Arc::strong_count(target) == 1) {
                    return Err(GpuError::Pressure {
                        domain: "targets",
                        category: Some(Domain::Target),
                        requested: cost,
                        available: pool.available(Domain::Target),
                    });
                }
            }
            drop(cache);
            Arc::new_cyclic(|owner| {
                let mut target = Target::new(&gpu.device, size, quality);
                target.allocation = Some(owner.clone());
                Allocation {
                    target,
                    quality,
                    bindings: gpu.bindings.clone(),
                    pins: AtomicUsize::new(0),
                    pool: pool.clone(),
                    bytes: cost,
                }
            })
        };
        let mut target = owner.target.clone();
        target.slot = slot;
        self.slots.push(owner);
        Ok(target)
    }
}

impl TargetCache {
    pub(super) fn checkout(self: &Arc<Self>) -> Checkout {
        Checkout {
            cache: self.clone(),
            slots: Default::default(),
            borrowed: Default::default(),
        }
    }

    /// Queue order serializes scratch writes. A retained read pins its owner.
    pub(super) fn publish(&self, slots: &[Arc<Allocation>]) {
        let mut cache = self.0.lock().unwrap();
        for owner in slots {
            cache.put(owner.target.size, owner.clone());
        }
    }

    pub(super) fn release_idle(&self) {
        let evicted = self
            .0
            .lock()
            .unwrap()
            .take_idle(|target| Arc::strong_count(target) == 1);
        drop(evicted);
    }
}
