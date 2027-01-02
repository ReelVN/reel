//! Ordered dictionary edges backed by a fast `hashbrown::HashTable<u32>` index.
use crate::{Value, ValueTag, HeapError};
use hashbrown::HashTable;

pub(crate) const HASH_THRESHOLD: u32 = 8;

#[inline]
pub(crate) fn mix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}

#[inline]
pub(crate) fn fast_hash_bytes(hash_key: &[u8; 32], tag: u8, bytes: &[u8]) -> u64 {
    let mut hasher = blake3::Hasher::new_keyed(hash_key);
    hasher.update(&[tag]);
    hasher.update(&(bytes.len() as u64).to_le_bytes());
    hasher.update(bytes);
    let digest = hasher.finalize();
    u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap())
}

#[inline]
fn fast_hash_tagged(hash_key: &[u8; 32], tag: u8, payload: &[u8]) -> u64 {
    let mut hasher = blake3::Hasher::new_keyed(hash_key);
    hasher.update(&[tag]);
    hasher.update(payload);
    let digest = hasher.finalize();
    u64::from_le_bytes(digest.as_bytes()[..8].try_into().unwrap())
}

#[inline]
pub(crate) fn fast_hash_scalar(heap: &crate::Heap, value: Value) -> Option<u64> {
    let key = &heap.dict_hash_key;
    match value.tag() {
        ValueTag::Null => Some(fast_hash_tagged(key, 0x10, &[])),
        ValueTag::Bool => Some(fast_hash_tagged(
            key,
            0x11,
            &[u8::from(value.as_bool().unwrap())],
        )),
        ValueTag::Int => Some(fast_hash_tagged(
            key,
            0x12,
            &heap.as_int(value)?.to_le_bytes(),
        )),
        ValueTag::Float => {
            let f = value.as_float().unwrap();
            if f.is_nan() {
                return None;
            }
            if f.fract() == 0.0 && ((i64::MIN as f64)..9_223_372_036_854_775_808.0).contains(&f) {
                return Some(fast_hash_tagged(key, 0x12, &(f as i64).to_le_bytes()));
            }
            Some(fast_hash_tagged(key, 0x13, &f.to_bits().to_le_bytes()))
        }
        ValueTag::Object => None,
    }
}

#[derive(Clone, Default)]
pub(crate) struct Dict {
    pub entries: Vec<(Value, Value)>,
    pub index: HashTable<u32>,
    // Immutable byte keys contribute one extra unit per complete 32-byte block.
    // Keep the sum in the payload so a rehash can be admitted in constant time.
    pub key_blocks: u64,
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
        assert_ne!(
            fast_hash_scalar(&heap, Value::int(1)),
            fast_hash_scalar(&heap, Value::float(1.5))
        );
        assert!(fast_hash_scalar(&heap, Value::float(f64::NAN)).is_none());
    }

    #[test]
    fn crafted_fx_k_colliding_16_byte_keys_do_not_collide_under_keyed_blake3() {
        const OLD_FX_K: u64 = 0x517c_c1b7_2722_0a95;
        let make_colliding_key = |w0: u64| -> [u8; 16] {
            let h0 = ((1u64.wrapping_mul(OLD_FX_K) ^ 16).rotate_left(5) ^ w0)
                .wrapping_mul(OLD_FX_K);
            let w1 = h0.rotate_left(5) ^ 0xdead_beef_cafe_babe;
            let mut key = [0u8; 16];
            key[..8].copy_from_slice(&w0.to_le_bytes());
            key[8..].copy_from_slice(&w1.to_le_bytes());
            key
        };

        let heap_a = crate::Heap::new(crate::SessionEpoch(7), Default::default()).unwrap();
        let heap_b = crate::Heap::new(crate::SessionEpoch(7), Default::default()).unwrap();
        let heap_c = crate::Heap::new(crate::SessionEpoch(8), Default::default()).unwrap();
        assert_eq!(heap_a.dict_hash_key, heap_b.dict_hash_key);
        assert_ne!(heap_a.dict_hash_key, heap_c.dict_hash_key);

        let mut hashes = std::collections::HashSet::new();
        for i in 0..64u64 {
            let bytes = make_colliding_key(i);
            let ha = fast_hash_bytes(&heap_a.dict_hash_key, 1, &bytes);
            let hb = fast_hash_bytes(&heap_b.dict_hash_key, 1, &bytes);
            assert_eq!(ha, hb, "same SessionEpoch must produce identical hashes");
            assert!(
                hashes.insert(ha),
                "crafted FX_K colliding key {i} must not collide under keyed blake3"
            );
        }
        let sample = make_colliding_key(0);
        assert_ne!(
            fast_hash_bytes(&heap_a.dict_hash_key, 1, &sample),
            fast_hash_bytes(&heap_c.dict_hash_key, 1, &sample)
        );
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
