//! Idle targets in submission order. The native owner keeps the budget lease.
use std::collections::VecDeque;

pub(crate) struct TargetPool<T>(VecDeque<([u32; 2], T)>);

impl<T> Default for TargetPool<T> {
    fn default() -> Self {
        Self(VecDeque::new())
    }
}

impl<T> TargetPool<T> {
    /// Check out one matching surface until the frame is submitted or abandoned.
    pub(crate) fn take(&mut self, size: [u32; 2], accepts: impl Fn(&T) -> bool) -> Option<T> {
        let index = self
            .0
            .iter()
            .position(|(extent, target)| *extent == size && accepts(target))?;
        self.0.remove(index).map(|(_, target)| target)
    }

    pub(crate) fn put(&mut self, size: [u32; 2], target: T) {
        self.0.push_back((size, target));
    }

    /// Reclaim the oldest allocation that can actually release its bytes.
    pub(crate) fn evict(&mut self, idle: impl Fn(&T) -> bool) -> bool {
        let Some(index) = self.0.iter().position(|(_, target)| idle(target)) else {
            return false;
        };
        self.0.remove(index);
        true
    }

    pub(crate) fn release_idle(&mut self, idle: impl Fn(&T) -> bool) {
        self.0.retain(|(_, target)| !idle(target));
    }
}
