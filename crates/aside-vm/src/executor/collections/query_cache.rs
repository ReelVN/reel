//! Non-owning positions for repeated string and integer queries. Full object
//! generations and dictionary structure guard hits. Restored VMs start cold.
use super::*;

const SLOTS: usize = 128;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum KeyKind {
    #[default]
    Text,
    Integer,
}

#[derive(Clone, Copy, Default)]
struct Entry {
    dict: u64,
    key: u64,
    version: u64,
    position: u32,
    kind: KeyKind,
}
pub(in crate::executor) struct Queries([Entry; SLOTS]);
impl Default for Queries {
    fn default() -> Self {
        Self([Entry::default(); SLOTS])
    }
}
impl Queries {
    fn slot(dict: u64, key: u64) -> usize {
        let hash = dict.wrapping_mul(0x9e37_79b9) ^ key.wrapping_mul(0x85eb_ca6b);
        ((hash ^ (hash >> 32)) as usize) & (SLOTS - 1)
    }
    fn key(heap: &Heap, value: Value) -> Option<(KeyKind, u64)> {
        if let Some(value) = heap.as_int(value) {
            Some((KeyKind::Integer, value as u64))
        } else {
            Some((KeyKind::Text, value.object_key()?))
        }
    }
    pub(super) fn get(&self, heap: &Heap, dict: Value, key: Value, version: u64) -> Option<u32> {
        let dict = dict.object_key()?;
        let (kind, key) = Self::key(heap, key)?;
        let entry = self.0[Self::slot(dict, key)];
        (entry.dict == dict && entry.key == key && entry.kind == kind && entry.version == version)
            .then_some(entry.position)
    }
    pub(super) fn remember(
        &mut self,
        heap: &Heap,
        dict: Value,
        key: Value,
        version: u64,
        position: u32,
    ) {
        let dict = dict.object_key().unwrap();
        let (kind, key) = Self::key(heap, key).unwrap();
        self.0[Self::slot(dict, key)] = Entry {
            dict,
            key,
            version,
            position,
            kind,
        };
    }
}

impl Vm {
    pub(super) fn query_key(
        &self,
        frame: &ScriptFrame,
        len: u32,
    ) -> Result<Option<Value>, VmError> {
        if len < 16
            || !matches!(
                frame.dict_work.unwrap().action,
                DictAction::Get(_)
                    | DictAction::PatternRead { .. }
                    | DictAction::GetDefault { .. }
                    | DictAction::HasOwn(_)
            )
        {
            return Ok(None);
        }
        let key = self.value(frame.env, 2)?;
        Ok((key.tag() == ValueTag::Int || self.is_text(key, ObjectKind::String)).then_some(key))
    }
}
