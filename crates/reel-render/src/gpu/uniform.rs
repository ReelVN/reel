//! One dynamic group per upload page. Every draw's blocks stay together even
//! when parameter or texture metadata arrays force a page boundary.
use super::{Gpu, GpuError};
use std::{num::NonZeroU64, sync::Mutex};

pub(super) fn layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let entries = [0, 1, 2].map(|binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: true,
            min_binding_size: None,
        },
        count: None,
    });
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("Reel dynamic uniforms"),
        entries: &entries,
    })
}

pub(super) struct Ring {
    idle: Mutex<Vec<Page>>,
    layout: wgpu::BindGroupLayout,
    alignment: usize,
    max_binding: usize,
}

pub(super) type Pages = smallvec::SmallVec<[Page; 1]>;
pub(super) struct Page {
    buffer: wgpu::Buffer,
    group: wgpu::BindGroup,
    data: Vec<u8>,
}
pub(super) struct Batch<'a> {
    ring: &'a Ring,
    pub gpu: &'a Gpu,
    pub pages: Pages,
}
pub(super) struct Uniform {
    group: wgpu::BindGroup,
    offsets: [u32; 3],
}
impl Uniform {
    pub fn bind(&self, pass: &mut wgpu::RenderPass<'_>, textures: &wgpu::BindGroup) {
        pass.set_bind_group(0, &self.group, &self.offsets);
        pass.set_bind_group(1, textures, &[]);
    }
}

impl Ring {
    pub fn new(gpu: &Gpu) -> Self {
        let limits = gpu.device.limits();
        Self {
            idle: Default::default(),
            layout: layout(&gpu.device),
            alignment: limits.min_uniform_buffer_offset_alignment as usize,
            max_binding: limits.max_uniform_buffer_binding_size as usize,
        }
    }
    pub fn begin<'a>(&'a self, gpu: &'a Gpu) -> Batch<'a> {
        Batch {
            ring: self,
            gpu,
            pages: Pages::new(),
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
        if let Some(i) = idle.iter().rposition(|page| page.data.capacity() >= len) {
            return idle.swap_remove(i);
        }
        drop(idle);
        let capacity = len.max(64 << 10);
        // An offset near the end must still expose a complete binding window.
        let size = self.ring.max_binding as u64;
        let buffer = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Reel uniform page"),
            size: capacity as u64 + size,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let entries = [0, 1, 2].map(|binding| wgpu::BindGroupEntry {
            binding,
            resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                buffer: &buffer,
                offset: 0,
                size: NonZeroU64::new(size),
            }),
        });
        let group = self
            .gpu
            .device
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Reel uniform page"),
                layout: &self.ring.layout,
                entries: &entries,
            });
        Page {
            buffer,
            group,
            data: Vec::with_capacity(capacity),
        }
    }

    pub fn allocate(&mut self, sizes: [usize; 3]) -> Result<(Uniform, [&mut [u8]; 3]), GpuError> {
        if sizes.iter().any(|&n| n > self.ring.max_binding) {
            return Err(GpuError::InvalidSize);
        }
        let [a, b, c] = sizes;
        let stride = |n: usize| n.next_multiple_of(self.ring.alignment);
        let len = stride(a) + stride(b) + c;
        let mut start = self.pages.last().map_or(0, |page| stride(page.data.len()));
        if self
            .pages
            .last()
            .is_none_or(|p| start + len > p.data.capacity())
        {
            self.pages.push(self.acquire(len));
            start = 0;
        }
        let page = self.pages.last_mut().unwrap();
        let offsets = [start, start + stride(a), start + stride(a) + stride(b)].map(|i| i as u32);
        page.data.resize(start + len, 0);
        let (first, rest) = page.data[start..].split_at_mut(stride(a));
        let (second, third) = rest.split_at_mut(stride(b));
        Ok((
            Uniform {
                group: page.group.clone(),
                offsets,
            },
            [&mut first[..a], &mut second[..b], third],
        ))
    }
    pub fn write(&mut self, bytes: &[u8]) -> Result<Uniform, GpuError> {
        let (uniform, [dst, _, _]) = self.allocate([bytes.len(), 0, 0])?;
        dst.copy_from_slice(bytes);
        Ok(uniform)
    }
}
