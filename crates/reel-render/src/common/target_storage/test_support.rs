//! CPU-only target accounting shared by the animation and blend tests.
use super::{GpuError, area};
use crate::common::{target_cache, target_plan};
use reel_core::budget::{BudgetCategory, BudgetPool, BudgetTicket, QueueLimits};
use std::sync::Arc;

pub(super) fn cost(size: [u32; 2]) -> Result<u64, GpuError> {
    Ok(area(size) * 4)
}

fn pool(bytes: u64) -> BudgetPool {
    BudgetPool::new(
        BudgetCategory::Offscreen,
        QueueLimits {
            max_requests: u32::MAX,
            max_bytes: bytes,
        },
    )
}

pub(super) struct Residency {
    pub(super) data: BudgetPool,
    pub(super) metadata: BudgetPool,
    metadata_limit: u64,
    pub(super) cache: target_cache::Cache<Arc<BudgetTicket>>,
    pub(super) previous: Vec<([u32; 2], Arc<BudgetTicket>)>,
    pub(super) created: usize,
}

impl Residency {
    pub(super) fn new(data_limit: u64, metadata_limit: u64) -> Self {
        Self {
            data: pool(data_limit),
            metadata: pool(metadata_limit),
            metadata_limit,
            cache: Default::default(),
            previous: Vec::new(),
            created: 0,
        }
    }

    #[track_caller]
    pub(super) fn submit(&mut self, requirements: &target_plan::Requirements) {
        let mut flight = Vec::new();
        for (size, count) in requirements.iter() {
            for index in 0..count as usize {
                let owner = if let Some(owner) = self.cache.get(size, index) {
                    owner.clone()
                } else {
                    let owner = Arc::new(self.data.reserve(cost(size).unwrap()).unwrap());
                    self.cache
                        .reserve(1, &self.metadata, self.metadata_limit)
                        .unwrap();
                    assert!(self.cache.insert(size, owner.clone()));
                    self.created += 1;
                    owner
                };
                flight.push((size, owner));
            }
        }
        self.cache.submitted();
        for (size, owner) in &flight {
            self.cache
                .mark_used(*size, |cached| Arc::ptr_eq(cached, owner));
        }
        // Two preparations overlap until the previous frame is retired.
        self.previous = flight;
    }

    #[track_caller]
    pub(super) fn retire(mut self) {
        self.cache
            .release_idle(|owner| Arc::strong_count(owner) == 1);
        assert!(self.data.usage().bytes != 0);
        self.previous.clear();
        self.cache
            .release_idle(|owner| Arc::strong_count(owner) == 1);
        assert_eq!(self.data.usage().bytes, 0);
        assert_eq!(self.metadata.usage().bytes, 0);
    }
}
