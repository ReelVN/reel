//! Queue-ordered dynamic uniform pages. Prepared frames own their pages
//! exclusively until dropped or recycled after the submission fence.
use super::{Gpu, GpuError};
use std::{num::NonZeroU64, sync::Mutex};

pub(super) struct Ring {
    idle: Mutex<Vec<Page>>,
    alignment: usize,
    max_binding: usize,
}

pub(super) type Pages = smallvec::SmallVec<[Page; 1]>;

pub(super) struct Page {
    buffer: wgpu::Buffer,
    data: Vec<u8>,
}

type CompositeKey = (wgpu::BindGroupLayout, [wgpu::TextureView; 3], usize);

pub(super) struct Batch<'a> {
    ring: &'a Ring,
    pub gpu: &'a Gpu,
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

    pub fn begin<'a>(&'a self, gpu: &'a Gpu) -> Batch<'a> {
        Batch {
            ring: self,
            gpu,
            pages: Pages::new(),
            composites: Default::default(),
        }
    }

    pub fn recycle(&self, pages: &mut Pages) {
        if !pages.is_empty() {
            let mut idle = self.idle.lock().unwrap();
            for mut page in pages.drain(..) {
                if idle.len() >= 64 {
                    break;
                }
                page.data.clear();
                idle.push(page);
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
    fn acquire(&self, len: usize) -> Page {
        let mut idle = self.ring.idle.lock().unwrap();
        if let Some(index) = idle.iter().rposition(|p| p.data.capacity() >= len) {
            return idle.swap_remove(index);
        }
        drop(idle);
        let capacity = len.max(8192);
        Page {
            buffer: self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Reel dynamic uniforms"),
                size: capacity as u64,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            }),
            data: Vec::with_capacity(capacity),
        }
    }

    pub fn allocate(&mut self, len: usize) -> Result<(Uniform, &mut [u8]), GpuError> {
        let size = NonZeroU64::new(len as u64)
            .filter(|_| len <= self.ring.max_binding)
            .ok_or(GpuError::InvalidSize)?;
        let mut start = self
            .pages
            .last()
            .map_or(0, |p| p.data.len().next_multiple_of(self.ring.alignment));
        if self
            .pages
            .last()
            .is_none_or(|p| start + len > p.data.capacity())
        {
            self.pages.push(self.acquire(len));
            start = 0;
        }
        let page = self.pages.last_mut().unwrap();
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
