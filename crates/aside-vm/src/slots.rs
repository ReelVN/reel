//! Direct single-level generational slot storage backed by `slotmap`.
use crate::{HeapBudgetUsage, HeapError};
use slotmap::{Key, KeyData, SlotMap, new_key_type};

new_key_type! { pub(crate) struct HeapKey; pub(crate) struct RootKey; pub(crate) struct RangeKey; }

#[inline]
pub(crate) fn heap_key(raw: u64) -> Option<HeapKey> {
    let data = KeyData::from_ffi(raw);
    // from_ffi normalizes even generations: reject anything not a genuine round trip.
    (data.as_ffi() == raw).then(|| data.into())
}

#[inline]
pub(crate) fn generation<K: Key>(key: K) -> u32 {
    (key.data().as_ffi() >> 32) as u32
}

#[inline]
pub(crate) fn index<K: Key>(key: K) -> usize {
    key.data().as_ffi() as u32 as usize
}

pub(crate) enum Slot<T> {
    Occupied(T),
    Retired,
}

/// Direct single-level generational object table (no secondary page indirection).
pub(crate) struct ObjectSlots<T>(Slots<HeapKey, T>);

impl<T> ObjectSlots<T> {
    pub fn new(initial: usize, limit: usize, retirement_version: u32) -> Self {
        Self(Slots::new(initial, limit, retirement_version))
    }

    #[inline]
    pub fn full(&self) -> bool {
        self.0.full()
    }

    #[inline]
    pub fn reserve_one(&mut self, usage: &HeapBudgetUsage) -> Result<(), HeapError> {
        self.0.reserve_one(usage)?;
        Ok(())
    }

    pub(crate) fn allocation_bytes(&self, additional: usize) -> u64 {
        let Some(capacity) = self.0.growth_capacity_for(additional) else {
            return 0;
        };
        Slots::<HeapKey, T>::bytes_for(capacity)
    }

    #[inline]
    pub fn insert(&mut self, value: T) -> HeapKey {
        self.0.insert(value)
    }

    #[inline]
    pub fn get(&self, key: HeapKey) -> Option<&T> {
        self.0.get(key)
    }

    #[inline]
    pub fn get_mut(&mut self, key: HeapKey) -> Option<&mut T> {
        self.0.get_mut(key)
    }

    #[inline]
    pub fn remove(&mut self, key: HeapKey) -> Option<T> {
        self.0.remove(key)
    }

    #[inline]
    pub fn occupied(&self) -> usize {
        self.0.occupied()
    }

    #[inline]
    pub fn retired(&self) -> usize {
        self.0.retired()
    }

    #[inline]
    pub fn reserved_bytes(&self) -> u64 {
        self.0.reserved_bytes()
    }

    #[inline]
    pub fn bytes_for(initial: usize) -> u64 {
        Slots::<HeapKey, T>::bytes_for(initial)
    }

    pub fn drop_storage(&mut self) {
        self.0.drop_storage();
    }
}

pub(crate) struct Slots<K: Key, T> {
    map: Option<SlotMap<K, Slot<T>>>,
    limit: usize,
    retired: usize,
    retirement_version: u32,
}

impl<K: Key, T> Slots<K, T> {
    pub fn new(initial: usize, limit: usize, retirement_version: u32) -> Self {
        Self {
            map: Some(SlotMap::with_capacity_and_key(initial)),
            limit,
            retired: 0,
            retirement_version,
        }
    }

    #[inline]
    pub fn full(&self) -> bool {
        self.map.as_ref().unwrap().len() >= self.limit
    }

    #[inline]
    pub fn growth_capacity(&self) -> Option<usize> {
        self.growth_capacity_for(1)
    }

    #[inline]
    pub fn growth_capacity_for(&self, additional: usize) -> Option<usize> {
        let map = self.map.as_ref().unwrap();
        let required = map.len() + additional;
        (required > map.capacity()).then(|| ((map.capacity() + 1) * 2).max(4).max(required + 1) - 1)
    }

    #[inline]
    pub fn admits(&self, additional: usize) -> bool {
        self.map.as_ref().unwrap().len() + additional <= self.limit
    }

    #[inline]
    pub fn reserve_one(&mut self, usage: &HeapBudgetUsage) -> Result<u64, HeapError> {
        self.reserve(usage, 1)
    }

    pub fn reserve(
        &mut self,
        usage: &HeapBudgetUsage,
        additional: usize,
    ) -> Result<u64, HeapError> {
        let Some(capacity) = self.growth_capacity_for(additional) else {
            return Ok(0);
        };
        let old = self.reserved_bytes();
        let reservation = usage.reserve(Self::bytes_for(capacity))?;
        let result = self.map.as_mut().unwrap().try_reserve(additional);
        let added = self.reserved_bytes() - old;
        drop(reservation);
        usage.charge(added);
        result.map_err(|_| HeapError::AllocationFailure)?;
        Ok(added)
    }

    #[inline]
    pub fn insert(&mut self, value: T) -> K {
        assert!(!self.full());
        self.map.as_mut().unwrap().insert(Slot::Occupied(value))
    }

    #[inline]
    pub fn get(&self, key: K) -> Option<&T> {
        match self.map.as_ref().unwrap().get(key)? {
            Slot::Occupied(v) => Some(v),
            Slot::Retired => None,
        }
    }

    #[inline]
    pub fn get_mut(&mut self, key: K) -> Option<&mut T> {
        match self.map.as_mut().unwrap().get_mut(key)? {
            Slot::Occupied(v) => Some(v),
            Slot::Retired => None,
        }
    }

    pub fn remove(&mut self, key: K) -> Option<T> {
        if generation(key) >= self.retirement_version {
            let slot = self.map.as_mut().unwrap().get_mut(key)?;
            match std::mem::replace(slot, Slot::Retired) {
                Slot::Occupied(v) => {
                    self.retired += 1;
                    Some(v)
                }
                Slot::Retired => None,
            }
        } else {
            match self.map.as_mut().unwrap().remove(key)? {
                Slot::Occupied(v) => Some(v),
                Slot::Retired => unreachable!(),
            }
        }
    }

    #[inline]
    pub fn retired(&self) -> usize {
        self.retired
    }

    #[inline]
    pub fn occupied(&self) -> usize {
        self.map.as_ref().unwrap().len() - self.retired
    }

    #[inline]
    pub fn reserved_bytes(&self) -> u64 {
        Self::bytes_for(self.map.as_ref().unwrap().capacity())
    }

    #[inline]
    pub fn bytes_for(capacity: usize) -> u64 {
        let stride = std::mem::size_of::<Slot<T>>() + 2 * std::mem::align_of::<Slot<T>>().max(4);
        (capacity as u64 + 1) * stride as u64
    }

    pub fn drop_storage(&mut self) {
        drop(self.map.take());
    }
}
