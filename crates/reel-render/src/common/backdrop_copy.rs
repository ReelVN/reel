//! Integer-grid background snapshots shared by texture-transfer backends.
use super::scissor::Scissor;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Region {
    pub source_origin: [u32; 2],
    pub destination_origin: [u32; 2],
    pub extent: [u32; 2],
}

impl Region {
    /// Both surfaces use the supplied sample count. Callers select matching
    /// copy-compatible formats and retain the original background read order.
    pub fn new(
        source_storage: [u32; 2],
        destination_storage: [u32; 2],
        source: Scissor,
        destination: Scissor,
        samples: u32,
    ) -> Option<Self> {
        if samples != 1
            || source.empty()
            || source.width != destination.width
            || source.height != destination.height
            || !contains(source_storage, source)
            || !contains(destination_storage, destination)
        {
            return None;
        }
        Some(Self {
            source_origin: [source.x, source.y],
            destination_origin: [destination.x, destination.y],
            extent: [source.width, source.height],
        })
    }

    /// A partial first write still needs initialized padding and unused pixels.
    pub fn overwrites_destination(self, storage: [u32; 2]) -> bool {
        self.destination_origin == [0; 2] && self.extent == storage
    }
}

fn contains(storage: [u32; 2], rect: Scissor) -> bool {
    rect.x
        .checked_add(rect.width)
        .is_some_and(|x| x <= storage[0])
        && rect
            .y
            .checked_add(rect.height)
            .is_some_and(|y| y <= storage[1])
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn copies_preserve_sample_count_bounds_and_full_initialization() {
        let full = Scissor::full([65, 11]);
        let copy = Region::new([65, 11], [65, 11], full, full, 1).unwrap();
        assert!(copy.overwrites_destination([65, 11]));
        assert!(!copy.overwrites_destination([96, 32]));
        assert!(Region::new([65, 11], [65, 11], full, full, 4).is_none());
        assert!(Region::new([64, 11], [65, 11], full, full, 1).is_none());
        assert!(Region::new([65, 11], [65, 10], full, full, 1).is_none());
        assert!(Region::new([65, 11], [65, 11], full, Scissor { width: 64, ..full }, 1).is_none());
    }
}
