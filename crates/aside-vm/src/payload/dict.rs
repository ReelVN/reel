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
    let (chunks, rem) = bytes.as_chunks::<8>();
    for chunk in chunks {
        let word = u64::from_le_bytes(*chunk);
        h = (h.rotate_left(5) ^ word).wrapping_mul(FX_K);
    }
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

#[derive(Clone, Default)]
pub(crate) struct Dict {
    pub entries: Vec<(Value, Value)>,
    pub index: HashTable<u32>,
}

/// Conservative upper bound on `hashbrown::HashTable<u32>::allocation_size`
/// for `entries` elements, used for zero-allocation budget preflight.
/// Actual charges always use `HashTable::allocation_size()` after reservation.
pub(crate) fn index_bytes(entries: u32) -> u64 {
    if entries < HASH_THRESHOLD {
        return 0;
    }
    // `hashbrown` uses power-of-two bucket counts at a 7/8 load limit, storing
    // one `u32` and one control byte per bucket plus one trailing SIMD control
    // group (at most 16 bytes across supported targets).
    const MAX_CONTROL_GROUP_BYTES: u64 = 16;
    let buckets = (u64::from(entries) * 8 / 7)
        .checked_next_power_of_two()
        .unwrap_or(u64::MAX / 8);
    buckets
        .saturating_mul(size_of::<u32>() as u64 + 1)
        .saturating_add(MAX_CONTROL_GROUP_BYTES)
}

/// Checked upper bound on additional index bytes needed when growing from
/// `current_alloc` bytes to hold `entries` elements.
#[inline]
pub(crate) fn index_growth(current_alloc: usize, entries: u32) -> u64 {
    index_bytes(entries).saturating_sub(current_alloc as u64)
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
        let count = self.len().saturating_add(1);
        let mut bytes = self.growth();
        if count >= HASH_THRESHOLD && count as usize > self.index.capacity() {
            bytes = bytes.saturating_add(index_growth(self.index.allocation_size(), count));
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

    #[test]
    fn append_growth_is_checked_and_bounds_actual_index_allocation() {
        let mut dict = Dict::default();
        for count in 1..=64u32 {
            let growth = dict.append_growth();
            let old_index = dict.index.allocation_size() as u64;
            let old_entries = dict.entry_bytes();
            let extra = dict.growth();
            if extra != 0 {
                dict.grow(extra).unwrap();
            }
            dict.entries.push((Value::int(i64::from(count)), Value::NULL));
            if count >= HASH_THRESHOLD && count as usize > dict.index.capacity() {
                dict.index.reserve(count as usize - dict.index.len(), |_| 0);
            }
            let actual_delta = (dict.entry_bytes() - old_entries)
                + (dict.index.allocation_size() as u64).saturating_sub(old_index);
            assert!(
                growth >= actual_delta,
                "count={count}: preflight {growth} < actual {actual_delta}"
            );
        }
        // Even if index is over-allocated relative to entries.len(), append_growth never underflows.
        assert_eq!(index_growth(usize::MAX, HASH_THRESHOLD), 0);
    }
}
