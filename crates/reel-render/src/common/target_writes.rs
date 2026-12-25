//! Frame-local initialization of pooled target uses. Allocation and first write
//! are separate events; sampling an unwritten source materializes transparent pixels.

#[derive(Default)]
pub(crate) struct TargetWrites {
    pending: smallvec::SmallVec<[u64; 1]>,
}

impl TargetWrites {
    pub(crate) fn begin(&mut self, slot: usize) {
        while slot / 64 >= self.pending.len() {
            self.pending.push(0);
        }
        self.pending[slot / 64] |= 1 << (slot % 64);
    }

    /// Whether this logical target use still needs its first complete initialization.
    pub(crate) fn pending(&self, slot: usize) -> bool {
        self.pending[slot / 64] & (1 << (slot % 64)) != 0
    }

    /// The first writer clears; later writers preserve earlier contents.
    pub(crate) fn take(&mut self, slot: usize) -> bool {
        let word = &mut self.pending[slot / 64];
        let bit = 1 << (slot % 64);
        let clear = *word & bit != 0;
        *word &= !bit;
        clear
    }
}
