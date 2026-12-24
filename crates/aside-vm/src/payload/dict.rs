//! Ordered dictionary edges backed by a fast `hashbrown::HashTable<u32>` index.
use crate::{Value, ValueTag, HeapError};
use hashbrown::HashTable;

pub(crate) const HASH_THRESHOLD: u32 = 8;

const FX_K: u64 = 0x517c_c1b7_2722_0a95;

#[inline]
pub(crate) fn mix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}

#[inline]
pub(crate) fn fast_hash_bytes(tag: u8, bytes: &[u8]) -> u64 {
    let mut h: u64 = (tag as u64).wrapping_mul(FX_K) ^ (bytes.len() as u64);
    let mut chunks = bytes.chunks_exact(8);
    for chunk in chunks.by_ref() {
        let word = u64::from_le_bytes(chunk.try_into().unwrap());
        h = (h.rotate_left(5) ^ word).wrapping_mul(FX_K);
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let mut tail = [0u8; 8];
        tail[..rem.len()].copy_from_slice(rem);
        let word = u64::from_le_bytes(tail);
        h = (h.rotate_left(5) ^ word).wrapping_mul(FX_K);
    }
    mix64(h)
}

#[inline]
pub(crate) fn fast_hash_scalar(heap: &crate::Heap, value: Value) -> Option<u64> {
    match value.tag() {
        ValueTag::Null => Some(mix64(0x1111_2222_3333_4444)),
        ValueTag::Bool => Some(mix64(
            0x243f_6a88_85a3_08d3 ^ u64::from(value.as_bool().unwrap()),
        )),
        ValueTag::Int => Some(mix64(0x9e37_79b9_7f4a_7c15 ^ (heap.as_int(value)? as u64))),
        ValueTag::Float => {
            let f = value.as_float().unwrap();
            if f.is_nan() {
                return None;
            }
            if f.fract() == 0.0 && ((i64::MIN as f64)..9_223_372_036_854_775_808.0).contains(&f) {
                return Some(mix64(0x9e37_79b9_7f4a_7c15 ^ (f as i64 as u64)));
            }
            Some(mix64(0xb7e1_5162_8aed_2a6a ^ f.to_bits()))
        }
        ValueTag::Object => None,
    }
}

#[derive(Default)]
pub(crate) struct Dict {
    pub entries: Vec<(Value, Value)>,
    pub index: HashTable<u32>,
}

// The pinned hashbrown 0.17.2 table holds one u32 and one control byte per
// bucket plus a trailing control group. From eight keys on the load limit is 7/8.
// Keep this preflight in sync with HashTable::allocation_size on each target.
pub(crate) fn index_bytes(entries: u32) -> u64 {
    if entries < HASH_THRESHOLD {
        return 0;
    }
    let group = if cfg!(all(
        target_feature = "sse2",
        any(target_arch = "x86", target_arch = "x86_64")
    )) {
        16
    } else if cfg!(any(
        target_pointer_width = "64",
        target_arch = "wasm32",
        target_arch = "aarch64",
        target_arch = "x86_64"
    )) {
        8
    } else {
        4
    };
    let buckets = (u64::from(entries) * 8 / 7).next_power_of_two();
    buckets * (size_of::<u32>() as u64 + 1) + group
}

impl Dict {
    #[inline]
    pub fn entry_bytes(&self) -> u64 {
        (self.entries.capacity() * size_of::<(Value, Value)>()) as u64
    }

    pub fn growth(&self) -> u64 {
        if self.entries.len() == self.entries.capacity() {
            self.entry_bytes()
                .max(2 * size_of::<(Value, Value)>() as u64)
        } else {
            0
        }
    }

    pub fn grow(&mut self, extra: u64) -> Result<(), HeapError> {
        let capacity = self.entries.capacity() + extra as usize / size_of::<(Value, Value)>();
        self.entries
            .try_reserve_exact(capacity - self.entries.len())
            .map_err(|_| HeapError::AllocationFailure)
    }

    pub fn edge(&self, position: u32) -> Option<Value> {
        let &(key, value) = self.entries.get(position as usize / 2)?;
        Some(if position.is_multiple_of(2) {
            key
        } else {
            value
        })
    }

    pub(crate) fn append_growth(&self) -> u64 {
        let count = self.len() + 1;
        let mut bytes = self.growth();
        if count >= HASH_THRESHOLD && count as usize > self.index.capacity() {
            bytes += index_bytes(count) - self.index.allocation_size() as u64;
        }
        bytes
    }

    #[inline]
    pub fn len(&self) -> u32 {
        self.entries.len() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_key_hashes_match_numeric_equality() {
        let heap = crate::Heap::new(crate::SessionEpoch(1), Default::default()).unwrap();
        assert_eq!(
            fast_hash_scalar(&heap, Value::int(0)),
            fast_hash_scalar(&heap, Value::float(0.0))
        );
        assert_eq!(
            fast_hash_scalar(&heap, Value::int(0)),
            fast_hash_scalar(&heap, Value::float(-0.0))
        );
        assert_eq!(
            fast_hash_scalar(&heap, Value::int(42)),
            fast_hash_scalar(&heap, Value::float(42.0))
        );
        assert_eq!(
            fast_hash_scalar(&heap, Value::int(-99)),
            fast_hash_scalar(&heap, Value::float(-99.0))
        );
        assert!(fast_hash_scalar(&heap, Value::float(f64::NAN)).is_none());
    }
}
