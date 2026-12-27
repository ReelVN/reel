//! Row padding and mapping are private to the device. File and UI geometry
//! always describe tightly packed pixels.
pub(super) const PAGE: usize = 4096;

// vita-native f5b7243 gives payloads at least half an arena dedicated MAIN
// blocks. Keep smaller sprites in the shared heap and texture arenas.
pub(crate) fn importable([width, height]: [u32; 2]) -> bool {
    u64::from(width) * u64::from(height) >= (512 << 10) / 4
}

pub(crate) fn pitch(width: u32) -> usize {
    width.next_multiple_of(4) as usize * 4
}

pub(super) fn mapped_bytes([width, height]: [u32; 2]) -> usize {
    (pitch(width) * height as usize).next_multiple_of(PAGE)
}

/// Physical allocation for an admitted RGBA texture, including alignment slack.
pub fn artwork_capacity(size: [u32; 2]) -> usize {
    if importable(size) {
        mapped_bytes(size) + PAGE - 1
    } else {
        size[0] as usize * size[1] as usize * 4
    }
}
