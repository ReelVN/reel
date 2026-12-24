//! Ordered properties with an open-addressed index for larger proposals.
use super::*;
use crate::payload::dict::{HASH_THRESHOLD, index_bytes, mix64};
use hashbrown::HashTable;

pub(super) struct Records<T> {
    pub items: Vec<(PropertyId, T)>,
    index: HashTable<u32>,
}
impl<T> Default for Records<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            index: HashTable::new(),
        }
    }
}

fn hash(property: PropertyId) -> u64 {
    mix64(
        property.host.object_key().unwrap_or_default() ^ u64::from(property.field).rotate_left(32),
    )
}

pub(super) fn push<T>(heap: &mut Heap, items: &mut Vec<T>, value: T) -> Result<(), HeapError> {
    if items.len() == items.capacity() {
        let old = items.capacity();
        let extra = old.max(4);
        heap.ensure_bytes((extra * size_of::<T>()) as u64)?;
        items
            .try_reserve_exact(extra)
            .map_err(|_| HeapError::AllocationFailure)?;
        heap.charge_delta(
            (old * size_of::<T>()) as u64,
            (items.capacity() * size_of::<T>()) as u64,
        )?;
    }
    items.push(value);
    Ok(())
}

impl<T> Records<T> {
    pub fn clear(&mut self) {
        self.index.clear();
        self.items.clear();
    }
    pub fn capacity_bytes(&self) -> u64 {
        (self.items.capacity() * size_of::<(PropertyId, T)>() + self.index.allocation_size()) as u64
    }
    pub fn growth_work(&self) -> u64 {
        let len = self.items.len();
        let grow = len == self.items.capacity();
        let rehash = len + 1 >= HASH_THRESHOLD as usize && len >= self.index.capacity();
        (u64::from(grow) + u64::from(rehash)) * len as u64
    }
    pub fn position(&self, property: PropertyId) -> Option<usize> {
        if self.index.is_empty() {
            return self.items.iter().position(|(key, _)| key.same(property));
        }
        self.index
            .find(hash(property), |&i| self.items[i as usize].0.same(property))
            .map(|i| *i as usize)
    }
    pub fn insert(
        &mut self,
        heap: &mut Heap,
        property: PropertyId,
        data: T,
    ) -> Result<(), HeapError> {
        let next = u32::try_from(self.items.len() + 1).map_err(|_| HeapError::OutOfBounds)?;
        if next >= HASH_THRESHOLD && next as usize > self.index.capacity() {
            let old = self.index.allocation_size() as u64;
            heap.ensure_bytes(index_bytes(next) - old)?;
            self.index
                .try_reserve(next as usize - self.index.len(), |&i| {
                    hash(self.items[i as usize].0)
                })
                .map_err(|_| HeapError::AllocationFailure)?;
            debug_assert_eq!(self.index.allocation_size() as u64, index_bytes(next));
            heap.charge_delta(old, self.index.allocation_size() as u64)?;
        }
        push(heap, &mut self.items, (property, data))?;
        if next >= HASH_THRESHOLD {
            for i in self.index.len()..next as usize {
                self.index
                    .insert_unique(hash(self.items[i].0), i as u32, |_| unreachable!());
            }
        }
        Ok(())
    }
}
