//! O(1) `hashbrown::HashTable` lookup and incremental maintenance for `Dict`.
use super::*;
use crate::payload::dict::{HASH_THRESHOLD, fast_hash_bytes, fast_hash_scalar};
use hashbrown::HashTable;
use std::cmp::Ordering;

impl Heap {
    #[inline]
    pub(crate) fn fast_key_hash(&self, key: Value) -> Option<u64> {
        if key.tag() != crate::ValueTag::Object {
            return fast_hash_scalar(self, key);
        }
        let object = self.object(self.key(key).ok()?).ok()?;
        let tag = match object.kind {
            ObjectKind::String => 1,
            ObjectKind::Bytes => 2,
            _ => return None,
        };
        let Payload::Bytes(bytes) = &object.payload else {
            unreachable!()
        };
        Some(fast_hash_bytes(&self.dict_hash_key, tag, bytes.as_slice()))
    }

    #[inline]
    pub(crate) fn fast_key_eq(&self, a: Value, b: Value) -> (bool, u64) {
        if a.same_bits(b) {
            return (true, 1);
        }
        let at = a.tag();
        let bt = b.tag();
        if at != crate::ValueTag::Object && bt != crate::ValueTag::Object {
            let eq = matches!(at, crate::ValueTag::Int | crate::ValueTag::Float)
                && matches!(bt, crate::ValueTag::Int | crate::ValueTag::Float)
                && self.numeric_cmp(a, b) == Some(Ordering::Equal);
            return (eq, 1);
        }
        if at != crate::ValueTag::Object || bt != crate::ValueTag::Object {
            return (false, 1);
        }
        let (Ok(ka), Ok(kb)) = (self.key(a), self.key(b)) else {
            return (false, 1);
        };
        let (Ok(oa), Ok(ob)) = (self.object(ka), self.object(kb)) else {
            return (false, 1);
        };
        if oa.kind != ob.kind || !matches!(oa.kind, ObjectKind::String | ObjectKind::Bytes) {
            return (false, 1);
        }
        let (Payload::Bytes(ba), Payload::Bytes(bb)) = (&oa.payload, &ob.payload) else {
            return (false, 1);
        };
        let sa = ba.as_slice();
        let sb = bb.as_slice();
        if sa.len() != sb.len() {
            return (false, 1);
        }
        let blocks = (sa.len() / 32) as u64;
        (sa == sb, 1 + blocks)
    }

    #[inline]
    pub(crate) fn key_equals_str(&self, key: Value, name: &[u8]) -> (bool, u64) {
        if key.tag() != crate::ValueTag::Object {
            return (false, 1);
        }
        let Ok(k) = self.key(key) else {
            return (false, 1);
        };
        let Ok(obj) = self.object(k) else {
            return (false, 1);
        };
        if obj.kind != ObjectKind::String {
            return (false, 1);
        }
        let Payload::Bytes(bytes) = &obj.payload else {
            return (false, 1);
        };
        let slice = bytes.as_slice();
        if slice.len() != name.len() {
            return (false, 1);
        }
        let blocks = (slice.len() / 32) as u64;
        (slice == name, 1 + blocks)
    }

    /// O(1) lookup for fast keys (`Null`, `Bool`, `Int`, non-NaN `Float`, `String`, `Bytes`).
    /// Returns `None` if `key` is not a fast-hashable key (e.g. `NaN`, `Tuple`, or unhashable).
    /// Also returns total probe comparison cost (each key comparison plus compared 32-byte blocks).
    #[inline]
    pub(crate) fn dict_fast_find(&self, dict: &Dict, key: Value) -> Option<(Option<u32>, u64)> {
        let hash = self.fast_key_hash(key)?;
        let mut probe_work = 0u64;
        if dict.index.capacity() != 0 {
            let found = dict
                .index
                .find(hash, |&pos| {
                    let (eq, cost) = self.fast_key_eq(dict.entries[pos as usize].0, key);
                    probe_work = probe_work.saturating_add(cost);
                    eq
                })
                .copied();
            return Some((found, probe_work));
        }
        let found = dict
            .entries
            .iter()
            .position(|&(stored, _)| {
                let (eq, cost) = self.fast_key_eq(stored, key);
                probe_work = probe_work.saturating_add(cost);
                eq
            })
            .map(|pos| pos as u32);
        Some((found, probe_work))
    }

    /// Zero-allocation lookup by `&str` key (used by `GetFieldIC`, `SetFieldIC`, and host reads).
    /// Also returns total probe comparison cost (each key comparison plus compared 32-byte blocks).
    #[inline]
    pub(crate) fn dict_fast_find_str(&self, dict: &Dict, name: &str) -> (Option<u32>, u64) {
        let bytes = name.as_bytes();
        let mut probe_work = 0u64;
        if dict.index.capacity() != 0 {
            let hash = fast_hash_bytes(&self.dict_hash_key, 1, bytes);
            let found = dict
                .index
                .find(hash, |&pos| {
                    let (eq, cost) = self.key_equals_str(dict.entries[pos as usize].0, bytes);
                    probe_work = probe_work.saturating_add(cost);
                    eq
                })
                .copied();
            return (found, probe_work);
        }
        let found = dict
            .entries
            .iter()
            .position(|&(stored, _)| {
                let (eq, cost) = self.key_equals_str(stored, bytes);
                probe_work = probe_work.saturating_add(cost);
                eq
            })
            .map(|pos| pos as u32);
        (found, probe_work)
    }

    pub(super) fn build_dict_index(
        &self,
        entries: &[(Value, Value)],
        count: u32,
        old_bytes: u64,
        pending: u64,
    ) -> Result<HashTable<u32>, HeapError> {
        let mut table = HashTable::new();
        if count < HASH_THRESHOLD {
            return Ok(table);
        }
        let estimate = crate::payload::dict::index_growth(old_bytes as usize, count);
        self.ensure_bytes(pending.saturating_add(estimate))?;
        table
            .try_reserve(count as usize, |_| unreachable!())
            .map_err(|_| HeapError::AllocationFailure)?;
        let actual = (table.allocation_size() as u64).saturating_sub(old_bytes);
        if actual > estimate {
            self.ensure_bytes(pending.saturating_add(actual))?;
        }
        for (pos, &(key, _)) in entries.iter().enumerate() {
            if let Some(hash) = self.fast_key_hash(key) {
                table.insert_unique(hash, pos as u32, |_| unreachable!("reserved for all keys"));
            }
        }
        Ok(table)
    }

    /// Estimate work required if appending to `dict_value` will trigger a table rehash.
    /// Returns `0` for overwrites and non-growing appends.
    #[inline]
    pub(crate) fn dict_rehash_work(
        &self,
        dict_value: Value,
        append: bool,
    ) -> Result<u64, HeapError> {
        if !append {
            return Ok(0);
        }
        let object_key = self.key(dict_value)?;
        let Payload::Dict(dict) = &self.object(object_key)?.payload else {
            return Err(HeapError::WrongKind);
        };
        let count = dict.len().saturating_add(1);
        if count < HASH_THRESHOLD || dict.index.capacity() >= count as usize {
            return Ok(0);
        }
        Ok(u64::from(dict.len()) + dict.key_blocks)
    }

    // Build before publishing a new entry. Failed admission drops the new table
    // and leaves the original index, insertion order and values untouched.
    pub(in crate::heap) fn reserve_dict_index(
        &mut self,
        key: ObjRef,
        count: u32,
        pending: u64,
    ) -> Result<(), HeapError> {
        let Payload::Dict(dict) = &self.objects.get(key).unwrap().payload else {
            unreachable!()
        };
        if count < HASH_THRESHOLD || dict.index.capacity() >= count as usize {
            return Ok(());
        }
        let old = dict.index.allocation_size() as u64;
        let index = self.build_dict_index(&dict.entries, count, old, pending)?;
        let new = index.allocation_size() as u64;
        self.charge_delta(old, new)?;
        let object = self.objects.get_mut(key).unwrap();
        let Payload::Dict(dict) = &mut object.payload else {
            unreachable!()
        };
        dict.index = index;
        Ok(())
    }

    /// Exact index or insertion position along with probe work. Compound keys require a resumable scan.
    pub(crate) fn dict_index_candidate(
        &self,
        dict_value: Value,
        key: Value,
    ) -> Result<Option<(u32, u64)>, HeapError> {
        let object_key = self.key(dict_value)?;
        let Payload::Dict(dict) = &self.object(object_key)?.payload else {
            return Err(HeapError::WrongKind);
        };
        Ok(self
            .dict_fast_find(dict, key)
            .map(|(pos, probe_work)| (pos.unwrap_or(dict.len()), probe_work)))
    }

    /// Charge byte keys in blocks before walking the payload for hashing or comparison.
    #[inline]
    pub(crate) fn dict_key_work(&self, key: Value) -> Result<u64, HeapError> {
        if key.tag() != crate::ValueTag::Object {
            return Ok(0);
        }
        let read = self.read_object(key)?;
        Ok(match read.kind() {
            ObjectKind::String | ObjectKind::Bytes => u64::from(read.len() / 32),
            _ => 0,
        })
    }

    /// Only reactive reads and observable writes need a property commit
    /// when the key can be resolved without an equality cursor.
    /// Return its resolved position, optional value, whether the hint already hit, and probe work.
    #[inline]
    pub(crate) fn dict_point(
        &self,
        read: ObjectRead<'_>,
        key: Value,
        name: Option<&str>,
        hint: crate::executor::DictHint,
        write: bool,
    ) -> Option<(u32, Option<Value>, bool, u64)> {
        let object = read.object;
        if self.reactive_evaluating() || (write && object.observable(&self.changes)) {
            return None;
        }
        let Payload::Dict(dict) = &object.payload else {
            unreachable!()
        };
        let mut probe_work = 0u64;
        match hint {
            crate::executor::DictHint::Trusted(position) => {
                return Some((
                    position,
                    dict.entries.get(position as usize).map(|entry| entry.1),
                    true,
                    0,
                ));
            }
            crate::executor::DictHint::Positional(p0, p1) => {
                if let Some(name) = name {
                    let bytes = name.as_bytes();
                    if let Some(&(stored_key, value)) = dict.entries.get(p0 as usize) {
                        let (eq, cost) = self.key_equals_str(stored_key, bytes);
                        probe_work = probe_work.saturating_add(cost);
                        if eq {
                            return Some((p0, Some(value), true, probe_work));
                        }
                    }
                    if let Some(p1) = p1
                        && let Some(&(stored_key, value)) = dict.entries.get(p1 as usize)
                    {
                        let (eq, cost) = self.key_equals_str(stored_key, bytes);
                        probe_work = probe_work.saturating_add(cost);
                        if eq {
                            return Some((p1, Some(value), true, probe_work));
                        }
                    }
                }
            }
            crate::executor::DictHint::Miss => {}
        }
        let (pos, find_work) = match name {
            Some(name) => self.dict_fast_find_str(dict, name),
            None => self.dict_fast_find(dict, key)?,
        };
        probe_work = probe_work.saturating_add(find_work);
        Some(match pos {
            Some(index) => (index, Some(dict.entries[index as usize].1), false, probe_work),
            None => (dict.len(), None, false, probe_work),
        })
    }

    /// Fast overwrite of an already-resolved slot in a plain writable dictionary.
    #[inline]
    pub(crate) fn dict_overwrite_plain(
        &mut self,
        dict_value: Value,
        position: u32,
        value: Value,
    ) -> Result<(), HeapError> {
        self.barrier(value)?;
        let key = self.key(dict_value)?;
        let obj = self.begin_slot_write(key, false, Some(position))?;
        let Payload::Dict(dict) = &mut obj.payload else {
            return Err(HeapError::WrongKind);
        };
        dict.entries[position as usize].1 = value;
        Ok(())
    }

    /// Full contiguous slice for a `String` or `Bytes` object.
    #[inline]
    pub(crate) fn byte_slice(&self, object: Value) -> Result<&[u8], HeapError> {
        let obj = self.object(self.key(object)?)?;
        let Payload::Bytes(bytes) = &obj.payload else {
            return Err(HeapError::WrongKind);
        };
        Ok(bytes.as_slice())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{GcBudget, GcPhase, HeapLimits};

    fn populated() -> (Heap, Value) {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let dict = heap.alloc_dict().unwrap();
        for position in 0..256 {
            let key = heap.alloc_string(&format!("field-{position}")).unwrap();
            heap.dict_store(dict, position, key, Value::int(i64::from(position)))
                .unwrap();
        }
        (heap, dict)
    }

    #[test]
    fn rehash_includes_long_keys_and_ignores_overwrites() {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let mut entries = Vec::new();
        let dict = heap.alloc_dict().unwrap();
        let mut expected = 0;
        for i in 0..HASH_THRESHOLD - 1 {
            let key = heap.alloc_string(&format!("{i:064}")).unwrap();
            entries.push((key, Value::NULL));
            heap.dict_store(dict, i, key, Value::NULL).unwrap();
            expected += 1 + heap.dict_key_work(key).unwrap();
        }
        let ordered = heap.alloc_ordered_dict(&entries).unwrap();
        for target in [dict, ordered] {
            heap.dict_store(target, 0, entries[0].0, Value::int(1))
                .unwrap();
            assert_eq!(heap.dict_rehash_work(target, false).unwrap(), 0);
            assert_eq!(heap.dict_rehash_work(target, true).unwrap(), expected);
        }
    }

    #[test]
    fn incremental_collection_refunds_the_complete_index() {
        let (mut heap, _) = populated();
        heap.begin_collection().unwrap();
        let mut steps = 0;
        while heap.phase() != GcPhase::Idle {
            let progress = heap
                .gc_step(GcBudget {
                    units: 1,
                    ..GcBudget::default()
                })
                .unwrap();
            assert!(progress.units <= 1);
            steps += 1;
            assert!(steps < 20_000);
        }
        assert_eq!(heap.stats().live_objects, 0);
        assert_eq!(heap.stats().payload_bytes, 0);
    }
}
