use super::{GpuError, GpuLimits};
use reel_core::budget::{BudgetCategory, BudgetPool, BudgetTicket, QueueLimits};
pub(crate) struct Budgets {
    pub(crate) targets: BudgetPool,
    pub(crate) resources: BudgetPool,
    pub(crate) transient: BudgetPool,
}
pub(crate) struct Reservation {
    pub(crate) _shared: Option<BudgetTicket>,
    pub(crate) _local: BudgetTicket,
}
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
            transient: pool(BudgetCategory::Temporary, limits.transient_bytes),
        }
    }
    /// A cached physical target already owns a shared ticket. Charge this
    /// preparation once for its independent use of that allocation.
    pub(crate) fn borrow_target(&self, bytes: u64, limit: u64) -> Result<Reservation, GpuError> {
        let local = self.targets.reserve(bytes).map_err(|_| GpuError::Budget {
            domain: "offscreen targets",
            category: Some(BudgetCategory::Offscreen),
            requested: bytes,
            available: limit.saturating_sub(self.targets.usage().bytes),
        })?;
        Ok(Reservation {
            _shared: None,
            _local: local,
        })
    }

    /// Allow a recording to reserve metadata alongside the device work it
    /// describes without borrowing the whole command encoder.
    pub(crate) fn transient_reservations<'a>(
        &'a self,
        local: &'a Self,
        limit: u64,
        tickets: &'a mut Vec<Reservation>,
    ) -> impl FnMut(u64) -> Result<(), GpuError> + 'a {
        move |bytes| {
            tickets.push(reserve(
                &self.transient,
                &local.transient,
                bytes,
                limit,
                "transient",
            )?);
            Ok(())
        }
    }
}
pub(crate) fn reserve(
    pool: &BudgetPool,
    local: &BudgetPool,
    bytes: u64,
    limit: u64,
    domain: &'static str,
) -> Result<Reservation, GpuError> {
    // Test the preparation's own live demand first. Other preparations cannot
    // hide a request which already exceeds this preparation's own quota.
    let local = local.reserve(bytes).map_err(|_| GpuError::Budget {
        domain,
        category: Some(local.category()),
        requested: bytes,
        available: limit.saturating_sub(local.usage().bytes),
    })?;
    let shared = pool.reserve(bytes).map_err(|_| GpuError::Pressure {
        domain,
        category: Some(pool.category()),
        requested: bytes,
        available: limit.saturating_sub(pool.usage().bytes),
    })?;
    Ok(Reservation {
        _shared: Some(shared),
        _local: local,
    })
}
