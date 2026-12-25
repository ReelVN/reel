//! Queue-ordered dynamic uniform pages. Prepared frames own their pages
//! exclusively until dropped or recycled after the submission fence.
use super::{Gpu, GpuError};
use reel_core::budget::{BudgetPool, BudgetTicket};
use std::{collections::VecDeque, num::NonZeroU64, sync::Mutex};

pub(super) struct Ring {
    idle: Mutex<VecDeque<Page>>,
    alignment: usize,
    max_binding: usize,
}

pub(super) type Pages = smallvec::SmallVec<[(Page, BudgetTicket); 1]>;

pub(super) struct Page {
    buffer: wgpu::Buffer,
    data: Vec<u8>,
    _storage: BudgetTicket,
}

type CompositeKey = (wgpu::BindGroupLayout, [wgpu::TextureView; 3], usize);

pub(super) struct Batch<'a> {
    ring: &'a Ring,
    pub gpu: &'a Gpu,
    pool: &'a BudgetPool,
    frame: BudgetPool,
    pub pages: Pages,
    // Views belong to the current encoder only. No target stays pinned by an idle page.
    pub composites: hashbrown::HashMap<CompositeKey, wgpu::BindGroup>,
}

pub(super) struct Uniform {
    buffer: wgpu::Buffer,
    size: NonZeroU64,
    pub offset: u32,
}

impl Uniform {
    pub fn binding(&self) -> wgpu::BindingResource<'_> {
        wgpu::BindingResource::Buffer(wgpu::BufferBinding {
            buffer: &self.buffer,
            offset: 0,
            size: Some(self.size),
        })
    }
}

impl Ring {
    pub fn new(gpu: &Gpu) -> Self {
        let limits = gpu.device.limits();
        Self {
            idle: Default::default(),
            alignment: limits.min_uniform_buffer_offset_alignment as usize,
            max_binding: limits.max_uniform_buffer_binding_size as usize,
        }
    }

    pub fn begin<'a>(
        &'a self,
        gpu: &'a Gpu,
        pool: &'a BudgetPool,
        frame: &BudgetPool,
    ) -> Batch<'a> {
        Batch {
            ring: self,
            gpu,
            pool,
            frame: frame.clone(),
            pages: Pages::new(),
            composites: Default::default(),
        }
    }

    pub fn recycle(&self, pages: &mut Pages) {
        if !pages.is_empty() {
            let mut idle = self.idle.lock().unwrap();
            for (mut page, _) in pages.drain(..) {
                page.data.clear();
                idle.push_back(page);
            }
        }
    }

    pub fn clear(&self) {
        self.idle.lock().unwrap().clear();
    }
}

impl Page {
    pub fn upload(&self, gpu: &Gpu) {
        gpu.queue.write_buffer(&self.buffer, 0, &self.data);
    }
}

impl Batch<'_> {
    fn acquire(&self, len: usize) -> Result<(Page, BudgetTicket), GpuError> {
        // A page owns CPU and GPU storage. Never fill the remaining budget
        // with unused capacity at the expense of later uploads or readback.
        let limit = self.gpu.limits.transient_bytes;
        let room = limit.saturating_sub(self.frame.usage().bytes);
        let admit = |capacity: u64| {
            self.frame
                .reserve(2 * capacity)
                .map_err(|_| GpuError::Budget {
                    domain: "transient",
                    category: Some(self.pool.category()),
                    requested: 2 * capacity,
                    available: room,
                })
        };
        let preferred = (8 * 1024).min(room / 16 & !3).max(len as u64);
        let mut idle = self.ring.idle.lock().unwrap();
        while let Some(page) = idle.pop_front() {
            let capacity = page.data.capacity() as u64;
            if (len as u64..=preferred).contains(&capacity) {
                return Ok((page, admit(capacity)?));
            }
        }
        drop(idle);
        let available = limit.saturating_sub(self.pool.usage().bytes);
        let capacity = preferred.min(available / 16 & !3).max(len as u64);
        let local = admit(capacity)?;
        let storage = self
            .pool
            .reserve(2 * capacity)
            .map_err(|_| GpuError::Pressure {
                domain: "transient",
                category: Some(self.pool.category()),
                requested: 2 * capacity,
                available,
            })?;
        Ok((
            Page {
                buffer: self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("Reel dynamic uniforms"),
                    size: capacity,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }),
                data: Vec::with_capacity(capacity as usize),
                _storage: storage,
            },
            local,
        ))
    }

    pub fn allocate(&mut self, len: usize) -> Result<(Uniform, &mut [u8]), GpuError> {
        let size = NonZeroU64::new(len as u64)
            .filter(|_| len <= self.ring.max_binding)
            .ok_or(GpuError::InvalidSize)?;
        let mut start = self.pages.last().map_or(0, |(p, _)| {
            p.data.len().next_multiple_of(self.ring.alignment)
        });
        if self
            .pages
            .last()
            .is_none_or(|(p, _)| start + len > p.data.capacity())
        {
            self.pages.push(self.acquire(len)?);
            start = 0;
        }
        let (page, _) = self.pages.last_mut().unwrap();
        page.data.resize(start + len, 0);
        let uniform = Uniform {
            buffer: page.buffer.clone(),
            size,
            offset: start as u32,
        };
        Ok((uniform, &mut page.data[start..]))
    }

    pub fn write(&mut self, data: &[u8]) -> Result<Uniform, GpuError> {
        let (uniform, target) = self.allocate(data.len())?;
        target.copy_from_slice(data);
        Ok(uniform)
    }
}
