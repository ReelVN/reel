//! Ordered dictionary edges backed by a fast `hashbrown::HashTable<u32>` index.
use super::Values;
use crate::{Value, ValueTag};
use hashbrown::HashTable;
use std::cmp::Ordering;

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
pub(crate) fn fast_hash_scalar(value: Value) -> Option<u64> {
    match value.tag() {
        ValueTag::Null => Some(mix64(0x1111_2222_3333_4444)),
        ValueTag::Bool => Some(mix64(
            0x243f_6a88_85a3_08d3 ^ u64::from(value.as_bool().unwrap()),
        )),
        ValueTag::Int => Some(mix64(
            0x9e37_79b9_7f4a_7c15 ^ (value.as_int().unwrap() as u64),
        )),
        ValueTag::Float => {
            let f = value.as_float().unwrap();
            if f.is_nan() {
                return None;
            }
            if f == 0.0 {
                return Some(mix64(0x9e37_79b9_7f4a_7c15));
            }
            if f.fract() == 0.0 && f >= (i64::MIN as f64) && f < 9_223_372_036_854_775_808.0 {
                let i = f as i64;
                if Value::int(i).numeric_cmp(value) == Some(Ordering::Equal) {
                    return Some(mix64(0x9e37_79b9_7f4a_7c15 ^ (i as u64)));
                }
            }
            Some(mix64(0xb7e1_5162_8aed_2a6a ^ f.to_bits()))
        }
        ValueTag::Object => None,
    }
}

#[derive(Default)]
pub(crate) struct FastIndex {
    pub table: HashTable<u32>,
}

#[derive(Default)]
pub(crate) struct Dict {
    pub values: Values,
    pub fast: Option<Box<FastIndex>>,
}

impl Dict {
    /// Logical entries in the alternating key/value storage.
    #[inline]
    pub fn len(&self) -> u32 {
        self.values.len / 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numeric_key_hashes_match_numeric_equality() {
        assert_eq!(
            fast_hash_scalar(Value::int(0)),
            fast_hash_scalar(Value::float(0.0))
        );
        assert_eq!(
            fast_hash_scalar(Value::int(0)),
            fast_hash_scalar(Value::float(-0.0))
        );
        assert_eq!(
            fast_hash_scalar(Value::int(42)),
            fast_hash_scalar(Value::float(42.0))
        );
        assert_eq!(
            fast_hash_scalar(Value::int(-99)),
            fast_hash_scalar(Value::float(-99.0))
        );
        assert!(fast_hash_scalar(Value::float(f64::NAN)).is_none());
    }
}
