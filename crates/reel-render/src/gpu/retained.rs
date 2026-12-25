//! Native owners of asynchronous retained-result preparation.
use super::{Quality, renderer::Inflight, target_cache::Allocation};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub(super) struct TransitionOutput {
    pub read: TransitionRead,
    pub target: super::targets::Target,
}

/// A retained picture can stay in the scratch pool while its readers hold the pixels.
/// The inline lease occupies the same storage as the previous allocation owner.
pub(super) struct TransitionRead(Arc<Allocation>);
impl TransitionRead {
    pub(super) fn new(allocation: Arc<Allocation>) -> Self {
        allocation.pin();
        Self(allocation)
    }

    #[cfg(all(test, feature = "gpu-tests"))]
    pub(super) fn allocation(&self) -> &Arc<Allocation> {
        &self.0
    }
}
impl Clone for TransitionRead {
    fn clone(&self) -> Self {
        Self::new(self.0.clone())
    }
}
impl Drop for TransitionRead {
    fn drop(&mut self) {
        self.0.unpin();
    }
}

pub(super) struct Pending {
    pub notify_ready: bool,
    pub flight: Inflight,
}
/// A starting tier for consecutive recordings. Actual target requests enforce the budget.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Workload {
    pub size: [u32; 2],
    pub commands: usize,
    pub masks: usize,
    pub transitions: usize,
}
#[derive(Default)]
pub(super) struct Cache {
    pub inputs: crate::common::retained::Cache<TransitionOutput, Quality>,
    pub pending: Mutex<Vec<Pending>>,
    pub ceiling: Mutex<Option<(Workload, Quality)>>,
    pub epoch: Mutex<Option<reel_core::identity::SurfaceEpoch>>,
}
