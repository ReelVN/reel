//! Standard-library indexing for short immutable text keys. Ordered values
//! remain the source of truth; snapshots rebuild this index as lookups proceed.
use super::*;
use crate::payload::dict::{INDEX_BASE_BYTES, INDEX_ENTRY_BYTES, KEY_BYTES, TextIndex};

impl Heap {
    pub(crate) fn text_key_hash(&self, key: Value) -> Result<Option<u64>, HeapError> {
        if key.tag() != crate::ValueTag::Object {
            return Ok(None);
        }
        let object = self.object(self.key(key)?)?;
        if !matches!(object.kind, ObjectKind::String | ObjectKind::Bytes) {
            return Ok(None);
        }
        let Payload::Bytes(bytes) = &object.payload else {
            unreachable!()
        };
        if bytes.len as usize > KEY_BYTES {
            return Ok(None);
        }
        Ok(Some(crate::payload::dict::text_hash(
            object.kind == ObjectKind::String,
            bytes.segment(0),
        )))
    }

    /// Worst-case admission for adding one key. Each probe builds at most one
    /// index entry, so neither first use nor snapshot restore walks a whole dictionary.
    pub(crate) fn dict_index_bytes(&self, dict: Value) -> Result<u64, HeapError> {
        let entries = self.dict_read(dict)?;
        Ok(match &entries.data.index {
            None => INDEX_BASE_BYTES + INDEX_ENTRY_BYTES,
            Some(index) if index.scanned < entries.len() => INDEX_ENTRY_BYTES,
            _ => 0,
        })
    }

    /// Return the next hash candidate or dictionary length. Hash collisions still use
    /// Aside equality in the caller, one candidate at a time.
    pub(crate) fn dict_index_candidate(
        &mut self,
        dict_value: Value,
        hash: u64,
        from: u32,
    ) -> Result<u32, HeapError> {
        let object_key = self.key(dict_value)?;
        let Payload::Dict(dict) = &self.object(object_key)?.payload else {
            return Err(HeapError::WrongKind);
        };
        let len = dict.len();
        let scanned = dict.index.as_ref().map_or(0, |index| index.scanned);
        if let Some(index) = &dict.index {
            let candidate = index.candidate(hash, from);
            if candidate < scanned || scanned == len {
                return Ok(candidate.min(len));
            }
        }
        // Build from the first unindexed key even if a small-budget scan has
        // already passed it. Keep advancing the caller from its own position.
        let key = dict.values.get(scanned * 2).unwrap();
        let fingerprint = self.text_key_hash(key)?;
        let extra = u64::from(dict.index.is_none()) * INDEX_BASE_BYTES
            + u64::from(fingerprint.is_some()) * INDEX_ENTRY_BYTES;
        self.ensure_bytes(extra)?;
        self.charge(extra, 0);
        let object = self.objects.get_mut(object_key).unwrap();
        let Payload::Dict(dict) = &mut object.payload else {
            unreachable!()
        };
        let index = dict.index.get_or_insert_with(Box::<TextIndex>::default);
        if let Some(fingerprint) = fingerprint {
            index.entries.insert((fingerprint, scanned));
            index.reserved += INDEX_ENTRY_BYTES;
        }
        index.scanned += 1;
        object.charged += extra;
        // The existing prefix had no candidate. Only the newly inspected key
        // can match; a second tree search would repeat the same prefix lookup.
        Ok(if fingerprint == Some(hash) && scanned >= from {
            scanned
        } else {
            index.scanned.max(from).min(len)
        })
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
        let missing = crate::payload::dict::text_hash(true, b"missing");
        let mut position = 0;
        while position < 256 {
            position = heap.dict_index_candidate(dict, missing, position).unwrap();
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
        assert!(
            lookup(&heap, dict, "field-255", 4096).1 * 2 < lookup(&heap, dict, "field-255", 1).1
        );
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
