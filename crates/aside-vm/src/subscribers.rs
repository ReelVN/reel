//! Field-indexed reactive subscriber storage with O(1) indexed swap-remove and
//! single-handle GC tracing across all buckets.
use crate::payload::dict::{index_growth, mix64};
use crate::{HeapError, Value};
use hashbrown::HashTable;

const SMALL_BUCKET: usize = 4;
const SMALL_FIELDS: usize = 4;

pub(crate) const BASE_BYTES: u64 = size_of::<ReactiveSubscribers>() as u64;

#[inline]
fn hash_weak(weak: Value) -> u64 {
    mix64(weak.object_key().unwrap_or(0))
}

#[inline]
fn hash_field(field: u32) -> u64 {
    mix64(u64::from(field))
}

#[inline]
fn vec_growth_bytes<T>(len: usize, cap: usize) -> u64 {
    if len < cap {
        return 0;
    }
    let next = if cap == 0 { 4 } else { cap.saturating_mul(2) };
    ((next - cap) * size_of::<T>()) as u64
}

#[derive(Clone, Default)]
pub(crate) struct SubscriberBucket {
    pub entries: Vec<Value>,
    index: HashTable<u32>,
}

impl SubscriberBucket {
    pub fn capacity_bytes(&self) -> u64 {
        (self.entries.capacity() * size_of::<Value>()) as u64 + self.index.allocation_size() as u64
    }

    pub fn reserve_growth_bytes(&self) -> u64 {
        let mut bytes = vec_growth_bytes::<Value>(self.entries.len(), self.entries.capacity());
        let next_len = self.entries.len() + 1;
        if next_len > SMALL_BUCKET && next_len > self.index.capacity() {
            bytes += index_growth(self.index.allocation_size(), next_len as u32);
        }
        bytes
    }

    pub fn reserve_one(&mut self) -> Result<(), HeapError> {
        if self.entries.len() == self.entries.capacity() {
            let add = if self.entries.capacity() == 0 {
                4
            } else {
                self.entries.capacity()
            };
            self.entries
                .try_reserve_exact(add)
                .map_err(|_| HeapError::AllocationFailure)?;
        }
        let next_len = self.entries.len() + 1;
        if next_len > SMALL_BUCKET && next_len > self.index.capacity() {
            let entries = &self.entries;
            self.index
                .try_reserve(next_len - self.index.len(), |&pos| {
                    hash_weak(entries[pos as usize])
                })
                .map_err(|_| HeapError::AllocationFailure)?;
        }
        Ok(())
    }

    #[inline]
    pub fn find(&self, weak: Value) -> Option<usize> {
        if self.index.is_empty() {
            return self.entries.iter().position(|v| v.same_bits(weak));
        }
        self.index
            .find(hash_weak(weak), |&pos| {
                self.entries[pos as usize].same_bits(weak)
            })
            .map(|&pos| pos as usize)
    }

    /// Insert `weak` if not already present. Caller must have called `reserve_one`.
    pub fn insert(&mut self, weak: Value) -> bool {
        if self.find(weak).is_some() {
            return false;
        }
        let pos = self.entries.len() as u32;
        self.entries.push(weak);
        // A nonempty index must cover every live entry, including inserts
        // after the bucket has shrunk below the indexing threshold.
        if !self.index.is_empty() || self.entries.len() > SMALL_BUCKET {
            if self.index.is_empty() {
                for (i, &v) in self.entries.iter().enumerate() {
                    self.index
                        .insert_unique(hash_weak(v), i as u32, |_| unreachable!());
                }
            } else {
                self.index
                    .insert_unique(hash_weak(weak), pos, |_| unreachable!());
            }
        }
        true
    }

    /// Swap-remove entry at `pos`. Returns `Some(moved)` if another value was
    /// swapped into `pos` (so the caller can apply the GC write barrier).
    pub fn swap_remove_at(&mut self, pos: usize) -> Option<Value> {
        let removed = self.entries[pos];
        let last_idx = self.entries.len() - 1;
        let last = self.entries[last_idx];
        if !self.index.is_empty() {
            if let Ok(entry) = self.index.find_entry(hash_weak(removed), |&i| {
                i as usize == pos && self.entries[i as usize].same_bits(removed)
            }) {
                entry.remove();
            }
            if pos != last_idx
                && let Some(slot) = self.index.find_mut(hash_weak(last), |&i| {
                    i as usize == last_idx && self.entries[i as usize].same_bits(last)
                })
            {
                *slot = pos as u32;
            }
        }
        self.entries.swap_remove(pos);
        if pos != last_idx { Some(last) } else { None }
    }

    /// Remove `weak` in O(1). Returns `None` if absent, `Some(moved)` if removed.
    pub fn remove(&mut self, weak: Value) -> Option<Option<Value>> {
        let pos = self.find(weak)?;
        Some(self.swap_remove_at(pos))
    }
}

#[derive(Clone, Default)]
pub(crate) struct ReactiveSubscribers {
    pub whole: SubscriberBucket,
    pub fields: Vec<(u32, SubscriberBucket)>,
    field_index: HashTable<u32>,
    total: u32,
}

impl ReactiveSubscribers {
    pub fn new() -> Box<Self> {
        Box::new(Self::default())
    }

    #[inline]
    pub fn len(&self) -> u32 {
        self.total
    }

    #[inline]
    pub fn has_edges(&self) -> bool {
        self.total != 0
    }

    pub fn capacity_bytes(&self) -> u64 {
        size_of::<Self>() as u64
            + self.whole.capacity_bytes()
            + (self.fields.capacity() * size_of::<(u32, SubscriberBucket)>()) as u64
            + self
                .fields
                .iter()
                .map(|(_, b)| b.capacity_bytes())
                .sum::<u64>()
            + self.field_index.allocation_size() as u64
    }

    #[inline]
    pub fn field_bucket_index(&self, field: u32) -> Option<usize> {
        if self.field_index.is_empty() {
            return self.fields.iter().position(|&(f, _)| f == field);
        }
        self.field_index
            .find(hash_field(field), |&idx| {
                self.fields[idx as usize].0 == field
            })
            .map(|&idx| idx as usize)
    }

    pub fn reserve_growth_bytes(&self, field: Option<u32>) -> u64 {
        match field {
            None => self.whole.reserve_growth_bytes(),
            Some(f) => {
                if let Some(idx) = self.field_bucket_index(f) {
                    self.fields[idx].1.reserve_growth_bytes()
                } else {
                    let mut bytes = vec_growth_bytes::<(u32, SubscriberBucket)>(
                        self.fields.len(),
                        self.fields.capacity(),
                    );
                    let next_fields = self.fields.len() + 1;
                    if next_fields > SMALL_FIELDS && next_fields > self.field_index.capacity() {
                        bytes +=
                            index_growth(self.field_index.allocation_size(), next_fields as u32);
                    }
                    // Initial allocation for the new bucket (4 Value slots).
                    bytes += (4 * size_of::<Value>()) as u64;
                    bytes
                }
            }
        }
    }

    pub fn reserve_slot(&mut self, field: Option<u32>) -> Result<(), HeapError> {
        match field {
            None => self.whole.reserve_one(),
            Some(f) => {
                if let Some(idx) = self.field_bucket_index(f) {
                    self.fields[idx].1.reserve_one()
                } else {
                    if self.fields.len() == self.fields.capacity() {
                        let add = if self.fields.capacity() == 0 {
                            4
                        } else {
                            self.fields.capacity()
                        };
                        self.fields
                            .try_reserve_exact(add)
                            .map_err(|_| HeapError::AllocationFailure)?;
                    }
                    let next_fields = self.fields.len() + 1;
                    if next_fields > SMALL_FIELDS && next_fields > self.field_index.capacity() {
                        let fields = &self.fields;
                        self.field_index
                            .try_reserve(next_fields - self.field_index.len(), |&idx| {
                                hash_field(fields[idx as usize].0)
                            })
                            .map_err(|_| HeapError::AllocationFailure)?;
                    }
                    let mut bucket = SubscriberBucket::default();
                    bucket.reserve_one()?;
                    let idx = self.fields.len() as u32;
                    self.fields.push((f, bucket));
                    if self.fields.len() > SMALL_FIELDS {
                        if self.field_index.is_empty() {
                            for (i, &(fld, _)) in self.fields.iter().enumerate() {
                                self.field_index.insert_unique(
                                    hash_field(fld),
                                    i as u32,
                                    |_| unreachable!(),
                                );
                            }
                        } else {
                            self.field_index
                                .insert_unique(hash_field(f), idx, |_| unreachable!());
                        }
                    }
                    Ok(())
                }
            }
        }
    }

    pub fn insert(&mut self, field: Option<u32>, weak: Value) -> bool {
        let added = match field {
            None => self.whole.insert(weak),
            Some(f) => {
                let idx = self
                    .field_bucket_index(f)
                    .expect("bucket reserved before insert");
                self.fields[idx].1.insert(weak)
            }
        };
        if added {
            self.total += 1;
        }
        added
    }

    pub fn remove(&mut self, field: Option<u32>, weak: Value) -> Option<Option<Value>> {
        let removed = match field {
            None => self.whole.remove(weak),
            Some(f) => {
                let idx = self.field_bucket_index(f)?;
                self.fields[idx].1.remove(weak)
            }
        };
        if removed.is_some() {
            self.total -= 1;
        }
        removed
    }

    pub fn swap_remove_whole(&mut self, pos: usize) -> Option<Value> {
        self.total -= 1;
        self.whole.swap_remove_at(pos)
    }

    pub fn swap_remove_field(&mut self, bucket_idx: usize, pos: usize) -> Option<Value> {
        self.total -= 1;
        self.fields[bucket_idx].1.swap_remove_at(pos)
    }

    #[inline]
    pub fn edge_segment(&self, mut cursor: u32) -> Option<&[Value]> {
        let whole_len = self.whole.entries.len() as u32;
        if cursor < whole_len {
            return Some(&self.whole.entries[cursor as usize..]);
        }
        cursor -= whole_len;
        for (_, bucket) in &self.fields {
            let len = bucket.entries.len() as u32;
            if cursor < len {
                return Some(&bucket.entries[cursor as usize..]);
            }
            cursor -= len;
        }
        None
    }

    #[inline]
    pub fn edge(&self, cursor: u32) -> Option<Value> {
        self.edge_segment(cursor).map(|seg| seg[0])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn indexed_bucket_shrinks_and_regrows_without_losing_subscribers() {
        let mut bucket = SubscriberBucket::default();
        for key in 1..=6 {
            bucket.reserve_one().unwrap();
            assert!(bucket.insert(Value::object(key)));
        }
        for key in 1..=4 {
            assert!(bucket.remove(Value::object(key)).is_some());
        }
        for key in 7..=10 {
            bucket.reserve_one().unwrap();
            assert!(bucket.insert(Value::object(key)));
            assert!(!bucket.insert(Value::object(key)));
            assert!(bucket.find(Value::object(key)).is_some());
        }
        for key in 5..=10 {
            assert!(bucket.remove(Value::object(key)).is_some());
        }
        assert!(bucket.entries.is_empty());
    }
}
