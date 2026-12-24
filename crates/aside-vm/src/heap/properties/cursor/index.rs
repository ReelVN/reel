//! Critical-bit index for the ordered entries of a suspended proposal.
//! Odd links refer to entries. Even links refer to three little-endian words
//! containing the critical bit and its two children in the plan's byte buffer.
use super::*;

const KEY_BITS: u32 = u64::BITS + u32::BITS;
const WORD_BYTES: u32 = size_of::<u32>() as u32;
const BRANCH_WORDS: u32 = 3;
const BRANCH_BYTES: u32 = BRANCH_WORDS * WORD_BYTES;
// Critical bits strictly increase. Charge one bit and one child per branch.
pub(super) const PATH_WORK: u64 = KEY_BITS as u64 * 2;

impl PropertyId {
    fn index_bit(self, bit: u32) -> bool {
        let (host, field) = self.index_key();
        if bit < u64::BITS {
            (host >> (u64::BITS - 1 - bit)) & 1 != 0
        } else {
            (field >> (KEY_BITS - 1 - bit)) & 1 != 0
        }
    }

    fn first_different_bit(self, other: Self) -> u32 {
        let hosts = self.index_key().0 ^ other.index_key().0;
        if hosts == 0 {
            u64::BITS + (self.field ^ other.field).leading_zeros()
        } else {
            hosts.leading_zeros()
        }
    }
}

fn read_word(storage: &Bytes, slot: u32) -> Result<u32, HeapError> {
    let mut bytes = [0; WORD_BYTES as usize];
    let offset = slot.checked_mul(WORD_BYTES).ok_or(HeapError::OutOfBounds)?;
    if storage.read(offset, &mut bytes) != bytes.len() {
        return Err(HeapError::OutOfBounds);
    }
    Ok(u32::from_le_bytes(bytes))
}

impl Heap {
    fn set_index_link(&mut self, index: Value, slot: u32, value: u32) -> Result<(), HeapError> {
        self.charge_property_index(1);
        let key = self.key(index)?;
        let Payload::Bytes(bytes) = &mut self.objects.get_mut(key).unwrap().payload else {
            return Err(HeapError::WrongKind);
        };
        let offset = slot.checked_mul(WORD_BYTES).ok_or(HeapError::OutOfBounds)?;
        if offset
            .checked_add(WORD_BYTES)
            .is_none_or(|end| end > bytes.len())
        {
            return Err(HeapError::OutOfBounds);
        }
        bytes.overwrite(offset, &value.to_le_bytes());
        Ok(())
    }

    // A lookup follows the whole path. Insertion stops before the first bit
    // at or beyond the split and rewrites its incoming link after appending.
    fn cursor_path(
        &self,
        index: Value,
        mut link: u32,
        property: PropertyId,
        split: Option<u32>,
    ) -> Result<(u32, Option<u32>), HeapError> {
        if link & 1 != 0 {
            return Ok((link, None));
        }
        // The first attempted word is charged even if the buffer is invalid.
        self.charge_property_index(1);
        let Payload::Bytes(storage) = &self.object(self.key(index)?)?.payload else {
            return Err(HeapError::WrongKind);
        };
        let mut parent = None;
        loop {
            let branch = (link / 2) * BRANCH_WORDS;
            let bit = read_word(storage, branch)?;
            if split.is_some_and(|limit| bit >= limit) {
                break;
            }
            let slot = branch + 1 + u32::from(property.index_bit(bit));
            self.charge_property_index(1);
            link = read_word(storage, slot)?;
            parent = Some(slot);
            if link & 1 != 0 {
                break;
            }
            self.charge_property_index(1);
        }
        Ok((link, parent))
    }

    pub(super) fn cursor_leaf(
        &self,
        plan: Value,
        property: PropertyId,
    ) -> Result<Option<u32>, HeapError> {
        let root = self.cursor_number(plan, State::Root)? as u32;
        if root == EMPTY {
            return Ok(None);
        }
        let index = self.cursor_state(plan, State::Index)?;
        let (leaf, _) = self.cursor_path(index, root, property, None)?;
        Ok(Some(leaf / 2))
    }

    pub(in crate::heap::properties) fn cursor_property_read_work(
        &self,
        plan: Value,
    ) -> Result<u64, HeapError> {
        let index = self.cursor_state(plan, State::Index)?;
        let branches = self.info(index)?.len / BRANCH_BYTES;
        Ok(u64::from(branches.min(KEY_BITS)) * 2)
    }

    pub(super) fn insert_cursor_leaf(
        &mut self,
        plan: Value,
        property: PropertyId,
        previous: Option<u32>,
        count: u32,
    ) -> Result<(), HeapError> {
        let leaf = count
            .checked_mul(2)
            .and_then(|v| v.checked_add(1))
            .filter(|&value| value != EMPTY)
            .ok_or(HeapError::OutOfBounds)?;
        let Some(previous) = previous else {
            return self.cursor_set(plan, State::Root, u64::from(leaf));
        };

        let entries = self.cursor_records(plan)?;
        let bit = property.first_different_bit(entries.cursor_key(previous * FIELDS)?.0);
        let index = self.cursor_state(plan, State::Index)?;
        let root = self.cursor_number(plan, State::Root)? as u32;
        let (next, parent) = self.cursor_path(index, root, property, Some(bit))?;
        let reference = self.info(index)?.len / BRANCH_BYTES * 2;
        let words: [u32; BRANCH_WORDS as usize] = if property.index_bit(bit) {
            [bit, next, leaf]
        } else {
            [bit, leaf, next]
        };
        self.charge_property_index(u64::from(BRANCH_WORDS));
        let branch = words.map(u32::to_le_bytes);
        for chunk in branch
            .as_flattened()
            .chunks(self.limits.max_mutation_bytes as usize)
        {
            self.bytes_append(index, chunk)?;
        }
        if let Some(parent) = parent {
            self.set_index_link(index, parent, reference)
        } else {
            self.cursor_set(plan, State::Root, u64::from(reference))
        }
    }
}
