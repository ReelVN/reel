//! Reading queues share the VM heap budget, including replacement storage.
use super::AdapterError;
use aside_vm::{Heap, HeapReservation};
use std::{
    collections::{VecDeque, vec_deque},
    ops::{Index, IndexMut},
};

// Field order releases the allocation before refunding its reservation.
pub(super) struct ChargedQueue<T> {
    data: VecDeque<T>,
    _charge: Option<HeapReservation>,
}

impl<T> Default for ChargedQueue<T> {
    fn default() -> Self {
        Self {
            data: VecDeque::new(),
            _charge: None,
        }
    }
}

impl<T> ChargedQueue<T> {
    // Admit before acquiring roots, committing a VM response or starting IO.
    pub(super) fn reserve_one(&mut self, heap: &Heap) -> Result<(), AdapterError> {
        if self.len() < self.data.capacity() {
            return Ok(());
        }
        let capacity = self
            .len()
            .max(4)
            .checked_mul(2)
            .ok_or(AdapterError::Allocation)?;
        let bytes = capacity
            .checked_mul(size_of::<T>())
            .ok_or(AdapterError::Allocation)?;
        let mut charge = heap.budget_usage().reserve(bytes as u64)?;
        let mut data = VecDeque::new();
        data.try_reserve_exact(capacity)
            .map_err(|_| AdapterError::Allocation)?;
        if data.capacity() != capacity {
            charge.resize((data.capacity() * size_of::<T>()) as u64)?;
        }
        data.append(&mut self.data);
        *self = Self {
            data,
            _charge: Some(charge),
        };
        Ok(())
    }

    pub(super) fn push_reserved(&mut self, item: T) {
        assert!(
            self.len() < self.data.capacity(),
            "missing queue reservation"
        );
        self.data.push_back(item);
    }

    // A replacement session adopts the existing storage only after admission.
    pub(super) fn release_if_empty(&mut self) {
        if self.is_empty() {
            *self = Self::default();
        }
    }

    pub(super) fn len(&self) -> usize {
        self.data.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub(super) fn items(&self) -> &VecDeque<T> {
        &self.data
    }

    pub(super) fn iter(&self) -> vec_deque::Iter<'_, T> {
        self.data.iter()
    }

    pub(super) fn to_vec(&self) -> Vec<T>
    where
        T: Clone,
    {
        self.data.iter().cloned().collect()
    }

    pub(super) fn from_vec(heap: &Heap, items: Vec<T>) -> Result<Self, AdapterError> {
        if items.is_empty() {
            return Ok(Self::default());
        }
        let mut queue = Self::default();
        for item in items {
            queue.reserve_one(heap)?;
            queue.push_reserved(item);
        }
        Ok(queue)
    }

    pub(super) fn iter_mut(&mut self) -> vec_deque::IterMut<'_, T> {
        self.data.iter_mut()
    }

    pub(super) fn rotate_front(&mut self) {
        self.data.rotate_left(1);
    }

    pub(super) fn pop_front(&mut self) -> Option<T> {
        self.data.pop_front()
    }

    pub(super) fn pop_back(&mut self) -> Option<T> {
        self.data.pop_back()
    }

    pub(super) fn remove(&mut self, index: usize) -> Option<T> {
        self.data.remove(index)
    }
}

impl<T> Index<usize> for ChargedQueue<T> {
    type Output = T;

    fn index(&self, index: usize) -> &T {
        &self.data[index]
    }
}

impl<T> IndexMut<usize> for ChargedQueue<T> {
    fn index_mut(&mut self, index: usize) -> &mut T {
        &mut self.data[index]
    }
}
