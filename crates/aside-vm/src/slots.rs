//! Direct single-level generational slot storage backed by `slotmap`.
use crate::{HeapBudgetUsage, HeapError};
use slotmap::{Key, KeyData, SlotMap, new_key_type};

new_key_type! { pub(crate) struct ObjRef; pub(crate) struct RootKey; }

#[inline]
pub(crate) fn heap_key(raw: u64) -> Option<ObjRef> {
    let data = KeyData::from_ffi(raw);
    (raw >> 48 == 0 && raw as u32 != 0 && data.as_ffi() == raw).then(|| data.into())
}

#[inline]
pub(crate) fn generation<K: Key>(key: K) -> u32 {
    (key.data().as_ffi() >> 32) as u32
}

#[inline]
pub(crate) fn index<K: Key>(key: K) -> usize {
    key.data().as_ffi() as u32 as usize
}

#[derive(Clone)]
enum Slot<T> {
    Occupied(T),
    Retired,
}

// Pinned slotmap stores the free link in the payload union plus one u32 version.
type ObjectSlot = (Slot<crate::heap::Object>, u32);
const _: () = assert!(size_of::<ObjectSlot>() <= 48);

#[derive(Clone)]
pub(crate) struct Slots<K: Key, T> {
    map: Option<SlotMap<K, Slot<T>>>,
    limit: usize,
    retired: usize,
}

impl<K: Key, T> Slots<K, T> {
    pub fn new(initial: usize, limit: usize) -> Self {
        Self {
            map: Some(SlotMap::with_capacity_and_key(initial)),
            limit,
            retired: 0,
        }
    }

    #[inline]
    pub fn full(&self) -> bool {
        self.occupied() >= self.limit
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
        usage.ensure(Self::bytes_for(capacity) - old)?;
        let result = self.map.as_mut().unwrap().try_reserve(additional);
        let added = self.reserved_bytes() - old;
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
        let map = self.map.as_mut().unwrap();
        let slot = if generation(key) == u32::from(u16::MAX) {
            let old = std::mem::replace(map.get_mut(key)?, Slot::Retired);
            self.retired += usize::from(matches!(old, Slot::Occupied(_)));
            old
        } else {
            map.remove(key)?
        };
        match slot {
            Slot::Occupied(value) => Some(value),
            Slot::Retired => None,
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
        // slotmap 1.1.1 stores the free link in the value's space, plus
        // one u32 version per slot and a sentinel at index zero.
        let stride = size_of::<(Slot<T>, u32)>();
        (capacity as u64 + 1) * stride as u64
    }

    #[inline]
    pub fn capacity(&self) -> usize {
        self.map.as_ref().unwrap().capacity()
    }

    pub fn values(&self) -> impl Iterator<Item = &T> {
        self.map.as_ref().unwrap().values().filter_map(|slot| match slot {
            Slot::Occupied(v) => Some(v),
            Slot::Retired => None,
        })
    }

    pub fn drop_storage(&mut self) {
        drop(self.map.take());
    }
}
