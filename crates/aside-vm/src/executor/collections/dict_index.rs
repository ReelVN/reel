//! Budgeted access to the dictionary-owned standard-library index.
use super::*;
use crate::payload::dict::{KEY_BYTES, MIN_INDEX_LEN};

impl Vm {
    pub(super) fn indexed_dict_candidate(
        &mut self,
        frame: &ScriptFrame,
        dict: Value,
        len: u32,
        meter: &mut Meter,
    ) -> Result<Option<u32>, VmError> {
        if len < MIN_INDEX_LEN {
            return Ok(None);
        }
        let key = self.value(frame.env, 2)?;
        if key.tag() != ValueTag::Object {
            return Ok(None);
        }
        let info = self.heap.info(key)?;
        if !matches!(info.kind, ObjectKind::String | ObjectKind::Bytes)
            || info.len as usize > KEY_BYTES
        {
            return Ok(None);
        }
        let allocation = self.heap.dict_index_bytes(dict)?;
        // Tree node searches and an optional insertion are logarithmic. Bound
        // both text reads before hashing; collision equality is charged normally.
        let work = 1
            + 2 * u64::from(info.len)
            + crate::payload::dict::search_work(len)
            + if allocation != 0 {
                2 * KEY_BYTES as u64
            } else {
                0
            };
        // Index storage is optional. A tight slice or full heap continues the
        // existing resumable scan without introducing allocation failures in reads.
        if !meter.admits(0, work, allocation) || allocation > self.heap.usage.remaining_bytes() {
            return Ok(None);
        }
        assert!(meter.take(0, work, allocation));
        let hash = self.heap.text_key_hash(key)?.unwrap();
        let from = frame.dict_work.unwrap().entry;
        Ok(Some(self.heap.dict_index_candidate(dict, hash, from)?))
    }
}
