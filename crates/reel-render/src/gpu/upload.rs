//! Reusable mapped texture uploads; a submitted buffer returns only after both
//! its GPU fence and map-on-submit callback have completed.
use super::{Gpu, GpuError, renderer::Budgets};
use reel_core::budget::BudgetTicket;
use std::ops::Range;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU8, Ordering},
};
const MAPPED: u8 = 0;
const PENDING: u8 = 1;
const FAILED: u8 = 2;
pub(super) struct Buffer {
    pub buffer: wgpu::Buffer,
    pub capacity: u64,
    used: u64,
    state: Arc<AtomicU8>,
}
#[derive(Clone, Copy)]
pub(super) struct Span<'a> {
    pub buffer: &'a wgpu::Buffer,
    pub offset: u64,
}

impl Buffer {
    pub fn settled(&self) -> bool {
        self.state.load(Ordering::Acquire) != PENDING
    }
    pub fn ready(&self) -> bool {
        self.state.load(Ordering::Acquire) == MAPPED
    }
    pub fn remaining(&self) -> u64 {
        if self.ready() {
            self.capacity - self.used
        } else {
            0
        }
    }
    /// Image spans are whole padded rows, so every offset stays copy-aligned.
    pub fn allocate_span(&mut self, bytes: u64) -> Option<Span<'_>> {
        if bytes > self.remaining() {
            return None;
        }
        let offset = self.used;
        self.used += bytes;
        Some(Span {
            buffer: &self.buffer,
            offset,
        })
    }
    pub fn finish_spans(&self, encoder: &mut wgpu::CommandEncoder) {
        if self.used != 0 {
            self.buffer.unmap();
            self.remap(encoder);
        }
    }
    pub fn remap(&self, encoder: &mut wgpu::CommandEncoder) {
        self.state.store(PENDING, Ordering::Release);
        let state = self.state.clone();
        encoder.map_buffer_on_submit(&self.buffer, wgpu::MapMode::Write, .., move |result| {
            state.store(
                if result.is_ok() { MAPPED } else { FAILED },
                Ordering::Release,
            );
        });
    }
}

/// Owns all staging charged to one submission, including its in-flight mappings.
pub(super) struct Batch {
    pub buffers: Vec<Buffer>,
}
impl Batch {
    pub fn new(slots: usize) -> Self {
        Self {
            buffers: Vec::with_capacity(slots),
        }
    }
    pub fn splits_rows(&self, cache: &Cache, stride: u64, bytes: u64) -> bool {
        let largest = self
            .buffers
            .iter()
            .map(Buffer::remaining)
            .max()
            .unwrap_or(0)
            .max(cache.capacity());
        (stride..bytes).contains(&largest)
    }

    pub fn copy_rows(
        &mut self,
        gpu: &Gpu,
        cache: &Mutex<Cache>,
        (rows, stride): (Range<u32>, u64),
        mut copy: impl FnMut(Range<u32>, Span<'_>) -> Result<(), GpuError>,
    ) -> Result<(), GpuError> {
        let mut row = rows.start;
        let mut index = 0;
        while row < rows.end {
            if index == self.buffers.len() {
                let bytes = u64::from(rows.end - row) * stride;
                let next = {
                    let mut cache = cache.lock().unwrap();
                    cache
                        .take(bytes)
                        .or_else(|| (cache.capacity() >= stride).then(|| cache.take_largest()))
                };
                self.buffers.push(match next {
                    Some(b) => b,
                    None => Buffer::allocate(gpu, bytes)?,
                });
            }
            let buffer = &mut self.buffers[index];
            index += 1;
            let count = (buffer.remaining() / stride).min(u64::from(rows.end - row)) as u32;
            if count == 0 {
                continue;
            }
            let span = buffer.allocate_span(u64::from(count) * stride).unwrap();
            copy(row..row + count, span)?;
            row += count;
        }
        Ok(())
    }
}

pub(super) struct Cache {
    slots: [Option<Buffer>; 16],
    warmed: bool,
}
impl Default for Cache {
    fn default() -> Self {
        Self {
            slots: std::array::from_fn(|_| None),
            warmed: false,
        }
    }
}
impl Cache {
    pub(super) fn warm(&mut self, gpu: &Gpu, batch_bytes: u64) -> Result<(), GpuError> {
        if self.warmed {
            return Ok(());
        }
        let alignment = u64::from(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let bytes = batch_bytes / alignment * alignment;
        if bytes == 0
            || self
                .slots
                .iter()
                .flatten()
                .filter(|slot| slot.capacity >= bytes)
                .count()
                >= 2
        {
            self.warmed = true;
            return Ok(());
        }
        let mut buffers = [None, None];
        for slot in &mut buffers {
            *slot = Some(self.acquire(gpu, bytes)?);
        }
        for buffer in buffers.into_iter().flatten() {
            self.put(buffer);
        }
        self.warmed = true;
        Ok(())
    }
    pub fn capacity(&self) -> u64 {
        self.slots
            .iter()
            .flatten()
            .map(|b| b.capacity)
            .max()
            .unwrap_or(0)
    }
    pub fn mapped_count(&self) -> usize {
        self.slots.iter().flatten().count()
    }
    fn take_largest(&mut self) -> Buffer {
        let (index, _) = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(index, slot)| Some((index, slot.as_ref()?.capacity)))
            .max_by_key(|&(_, capacity)| capacity)
            .expect("enough mapped image rows");
        self.slots[index].take().unwrap()
    }
    pub fn clear(&mut self) {
        self.slots.iter_mut().for_each(|slot| *slot = None);
    }
    pub fn put(&mut self, mut buffer: Buffer) {
        if buffer.ready() {
            buffer.used = 0;
            let index = if let Some(index) = self.slots.iter().position(Option::is_none) {
                index
            } else {
                let (index, smallest) = self
                    .slots
                    .iter()
                    .enumerate()
                    .map(|(index, slot)| (index, slot.as_ref().unwrap().capacity))
                    .min_by_key(|(_, capacity)| *capacity)
                    .unwrap();
                if buffer.capacity <= smallest {
                    return;
                }
                index
            };
            self.slots[index] = Some(buffer);
        }
    }
    pub fn acquire(&mut self, gpu: &Gpu, bytes: u64) -> Result<Buffer, GpuError> {
        if let Some(buffer) = self.take(bytes) {
            return Ok(buffer);
        }
        Buffer::allocate(gpu, bytes)
    }

    fn take(&mut self, bytes: u64) -> Option<Buffer> {
        let index = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(i, b)| {
                let b = b.as_ref()?;
                (b.capacity >= bytes).then_some((i, b.capacity))
            })
            .min_by_key(|(_, n)| *n)
            .map(|(i, _)| i)?;
        self.slots[index].take()
    }
}

pub(super) fn reserve(gpu: &Gpu, budgets: &Budgets, bytes: u64) -> Result<BudgetTicket, GpuError> {
    budgets
        .resources
        .reserve(bytes)
        .map_err(|_| GpuError::Pressure {
            domain: "image upload",
            category: Some(budgets.resources.category()),
            requested: bytes,
            available: gpu
                .limits
                .resource_bytes
                .saturating_sub(budgets.resources.usage().bytes),
        })
}

impl Buffer {
    fn allocate(gpu: &Gpu, bytes: u64) -> Result<Self, GpuError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::ImageStagingCreate);
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("reusable image upload"),
            size: bytes,
            usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::MAP_WRITE,
            mapped_at_creation: true,
        });
        gpu.check()?;
        Ok(Buffer {
            buffer,
            capacity: bytes,
            used: 0,
            state: Arc::new(AtomicU8::new(MAPPED)),
        })
    }
}
