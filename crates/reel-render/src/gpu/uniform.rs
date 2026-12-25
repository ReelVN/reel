//! Frame ring for dynamic uniforms, vertices, indices and instances.
//! Each page has one mapped upload and one immutable binding. Prepared frames
//! own the pages until abandoned or through the submission fence.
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
    idle: std::sync::Arc<Mutex<Vec<Page>>>,
    layout: wgpu::BindGroupLayout,
    alignment: usize,
    max_binding: usize,
}

pub(super) struct Pages {
    idle: std::sync::Arc<Mutex<Vec<Page>>>,
    used: smallvec::SmallVec<[Page; 1]>,
}
struct Page {
    staging: super::upload::Buffer,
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
            pages: Pages {
                idle: self.idle.clone(),
                used: Default::default(),
            },
        }
    }
    pub fn bytes(&self) -> u64 {
        self.idle
            .lock()
            .unwrap()
            .iter()
            .map(|p| p.buffer.size() + p.staging.capacity + p.data.capacity() as u64)
            .sum()
    }
    pub fn clear(&self) {
        self.idle.lock().unwrap().clear();
    }
}

impl Drop for Pages {
    fn drop(&mut self) {
        if self.used.is_empty() {
            return;
        }
        let mut idle = self.idle.lock().unwrap();
        for mut page in self.used.drain(..) {
            if page.staging.ready() {
                page.data.clear();
                idle.push(page);
            }
        }
    }
}

impl Pages {
    pub fn mapped(&self) -> Result<bool, GpuError> {
        for page in &self.used {
            if !page.staging.settled() {
                return Ok(false);
            }
            if !page.staging.ready() {
                return Err(GpuError::Device("remapping frame upload failed".into()));
            }
        }
        Ok(true)
    }

    pub fn submit(&self, gpu: &Gpu, commands: wgpu::CommandEncoder) -> Result<(), GpuError> {
        if self.used.is_empty() {
            gpu.submit(commands);
            return Ok(());
        }
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::RenderFence);
        let mut copies = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("Reel frame uploads"),
            });
        for page in &self.used {
            let size = page.data.len() as u64;
            let staging = &page.staging;
            staging
                .buffer
                .get_mapped_range_mut(0..size)
                .map_err(|e| GpuError::Device(e.to_string()))?
                .copy_from_slice(&page.data);
            staging.buffer.unmap();
            copies.copy_buffer_to_buffer(&staging.buffer, 0, &page.buffer, 0, size);
            staging.remap(&mut copies);
        }
        gpu.queue.submit([copies.finish(), commands.finish()]);
        Ok(())
    }
}

impl Batch<'_> {
    fn acquire(&self, len: usize) -> Result<Page, GpuError> {
        let mut idle = self.ring.idle.lock().unwrap();
        if let Some(i) = idle.iter().rposition(|page| page.data.capacity() >= len) {
            return Ok(idle.swap_remove(i));
        }
        // If every idle page is too small, grow one slot. The pool follows
        // simultaneous demand instead of retaining one page per size ever seen.
        idle.pop();
        drop(idle);
        let capacity = len
            .max(64 << 10)
            .next_multiple_of(wgpu::MAP_ALIGNMENT as usize);
        // An offset near the end must still expose a complete binding window.
        let size = self.ring.max_binding as u64;
        if capacity as u64 + size > self.gpu.device.limits().max_buffer_size
            || capacity > u32::MAX as usize
        {
            return Err(GpuError::InvalidSize);
        }
        let staging = super::upload::Buffer::allocate(self.gpu, capacity as u64)?;
        let buffer = self.gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Reel frame page"),
            size: capacity as u64 + size,
            usage: wgpu::BufferUsages::UNIFORM
                | wgpu::BufferUsages::VERTEX
                | wgpu::BufferUsages::INDEX
                | wgpu::BufferUsages::COPY_DST,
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
                label: Some("Reel frame page"),
                layout: &self.ring.layout,
                entries: &entries,
            });
        Ok(Page {
            staging,
            buffer,
            group,
            data: Vec::with_capacity(capacity),
        })
    }

    fn reserve(&mut self, len: usize, alignment: usize) -> Result<(&mut Page, usize), GpuError> {
        let mut start = self
            .pages
            .used
            .last()
            .map_or(0, |p| p.data.len().next_multiple_of(alignment));
        if self
            .pages
            .used
            .last()
            .is_none_or(|p| start + len > p.data.capacity())
        {
            let page = self.acquire(len)?;
            self.pages.used.push(page);
            start = 0;
        }
        let page = self.pages.used.last_mut().unwrap();
        page.data.resize(start + len, 0);
        Ok((page, start))
    }

    pub fn geometry(&mut self, len: usize) -> Result<(wgpu::Buffer, u64, &mut [u8]), GpuError> {
        let (page, start) = self.reserve(len, wgpu::COPY_BUFFER_ALIGNMENT as usize)?;
        reel_core::profile::geometry_upload(len as u64);
        Ok((page.buffer.clone(), start as u64, &mut page.data[start..]))
    }

    pub fn allocate(&mut self, sizes: [usize; 3]) -> Result<(Uniform, [&mut [u8]; 3]), GpuError> {
        if sizes.iter().any(|&n| n > self.ring.max_binding) {
            return Err(GpuError::InvalidSize);
        }
        let [a, b, c] = sizes;
        let alignment = self.ring.alignment;
        let stride = |n: usize| n.next_multiple_of(alignment);
        let (page, start) = self.reserve(stride(a) + stride(b) + c, alignment)?;
        let offsets = [start, start + stride(a), start + stride(a) + stride(b)].map(|i| i as u32);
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

#[cfg(all(test, feature = "gpu-tests"))]
#[test]
fn frame_pages_recycle_on_abandonment_or_fence() {
    let gpu = pollster::block_on(Gpu::request(
        &wgpu::Instance::default(),
        None,
        super::DeviceGeneration(1),
        Default::default(),
    ))
    .unwrap();
    let ring = Ring::new(&gpu);
    let mut first = ring.begin(&gpu);
    let buffer = first.geometry(64).unwrap().0;
    let binding = first.write(&[0; 16]).unwrap().group;
    drop(first);
    let mut active = ring.begin(&gpu);
    assert_eq!(active.geometry(64).unwrap().0, buffer);
    assert_eq!(active.write(&[0; 16]).unwrap().group, binding);
    let encoder = gpu.device.create_command_encoder(&Default::default());
    active.pages.submit(&gpu, encoder).unwrap();
    let mut next = ring.begin(&gpu);
    assert_ne!(next.geometry(64).unwrap().0, buffer);
    gpu.device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    assert!(active.pages.mapped().unwrap());
    drop(active);
    assert_eq!(ring.begin(&gpu).geometry(64).unwrap().0, buffer);
}
