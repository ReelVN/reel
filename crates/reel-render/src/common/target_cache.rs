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

    #[allow(dead_code)]
    pub(crate) fn release_idle(&mut self, idle: impl Fn(&T) -> bool) {
        self.0.retain(|(_, target)| !idle(target));
    }

    pub(crate) fn take_idle(&mut self, idle: impl Fn(&T) -> bool) -> Vec<T> {
        let mut evicted = Vec::new();
        let mut index = 0;
        while index < self.0.len() {
            if idle(&self.0[index].1) {
                if let Some((_, target)) = self.0.remove(index) {
                    evicted.push(target);
                }
            } else {
                index += 1;
            }
        }
        evicted
    }
}

/// A mask belongs to one immutable drawing and one physical raster.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct MaskKey {
    pub drawing: usize,
    pub id: u32,
    pub size: [u32; 2],
    pub transform: reel_ui::kurbo::Affine,
}

/// Already consumed targets are immediately writable. A mask can be read again
/// before its next write without pinning storage or extending the frame budget.
pub(crate) struct Scratch<T>(smallvec::SmallVec<[(Option<MaskKey>, T); 4]>);

impl<T> Default for Scratch<T> {
    fn default() -> Self {
        Self(Default::default())
    }
}

impl<T> Scratch<T> {
    pub fn take(&mut self, fits: impl Fn(&T) -> bool) -> Option<T> {
        let index = self.0.iter().rposition(|(_, target)| fits(target))?;
        Some(self.0.swap_remove(index).1)
    }

    pub fn mask(&mut self, key: MaskKey) -> Option<T> {
        let index = self.0.iter().position(|(tag, _)| *tag == Some(key))?;
        Some(self.0.swap_remove(index).1)
    }

    pub fn recycle(&mut self, target: T, mask: Option<MaskKey>) {
        self.0.push((mask, target));
    }
}
