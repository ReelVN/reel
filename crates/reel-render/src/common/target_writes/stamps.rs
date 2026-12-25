//! Sparse frame-local lease observations for completed ordinary effect outputs.

/// Valid only in the TargetWrites preparation that created this observation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Stamp {
    slot: usize,
    version: u64,
}
struct Watched {
    slot: usize,
    version: u64,
}
#[derive(Default)]
pub(super) struct Stamps(Vec<Watched>);
impl Stamps {
    pub(super) fn begin(&mut self, slot: usize) {
        if let Ok(index) = self.0.binary_search_by_key(&slot, |watched| watched.slot) {
            self.0[index].version = self.0[index]
                .version
                .checked_add(1)
                .expect("bounded preparation target leases");
        }
    }
    pub(super) fn watch(&mut self, slot: usize) -> Stamp {
        let index = match self.0.binary_search_by_key(&slot, |watched| watched.slot) {
            Ok(index) => index,
            Err(index) => {
                self.0.insert(index, Watched { slot, version: 0 });
                index
            }
        };
        Stamp {
            slot,
            version: self.0[index].version,
        }
    }
    pub(super) fn is_current(&self, stamp: Stamp) -> bool {
        self.0
            .binary_search_by_key(&stamp.slot, |watched| watched.slot)
            .is_ok_and(|index| self.0[index].version == stamp.version)
    }
}

#[cfg(test)]
mod tests {
    use super::super::TargetWrites;
    #[test]
    fn reuse_invalidates_only_the_observed_physical_slot() {
        let mut writes = TargetWrites::default();
        writes.begin(129);
        writes.take(129);
        let original = writes.watch(129);
        writes.begin(0);
        let other = writes.watch(0);
        assert!(writes.is_current(original));
        // Sampling an initialized source and checking initialization do not
        // start another writable lease.
        assert!(!writes.take(129));
        assert!(!writes.pending(129));
        assert!(writes.is_current(original));
        writes.begin(129);
        assert!(!writes.is_current(original));
        assert!(writes.is_current(other));
        let next = writes.watch(129);
        assert_ne!(next, original);
        assert!(writes.is_current(next));
    }
}
