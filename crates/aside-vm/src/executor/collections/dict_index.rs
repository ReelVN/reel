//! O(1) dictionary lookup candidate resolution for general-path dict operations.
use super::*;
use crate::payload::dict::HASH_THRESHOLD;

impl Vm {
    pub(super) fn indexed_dict_candidate(
        &mut self,
        frame: &ScriptFrame,
        dict: Value,
        len: u32,
        meter: &mut Meter,
    ) -> Result<Option<u32>, VmError> {
        if len < HASH_THRESHOLD {
            return Ok(None);
        }
        let key = self.value(frame.env, 2)?;
        let work = self.heap.dict_key_work(key)? + 1;
        if !meter.admits(0, work + 1, 0) {
            return Ok(None);
        }
        let from = frame.dict_work.unwrap().entry;
        let Some(candidate) = self.heap.dict_index_candidate(dict, key, from)? else {
            return Ok(None);
        };
        assert!(meter.take(0, work, 0));
        if candidate <= from {
            return Ok(None);
        }
        Ok(Some(candidate))
    }
}
