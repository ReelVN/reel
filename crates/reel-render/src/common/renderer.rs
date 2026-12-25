#[cfg(feature = "wgpu")]
use super::GpuLimits;
use reel_core::budget::BudgetPool;
#[cfg(feature = "wgpu")]
use reel_core::budget::{BudgetCategory, QueueLimits};
pub(crate) struct Budgets {
    pub(crate) targets: BudgetPool,
    pub(crate) resources: BudgetPool,
}
#[cfg(feature = "wgpu")]
impl Budgets {
    pub(crate) fn new(limits: GpuLimits) -> Self {
        let pool = |category, max_bytes| {
            BudgetPool::new(
                category,
                QueueLimits {
                    max_requests: u32::MAX,
                    max_bytes,
                },
            )
        };
        Self {
            targets: pool(BudgetCategory::Offscreen, limits.target_bytes),
            resources: pool(BudgetCategory::GpuResource, limits.resource_bytes),
        }
    }
}
