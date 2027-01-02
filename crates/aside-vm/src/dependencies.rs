//! The committed read set owns its heap edges. Index entries only point into it.
use crate::payload::{
    Values,
    dict::{index_growth, mix64},
};
use crate::{HeapError, PropertyId, Value};
use hashbrown::HashTable;

const SMALL: u32 = 8;
/// Retain candidate dependency buffers up to 128 pairs (256 Values) across refreshes.
const RETAIN_CAP_BYTES: u64 = 256 * size_of::<Value>() as u64;
pub(crate) const BASE_BYTES: u64 =
    size_of::<Dependencies>() as u64 + SMALL as u64 * size_of::<Value>() as u64;

#[derive(Clone, Default)]
pub(crate) struct Dependencies {
    pub values: Values,
    // Even offsets index the first read of a source, odd offsets a specific
    // (source, field) pair. Only one weak subscription is needed per source.
    index: HashTable<u32>,
    pub ancestors: Vec<u32>,
    pub ancestor_revision: u64,
    pub freshness_visit: u64,
    pub freshness_revision: [u64; 3],
    pub cycle_visit: u64,
}

fn hash(host: Value, field: Option<i64>) -> u64 {
    mix64(host.object_key().unwrap() ^ (field.unwrap_or(-2) as u64).rotate_left(32))
}

impl Dependencies {
    pub fn new() -> Box<Self> {
        Box::new(Self {
            values: Values::with_capacity(SMALL as usize),
            ..Self::default()
        })
    }

    pub fn capacity_bytes(&self) -> u64 {
        size_of::<Self>() as u64
            + self.values.capacity_bytes()
            + self.index.allocation_size() as u64
            + (self.ancestors.capacity() * size_of::<u32>()) as u64
    }

    pub fn edge(&self, offset: u32) -> PropertyId {
        let pair = &self.values.as_slice()[offset as usize..];
        PropertyId {
            host: pair[0],
            field: pair[1].as_int().unwrap() as u32,
        }
    }

    fn find(&self, source: Value, field: Option<i64>) -> Option<u32> {
        let values = self.values.as_slice();
        let matches = |i: u32| {
            values[i as usize].same_bits(source)
                && field.is_none_or(|f| values[i as usize + 1].as_int() == Some(f))
        };
        if self.index.is_empty() {
            return (0..self.values.len()).step_by(2).find(|&i| matches(i));
        }
        self.index
            .find(hash(source, field), |&i| {
                i % 2 == u32::from(field.is_some()) && matches(i & !1)
            })
            .map(|&i| i & !1)
    }

    pub fn first(&self, source: Value) -> Option<u32> {
        self.find(source, None)
    }

    pub fn contains(&self, source: Value, field: Option<u32>) -> bool {
        self.find(source, Some(field.map_or(-1, i64::from)))
            .is_some()
    }

    pub fn overlaps(&self, source: Value, field: Option<u32>) -> bool {
        self.find(source, field.map(i64::from)).is_some()
            || (field.is_some() && self.contains(source, None))
    }

    pub fn index_allocation_bytes(&self) -> u64 {
        self.index.allocation_size() as u64
    }

    pub fn pair_index_bytes(&self) -> Result<u64, HeapError> {
        let end = self
            .values
            .len()
            .checked_add(2)
            .ok_or(HeapError::OutOfBounds)?;
        Ok(if end <= SMALL || end as usize <= self.index.capacity() {
            0
        } else {
            index_growth(self.index.allocation_size(), end)
        })
    }

    pub fn push_pair(&mut self, source: Value, selector: Value) -> Result<(), HeapError> {
        let start = self.values.len();
        let end = start + 2;
        if end > SMALL && end as usize > self.index.capacity() {
            let values = self.values.as_slice();
            self.index
                .try_reserve(end as usize - self.index.len(), |&i| {
                    hash(
                        values[(i & !1) as usize],
                        (i % 2 != 0).then(|| values[i as usize].as_int().unwrap()),
                    )
                })
                .map_err(|_| HeapError::AllocationFailure)?;
        }
        self.values.push(source);
        self.values.push(selector);
        if end > SMALL {
            let first = if start == SMALL { 0 } else { start };
            for i in (first..end).step_by(2) {
                let host = self.values.get(i).unwrap();
                let owner = hash(host, None);
                if self
                    .index
                    .find(owner, |&j| {
                        j % 2 == 0 && self.values.get(j).unwrap().same_bits(host)
                    })
                    .is_none()
                {
                    self.index.insert_unique(owner, i, |_| unreachable!());
                }
                let field = self.values.get(i + 1).unwrap().as_int();
                self.index
                    .insert_unique(hash(host, field), i + 1, |_| unreachable!());
            }
        }
        Ok(())
    }

    pub fn recycle(&mut self) -> bool {
        if self.values.capacity_bytes() > RETAIN_CAP_BYTES {
            return false;
        }
        self.values.clear();
        self.index.clear();
        self.ancestors.clear();
        self.ancestor_revision = 0;
        self.freshness_revision = [0; 3];
        true
    }
}
