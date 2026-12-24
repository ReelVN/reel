//! O(1) `hashbrown::HashTable` lookup and incremental maintenance for `Dict`.
use super::*;
use crate::payload::dict::{
    FastIndex, HASH_THRESHOLD, fast_hash_bytes, fast_hash_scalar,
};
use hashbrown::HashTable;
use std::cmp::Ordering;

impl Heap {
    #[inline]
    pub(crate) fn fast_key_hash(&self, key: Value) -> Option<u64> {
        if key.tag() != crate::ValueTag::Object {
            return fast_hash_scalar(key);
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
        Some(fast_hash_bytes(tag, bytes.as_slice()))
    }

    #[inline]
    pub(crate) fn fast_key_eq(&self, a: Value, b: Value) -> bool {
        if a.same_bits(b) {
            return true;
        }
        let at = a.tag();
        let bt = b.tag();
        if at != crate::ValueTag::Object && bt != crate::ValueTag::Object {
            return matches!(at, crate::ValueTag::Int | crate::ValueTag::Float)
                && matches!(bt, crate::ValueTag::Int | crate::ValueTag::Float)
                && a.numeric_cmp(b) == Some(Ordering::Equal);
        }
        if at != crate::ValueTag::Object || bt != crate::ValueTag::Object {
            return false;
        }
        let (Ok(ka), Ok(kb)) = (self.key(a), self.key(b)) else {
            return false;
        };
        let (Ok(oa), Ok(ob)) = (self.object(ka), self.object(kb)) else {
            return false;
        };
        if oa.kind != ob.kind || !matches!(oa.kind, ObjectKind::String | ObjectKind::Bytes) {
            return false;
        }
        let (Payload::Bytes(ba), Payload::Bytes(bb)) = (&oa.payload, &ob.payload) else {
            return false;
        };
        ba.as_slice() == bb.as_slice()
    }

    #[inline]
    pub(crate) fn key_equals_str(&self, key: Value, name: &[u8]) -> bool {
        if key.tag() != crate::ValueTag::Object {
            return false;
        }
        let Ok(k) = self.key(key) else {
            return false;
        };
        let Ok(obj) = self.object(k) else {
            return false;
        };
        if obj.kind != ObjectKind::String {
            return false;
        }
        let Payload::Bytes(bytes) = &obj.payload else {
            return false;
        };
        bytes.as_slice() == name
    }

    /// O(1) lookup for fast keys (`Null`, `Bool`, `Int`, non-NaN `Float`, `String`, `Bytes`).
    /// Returns `None` if `key` is not a fast-hashable key (e.g. `NaN`, `Tuple`, or unhashable).
    #[inline]
    pub(crate) fn dict_fast_find(&self, dict: &Dict, key: Value) -> Option<Option<u32>> {
        let hash = self.fast_key_hash(key)?;
        if let Some(fast) = &dict.fast {
            let found = fast
                .table
                .find(hash, |&pos| {
                    let stored = dict.values.get(pos * 2).unwrap();
                    self.fast_key_eq(stored, key)
                })
                .copied();
            return Some(found);
        }
        let slice = dict.values.as_slice();
        let pairs = slice.len() / 2;
        for pos in 0..pairs {
            if self.fast_key_eq(slice[pos * 2], key) {
                return Some(Some(pos as u32));
            }
        }
        Some(None)
    }

    /// Zero-allocation lookup by `&str` key (used by `MemberGet`, `MemberSet`, and host reads).
    #[inline]
    pub(crate) fn dict_fast_find_str(&self, dict: &Dict, name: &str) -> Option<u32> {
        let bytes = name.as_bytes();
        if let Some(fast) = &dict.fast {
            let hash = fast_hash_bytes(1, bytes);
            return fast
                .table
                .find(hash, |&pos| {
                    let stored = dict.values.get(pos * 2).unwrap();
                    self.key_equals_str(stored, bytes)
                })
                .copied();
        }
        let slice = dict.values.as_slice();
        let pairs = slice.len() / 2;
        for pos in 0..pairs {
            if self.key_equals_str(slice[pos * 2], bytes) {
                return Some(pos as u32);
            }
        }
        None
    }

    pub(crate) fn dict_index_rebuild(&mut self, object_key: HeapKey) {
        let len = {
            let Some(obj) = self.objects.get(object_key) else {
                return;
            };
            let Payload::Dict(dict) = &obj.payload else {
                return;
            };
            dict.len()
        };
        if len < HASH_THRESHOLD {
            return;
        }
        let mut table = HashTable::with_capacity(len as usize);
        {
            let obj = self.objects.get(object_key).unwrap();
            let Payload::Dict(dict) = &obj.payload else {
                unreachable!()
            };
            for pos in 0..len {
                let k = dict.values.get(pos * 2).unwrap();
                if let Some(hash) = self.fast_key_hash(k) {
                    table.insert_unique(hash, pos, |&existing| {
                        let ek = dict.values.get(existing * 2).unwrap();
                        self.fast_key_hash(ek).unwrap_or(0)
                    });
                }
            }
        }
        let obj = self.objects.get_mut(object_key).unwrap();
        let Payload::Dict(dict) = &mut obj.payload else {
            unreachable!()
        };
        dict.fast = Some(Box::new(FastIndex { table }));
    }

    /// Incrementally update `fast` after appending entry `pos` to `object_key`.
    pub(crate) fn dict_index_on_append(&mut self, object_key: HeapKey, pos: u32, key_value: Value) {
        let (len, existing_fast) = {
            let obj = self.objects.get_mut(object_key).unwrap();
            let Payload::Dict(dict) = &mut obj.payload else {
                unreachable!()
            };
            (dict.len(), dict.fast.take())
        };
        if let Some(mut fast) = existing_fast {
            if let Some(hash) = self.fast_key_hash(key_value) {
                let obj = self.objects.get(object_key).unwrap();
                let Payload::Dict(dict) = &obj.payload else {
                    unreachable!()
                };
                fast.table.insert_unique(hash, pos, |&existing| {
                    let ek = dict.values.get(existing * 2).unwrap();
                    self.fast_key_hash(ek).unwrap_or(0)
                });
            }
            let obj = self.objects.get_mut(object_key).unwrap();
            let Payload::Dict(dict) = &mut obj.payload else {
                unreachable!()
            };
            dict.fast = Some(fast);
        } else if len >= HASH_THRESHOLD {
            self.dict_index_rebuild(object_key);
        }
    }

    /// O(1) candidate lookup for general-path dict operations.
    /// Returns `Some(pos)` (exact match `>= from` or `len` if absent) for fast keys,
    /// or `None` for complex/unhashable keys that require general scan/validation.
    pub(crate) fn dict_index_candidate(
        &mut self,
        dict_value: Value,
        key: Value,
        from: u32,
    ) -> Result<Option<u32>, HeapError> {
        let object_key = self.key(dict_value)?;
        let (len, needs_build) = {
            let Payload::Dict(dict) = &self.object(object_key)?.payload else {
                return Err(HeapError::WrongKind);
            };
            (dict.len(), dict.len() >= HASH_THRESHOLD && dict.fast.is_none())
        };
        if needs_build {
            self.dict_index_rebuild(object_key);
        }
        let Payload::Dict(dict) = &self.object(object_key)?.payload else {
            unreachable!()
        };
        let Some(found) = self.dict_fast_find(dict, key) else {
            return Ok(None);
        };
        Ok(Some(match found {
            Some(pos) if pos >= from => pos,
            _ => len,
        }))
    }

    /// Fast O(1) read of a plain, non-model, non-reactive dictionary by `&str` key.
    #[inline]
    pub(crate) fn dict_plain_get_str(&self, dict_value: Value, name: &str) -> Option<Value> {
        if self.reactive_evaluating() {
            return None;
        }
        let obj = self.object(self.key(dict_value).ok()?).ok()?;
        if obj.kind != ObjectKind::Dict || obj.model || obj.property_owner().is_some() {
            return None;
        }
        let Payload::Dict(dict) = &obj.payload else {
            return None;
        };
        let pos = self.dict_fast_find_str(dict, name)?;
        dict.values.get(pos * 2 + 1)
    }

    /// Fast O(1) read of a plain, non-model, non-reactive dictionary by `Value` key.
    #[inline]
    pub(crate) fn dict_plain_get(&self, dict_value: Value, key: Value) -> Option<Value> {
        if self.reactive_evaluating() {
            return None;
        }
        let obj = self.object(self.key(dict_value).ok()?).ok()?;
        if obj.kind != ObjectKind::Dict || obj.model || obj.property_owner().is_some() {
            return None;
        }
        let Payload::Dict(dict) = &obj.payload else {
            return None;
        };
        let pos = self.dict_fast_find(dict, key)??;
        dict.values.get(pos * 2 + 1)
    }

    /// Fast O(1) write lookup on a plain writable dictionary.
    /// Returns `Some((pos, len))` where `pos < len` overwrites and `pos == len` appends.
    #[inline]
    pub(crate) fn dict_plain_set_lookup(
        &self,
        dict_value: Value,
        key: Value,
    ) -> Option<(u32, u32)> {
        if self.reactive_evaluating() {
            return None;
        }
        let obj = self.object(self.key(dict_value).ok()?).ok()?;
        if obj.kind != ObjectKind::Dict
            || obj.model
            || obj.readonly_collection
            || obj.property_owner().is_some()
        {
            return None;
        }
        let Payload::Dict(dict) = &obj.payload else {
            return None;
        };
        let found = self.dict_fast_find(dict, key)?;
        let len = dict.len();
        Some((found.unwrap_or(len), len))
    }

    /// Fast O(1) overwrite lookup on a plain writable dictionary by `&str` key.
    #[inline]
    pub(crate) fn dict_plain_overwrite_str(&self, dict_value: Value, name: &str) -> Option<u32> {
        if self.reactive_evaluating() {
            return None;
        }
        let obj = self.object(self.key(dict_value).ok()?).ok()?;
        if obj.kind != ObjectKind::Dict
            || obj.model
            || obj.readonly_collection
            || obj.property_owner().is_some()
        {
            return None;
        }
        let Payload::Dict(dict) = &obj.payload else {
            return None;
        };
        self.dict_fast_find_str(dict, name)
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
        let obj = self.objects.get_mut(key).unwrap();
        let Payload::Dict(dict) = &mut obj.payload else {
            return Err(HeapError::WrongKind);
        };
        dict.values.set(position * 2 + 1, value);
        self.changes.record_content_write(key, obj);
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

    fn lookup(heap: &Heap, dict: Value, key: &str, budget: u32) -> (Option<Value>, u32) {
        let mut cursor = heap.dict_own_string_lookup(dict, key).unwrap();
        let mut work = 0;
        loop {
            let progress = heap.dict_own_string_step(&mut cursor, budget).unwrap();
            assert!(progress.work <= budget);
            work += progress.work;
            if let DictLookupStatus::Complete(value) = progress.status {
                return (value, work);
            }
        }
    }

    #[test]
    fn host_reads_share_the_index_and_keep_small_budget_and_append_semantics() {
        let (mut heap, dict) = populated();
        for budget in [1, 7, 4096] {
            assert_eq!(
                lookup(&heap, dict, "field-255", budget).0.unwrap().as_int(),
                Some(255)
            );
            assert!(lookup(&heap, dict, "missing", budget).0.is_none());
        }
        let key = heap.dict_key(dict, 255).unwrap();
        heap.dict_store(dict, 255, key, Value::NULL).unwrap();
        assert!(
            lookup(&heap, dict, "field-255", 4096)
                .0
                .unwrap()
                .same_bits(Value::NULL)
        );
        let key = heap.alloc_string("appended").unwrap();
        heap.dict_store(dict, 256, key, Value::int(99)).unwrap();
        assert_eq!(
            lookup(&heap, dict, "appended", 4096).0.unwrap().as_int(),
            Some(99)
        );
        heap.clear_collection(dict).unwrap();
        heap.dict_store(dict, 0, key, Value::int(100)).unwrap();
        assert_eq!(
            lookup(&heap, dict, "appended", 4096).0.unwrap().as_int(),
            Some(100)
        );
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
