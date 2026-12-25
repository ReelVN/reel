//! Byte limits for physical storage. Owners release capacity after the allocation dies.
use crate::result::{RejectCode, RejectReason, Rejected};
use std::sync::{Arc, Mutex};

/// Sum a request's byte counts without wrapping.
pub fn checked_bytes(parts: &[u64]) -> Result<u64, RejectReason> {
    parts
        .iter()
        .try_fold(0_u64, |total, bytes| total.checked_add(*bytes))
        .ok_or_else(|| RejectReason::invalid("request size overflow"))
}

/// Queue capacity, including uncollected terminal results.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct QueueLimits {
    /// Number of outstanding requests.
    pub max_requests: u32,
    /// Combined size of their payloads.
    pub max_bytes: u64,
}

/// Physical storage owned outside the VM heap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Domain {
    /// CPU image and resident asset payloads.
    Image,
    /// Concurrent decoder workspaces.
    Decode,
    /// PCM and decoded video buffers.
    Media,
    /// Resident GPU textures and glyph atlases.
    Texture,
    /// Render targets and capture storage.
    Target,
    /// File ranges, archive indexes and decompression blocks.
    Archive,
}

const DOMAINS: usize = 6;

/// Simultaneous use of one physical pool.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BudgetUsage {
    /// Live bytes across all domains.
    pub bytes: u64,
    /// Largest simultaneous live byte count.
    pub peak_bytes: u64,
}

#[derive(Debug)]
struct Pool {
    limit: u64,
    limits: [u64; DOMAINS],
    used: [u64; DOMAINS],
    usage: BudgetUsage,
}

impl Pool {
    fn available(&self, i: usize) -> u64 {
        (self.limit - self.usage.bytes).min(self.limits[i] - self.used[i])
    }
}

/// One shared physical ceiling, optionally constrained by domain.
#[derive(Clone, Debug)]
pub struct BudgetPool(Arc<Mutex<Pool>>);

impl BudgetPool {
    /// All domains share this capacity.
    pub fn new(bytes: u64) -> Self {
        Self::with_limits(bytes, &[])
    }

    /// Limit individual domains while sharing a single simultaneous high-water mark.
    pub fn with_limits(bytes: u64, limits: &[(Domain, u64)]) -> Self {
        let mut pool = Pool {
            limit: bytes,
            limits: [bytes; DOMAINS],
            used: [0; DOMAINS],
            usage: BudgetUsage::default(),
        };
        for &(domain, cap) in limits {
            pool.limits[domain as usize] = cap;
        }
        Self(Arc::new(Mutex::new(pool)))
    }

    /// Admit one allocation. Rejection leaves all counts unchanged.
    pub fn try_reserve(&self, domain: Domain, bytes: u64) -> Result<(), RejectReason> {
        if bytes == 0 {
            return Ok(());
        }
        let mut pool = self.0.lock().unwrap();
        let i = domain as usize;
        if bytes > pool.available(i) {
            return Err(RejectReason::new(
                RejectCode::Busy,
                "budget capacity exhausted",
            ));
        }
        pool.used[i] += bytes;
        pool.usage.bytes += bytes;
        pool.usage.peak_bytes = pool.usage.peak_bytes.max(pool.usage.bytes);
        Ok(())
    }

    /// Return bytes to the same domain when their owner releases storage.
    pub fn release(&self, domain: Domain, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let mut pool = self.0.lock().unwrap();
        let used = &mut pool.used[domain as usize];
        *used = used.checked_sub(bytes).expect("released unowned storage");
        pool.usage.bytes -= bytes;
    }

    /// Combined current use and peak, sampled together.
    pub fn usage(&self) -> BudgetUsage {
        self.0.lock().unwrap().usage
    }
    /// Live bytes for a particular domain.
    pub fn used(&self, domain: Domain) -> u64 {
        self.0.lock().unwrap().used[domain as usize]
    }
    /// Remaining capacity under both ceilings.
    pub fn available(&self, domain: Domain) -> u64 {
        self.0.lock().unwrap().available(domain as usize)
    }
    /// Shared capacity of the pool.
    pub fn limit(&self) -> u64 {
        self.0.lock().unwrap().limit
    }
}

/// A single physical byte allocation. Restricting its view keeps its entire capacity alive.
#[derive(Debug)]
pub struct OwnedBytes {
    data: Vec<u8>,
    start: usize,
    pool: BudgetPool,
    domain: Domain,
    capacity: usize,
}

impl Drop for OwnedBytes {
    fn drop(&mut self) {
        drop(std::mem::take(&mut self.data));
        self.pool.release(self.domain, self.capacity as u64);
    }
}

impl AsRef<[u8]> for OwnedBytes {
    fn as_ref(&self) -> &[u8] {
        self.as_slice()
    }
}

impl OwnedBytes {
    /// Adopt a vector at its allocated capacity, returning it unchanged on rejection.
    pub fn new(
        data: Vec<u8>,
        pool: &BudgetPool,
        domain: Domain,
    ) -> Result<Self, Rejected<Vec<u8>>> {
        let capacity = data.capacity();
        if let Err(reason) = pool.try_reserve(domain, capacity as u64) {
            return Err(Rejected {
                request: data,
                reason,
            });
        }
        Ok(Self {
            data,
            start: 0,
            pool: pool.clone(),
            domain,
            capacity,
        })
    }

    /// Allocate a bounded destination before admitting work to a queue.
    pub fn with_capacity(
        capacity: usize,
        pool: &BudgetPool,
        domain: Domain,
    ) -> Result<Self, RejectReason> {
        pool.try_reserve(domain, capacity as u64)?;
        let mut result = Self {
            data: Vec::new(),
            start: 0,
            pool: pool.clone(),
            domain,
            capacity,
        };
        result
            .data
            .try_reserve_exact(capacity)
            .map_err(|_| RejectReason::new(RejectCode::OutOfMemory, "byte allocation failed"))?;
        Ok(result)
    }

    /// Reset the contents while keeping this allocation for the next packet.
    pub fn clear(&mut self) {
        self.start = 0;
        self.data.clear();
    }

    /// Grow a reusable workspace, keeping both buffers charged during a move.
    pub fn try_extend_from_slice(&mut self, source: &[u8]) -> Result<(), RejectReason> {
        if source.len() > self.remaining() {
            let needed = self
                .as_slice()
                .len()
                .checked_add(source.len())
                .ok_or_else(|| RejectReason::invalid("workspace capacity overflow"))?;
            let mut next = Self::with_capacity(
                needed.max(self.capacity.saturating_mul(2)),
                &self.pool,
                self.domain,
            )?;
            next.append(self.as_slice());
            *self = next;
        }
        self.append(source);
        Ok(())
    }

    /// Append initialized space within the admitted allocation and return the new slice.
    pub fn append_zeroed(&mut self, count: usize) -> &mut [u8] {
        let from = self.data.len();
        assert!(
            count <= self.capacity - from,
            "write exceeds admitted capacity"
        );
        self.data.resize(from + count, 0);
        &mut self.data[from..]
    }

    /// Extend within the original allocation. Existing bytes remain in place.
    pub fn append(&mut self, source: &[u8]) {
        assert!(
            source.len() <= self.remaining(),
            "write exceeds admitted capacity"
        );
        self.data.extend_from_slice(source)
    }
    /// Bytes exposed for in-place conversion before publication.
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.data[self.start..]
    }
    /// Currently visible portion of the allocation.
    pub fn as_slice(&self) -> &[u8] {
        &self.data[self.start..]
    }
    /// Space left for initializing a bounded destination.
    pub fn remaining(&self) -> usize {
        self.capacity - self.data.len()
    }
    /// Physical capacity retained even by a short view.
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Restrict the visible range without copying or changing the charge.
    pub fn into_slice(mut self, range: std::ops::Range<usize>) -> Result<Self, Rejected<Self>> {
        if range.start > range.end || range.end > self.as_slice().len() {
            return Err(Rejected {
                request: self,
                reason: RejectReason::invalid("byte view exceeds owned bytes"),
            });
        }
        self.data.truncate(self.start + range.end);
        self.start += range.start;
        Ok(self)
    }

    /// Move storage between domains or pools. Failed admission keeps the original owner.
    pub fn transfer_to(
        &mut self,
        destination: &BudgetPool,
        domain: Domain,
    ) -> Result<(), RejectReason> {
        let bytes = self.capacity as u64;
        if Arc::ptr_eq(&self.pool.0, &destination.0) {
            if self.domain == domain {
                return Ok(());
            }
            let mut pool = self.pool.0.lock().unwrap();
            let next = domain as usize;
            if bytes > pool.limits[next] - pool.used[next] {
                return Err(RejectReason::new(
                    RejectCode::Busy,
                    "budget capacity exhausted",
                ));
            }
            pool.used[self.domain as usize] -= bytes;
            pool.used[next] += bytes;
        } else {
            destination.try_reserve(domain, bytes)?;
            self.pool.release(self.domain, bytes);
            self.pool = destination.clone();
        }
        self.domain = domain;
        Ok(())
    }

    /// Transfer the visible bytes into another allocator's ownership, keeping the old
    /// charge through the handoff. A restricted view is compacted in place.
    pub fn handoff<R>(mut self, receive: impl FnOnce(Vec<u8>) -> R) -> R {
        if self.start != 0 {
            self.data.copy_within(self.start.., 0);
            self.data.truncate(self.data.len() - self.start);
        }
        receive(std::mem::take(&mut self.data))
    }
}
