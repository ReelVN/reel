//! Reusable geometry and its bounded, encoder-owned upload storage.
use super::{Gpu, GpuError};
use crate::common::{
    geometry::{Allocation, Capacity, Pool},
    mesh,
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicU8, Ordering},
};

const MAPPED: u8 = 0;
const PENDING: u8 = 1;
const FAILED: u8 = 2;

struct Staging {
    buffer: wgpu::Buffer,
    mapping: Arc<AtomicU8>,
}

impl Staging {
    fn new(gpu: &Gpu, size: u64, label: &str) -> Self {
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size,
            usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::MAP_WRITE,
            mapped_at_creation: true,
        });
        Self {
            buffer,
            mapping: Arc::new(AtomicU8::new(MAPPED)),
        }
    }

    // WGPU schedules this only when this exact encoder is submitted. Dropping
    // an unsubmitted Prepared drops both its copy commands and these owners.
    fn remap(&self, encoder: &mut wgpu::CommandEncoder) {
        let state = self.mapping.clone();
        state.store(PENDING, Ordering::Release);
        encoder.map_buffer_on_submit(&self.buffer, wgpu::MapMode::Write, .., move |result| {
            state.store(
                if result.is_ok() { MAPPED } else { FAILED },
                Ordering::Release,
            );
        });
    }
}

pub(super) struct Buffers {
    pub vertices: wgpu::Buffer,
    pub indices: wgpu::Buffer,
    pub instances: Option<Box<wgpu::Buffer>>,
    staging: Staging,
    pub layout: Option<crate::common::draw_batch::Layout>,
}
pub(super) type Storage = Box<Allocation<Buffers>>;
type GlyphGeometry = crate::common::recording_cache::Cache<
    crate::common::recording_cache::GlyphDependency,
    crate::common::recording_cache::Glyphs<
        Arc<super::glyph_cache::Page>,
        Arc<super::glyph_cache::Glyph>,
    >,
>;
#[derive(Default)]
pub(super) struct Cache {
    pool: Mutex<Pool<Buffers>>,
    pub shapes: Mutex<crate::common::recording_cache::Shapes>,
    pub glyphs: Mutex<GlyphGeometry>,
}
impl Cache {
    pub fn upload_batch<T>(
        &self,
        gpu: &Gpu,
        batch: &crate::common::draw_batch::Batch<T>,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<Storage, GpuError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::GeometryUpload);
        let mut storage = self.acquire(gpu, batch)?;
        storage.storage.upload(encoder, storage.capacity, batch)?;
        crate::common::draw_batch::Layout::record(&mut storage.storage.layout, batch);
        Ok(storage)
    }
    pub fn bytes(&self) -> u64 {
        let pool = self.pool.lock().unwrap();
        pool.bytes()
            + pool.additional_bytes(|storage| {
                storage.staging.buffer.size()
                    + storage.layout.as_ref().map_or(0, |layout| layout.bytes())
            })
            + self.shapes.lock().unwrap().bytes()
            + self.glyphs.lock().unwrap().bytes()
    }
    pub fn begin_replay(&self) {
        self.shapes.lock().unwrap().begin_replay();
        self.glyphs.lock().unwrap().begin_replay();
    }
    pub fn clear(&self) {
        self.pool.lock().unwrap().clear();
        self.shapes.lock().unwrap().clear();
        self.glyphs.lock().unwrap().clear();
    }
    pub fn recycle(&self, storage: &mut Vec<Storage>) {
        let mut pool = self.pool.lock().unwrap();
        for slot in storage.drain(..) {
            pool.put(slot);
        }
    }
    fn acquire<T>(
        &self,
        gpu: &Gpu,
        batch: &crate::common::draw_batch::Batch<T>,
    ) -> Result<Storage, GpuError> {
        let requested = batch.capacity();
        if let Some(storage) = self.pool.lock().unwrap().take_eligible(
            requested,
            |s| s.instances.is_none(),
            |s| s.layout.as_ref().map_or(0, |layout| layout.score(batch)),
        ) {
            return Ok(storage);
        }
        let max = gpu.device.limits().max_buffer_size;
        let staging_size = |c: Capacity| c.bytes().next_multiple_of(wgpu::MAP_ALIGNMENT);
        if staging_size(requested) > max {
            return Err(GpuError::InvalidSize);
        }
        let mut capacity = requested;
        if requested.vertices >= 4096 {
            let rounded = Capacity {
                vertices: requested.vertices.next_multiple_of(4096),
                indices: requested.indices.next_multiple_of(1024),
                ..requested
            };
            if staging_size(rounded) <= max {
                capacity = rounded;
            }
        }
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::BufferCreate);
        let create = |label, size, usage| {
            gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let vertices = create(
            "reel reusable vertices",
            capacity.vertices,
            wgpu::BufferUsages::VERTEX,
        );
        let indices = create(
            "reel reusable indices",
            capacity.indices,
            wgpu::BufferUsages::INDEX,
        );
        let staging = Staging::new(gpu, staging_size(capacity), "reel geometry upload");
        gpu.check()?;
        Ok(Box::new(Allocation {
            capacity,
            storage: Buffers {
                vertices,
                indices,
                instances: None,
                staging,
                layout: None,
            },
        }))
    }
}
#[path = "geometry_instances.rs"]
mod instances;
impl Buffers {
    pub fn ready(&self) -> Result<bool, GpuError> {
        match self.staging.mapping.load(Ordering::Acquire) {
            MAPPED => Ok(true),
            FAILED => Err(GpuError::Device("geometry upload remapping failed".into())),
            _ => Ok(false),
        }
    }

    fn upload<T>(
        &self,
        encoder: &mut wgpu::CommandEncoder,
        capacity: Capacity,
        batch: &crate::common::draw_batch::Batch<T>,
    ) -> Result<(), GpuError> {
        let staging = &self.staging;
        let mut ranges = batch.upload_ranges(self.layout.as_ref()).peekable();
        if ranges.peek().is_none() {
            return Ok(());
        }
        let width = match capacity.index_format {
            crate::common::indices::Format::U16 => 2,
            crate::common::indices::Format::U32 => 4,
        };
        {
            let mut mapping = staging
                .buffer
                .slice(..)
                .get_mapped_range_mut()
                .map_err(|error| GpuError::Device(error.to_string()))?;
            for range in ranges.clone() {
                let view = batch.view(range.clone());
                let base = range.vertices.start * size_of::<mesh::Vertex>();
                view.vertices(|offset, bytes| {
                    let start = base + offset;
                    mapping
                        .slice(start..start + bytes.len())
                        .copy_from_slice(bytes);
                });
                let base = capacity.vertices as usize + range.indices.start * width;
                view.indices(|offset, bytes| {
                    let start = base + offset;
                    mapping
                        .slice(start..start + bytes.len())
                        .copy_from_slice(bytes);
                });
                // Four-byte copies of U16 indices can include one half-word
                // from each neighbour. MAP_WRITE need not preserve old bytes.
                if width == 2 && range.indices.start % 2 != 0 {
                    let left = &batch.segments[range.segments.start - 1];
                    let vertex = range.vertices.start - left.key.vertices;
                    let index = vertex as u32 + left.mesh.indices.last().unwrap();
                    mapping
                        .slice(base - 2..base)
                        .copy_from_slice(&(index as u16).to_le_bytes());
                }
                if width == 2 && range.indices.end % 2 != 0 {
                    let index = batch
                        .segments
                        .get(range.segments.end)
                        .map_or(0, |right| range.vertices.end as u32 + right.mesh.indices[0]);
                    let end = capacity.vertices as usize + range.indices.end * width;
                    mapping
                        .slice(end..end + 2)
                        .copy_from_slice(&(index as u16).to_le_bytes());
                }
            }
        }
        staging.buffer.unmap();

        for range in ranges {
            let offset = (range.vertices.start * size_of::<mesh::Vertex>()) as u64;
            let vertex_bytes = (range.vertices.len() * size_of::<mesh::Vertex>()) as u64;
            encoder.copy_buffer_to_buffer(
                &staging.buffer,
                offset,
                &self.vertices,
                offset,
                vertex_bytes,
            );
            reel_core::profile::geometry_upload(vertex_bytes);
            let start = (range.indices.start * width) as u64 / 4 * 4;
            let end = ((range.indices.end * width) as u64).next_multiple_of(4);
            encoder.copy_buffer_to_buffer(
                &staging.buffer,
                capacity.vertices + start,
                &self.indices,
                start,
                end - start,
            );
            reel_core::profile::geometry_upload(end - start);
        }
        staging.remap(encoder);
        Ok(())
    }
}
