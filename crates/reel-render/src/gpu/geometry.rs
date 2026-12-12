//! Reusable geometry and its bounded, encoder-owned upload storage.
use super::{Gpu, GpuError, renderer::Budgets};
use crate::common::{
    geometry::{Allocation, Capacity, Pool},
    mesh,
};
use reel_core::budget::BudgetCategory;
use reel_core::budget::BudgetTicket;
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
    // Include the Arc's two atomic counts and aligned state allocation.
    const STATE_BYTES: u64 = (2 * size_of::<usize>() + size_of::<AtomicU8>())
        .next_multiple_of(align_of::<usize>()) as u64;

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
    staging: Option<Staging>,
    pub layout: Option<crate::common::draw_batch::Layout>,
}
pub(super) struct UploadPolicy {
    pub reuse: bool,
    pub optional: std::cell::Cell<bool>,
}
impl UploadPolicy {
    pub fn new(reuse: bool) -> Self {
        Self {
            reuse,
            optional: std::cell::Cell::new(false),
        }
    }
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
    pub shapes: Mutex<
        crate::common::recording_cache::Cache<
            crate::common::recording_cache::ShapeDependency,
            Arc<crate::common::recording_cache::Mesh>,
        >,
    >,
    pub glyphs: Mutex<GlyphGeometry>,
    #[cfg(test)]
    pub uploaded_bytes: std::sync::atomic::AtomicU64,
}
fn reserve_storage(
    pool: &mut Pool<Buffers>,
    budgets: &Budgets,
    local: &Budgets,
    bytes: u64,
    limit: u64,
) -> Result<(BudgetTicket, BudgetTicket), GpuError> {
    let local_ticket = local
        .transient
        .reserve(bytes)
        .map_err(|_| GpuError::Budget {
            domain: "geometry",
            category: Some(BudgetCategory::Temporary),
            requested: bytes,
            available: limit.saturating_sub(local.transient.usage().bytes),
        })?;
    if bytes > limit.saturating_sub(budgets.transient.usage().bytes) {
        pool.clear();
    }
    let ticket = budgets
        .transient
        .reserve(bytes)
        .map_err(|_| GpuError::Pressure {
            domain: "geometry",
            category: Some(BudgetCategory::Temporary),
            requested: bytes,
            available: limit.saturating_sub(budgets.transient.usage().bytes),
        })?;
    Ok((ticket, local_ticket))
}

impl Cache {
    pub fn upload_batch<T>(
        &self,
        gpu: &Gpu,
        budgets: &Budgets,
        local: &Budgets,
        batch: &crate::common::draw_batch::Batch<T>,
        policy: &UploadPolicy,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<(Storage, BudgetTicket, Option<BudgetTicket>), GpuError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::GeometryUpload);
        let (mut storage, local_ticket) = self.acquire(gpu, budgets, local, batch, policy)?;
        let _uploaded = storage.storage.upload(encoder, storage.capacity, batch)?;
        #[cfg(test)]
        self.uploaded_bytes.fetch_add(_uploaded, Ordering::Relaxed);
        let metadata = if storage.storage.has_staging() {
            crate::common::draw_batch::Layout::record(
                &mut storage.storage.layout,
                batch,
                budgets,
                local,
            )
        } else {
            None
        };
        Ok((storage, local_ticket, metadata))
    }
    pub fn bytes(&self) -> u64 {
        let pool = self.pool.lock().unwrap();
        pool.bytes()
            + pool.additional_bytes(|storage| {
                storage.layout.as_ref().map_or(0, |layout| layout.bytes())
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
            if slot.storage.staging.is_some() {
                pool.put(slot);
            }
        }
    }
    fn acquire<T>(
        &self,
        gpu: &Gpu,
        budgets: &Budgets,
        local: &Budgets,
        batch: &crate::common::draw_batch::Batch<T>,
        policy: &UploadPolicy,
    ) -> Result<(Storage, BudgetTicket), GpuError> {
        let requested = batch.capacity();
        let mut pool = self.pool.lock().unwrap();
        if policy.reuse {
            // Prefer the most unchanged geometry. If the best match exceeds
            // this frame's budget, try the smallest fitting slot once.
            for prefer_layout in [true, false] {
                let Some(storage) = pool.take_eligible(
                    requested,
                    |storage| storage.instances.is_none(),
                    |storage| match &storage.layout {
                        Some(layout) if prefer_layout => layout.score(batch),
                        _ => 0,
                    },
                ) else {
                    break;
                };
                let bytes = storage.ticket.bytes()
                    + storage
                        .storage
                        .layout
                        .as_ref()
                        .map_or(0, |layout| layout.bytes());
                if let Ok(ticket) = local.transient.reserve(bytes) {
                    return Ok((storage, ticket));
                }
            }
        }
        let limit = gpu.limits.transient_bytes;
        // A mesh which only fits the original immutable upload must remain
        // admissible; its one-off buffers simply do not enter the reusable pool.
        let metadata = size_of::<Allocation<Buffers>>() as u64;
        let staging_size =
            |capacity: Capacity| capacity.bytes().next_multiple_of(wgpu::MAP_ALIGNMENT);
        let reusable_bytes = |capacity: Capacity| {
            capacity.bytes() + staging_size(capacity) + metadata + Staging::STATE_BYTES
        };
        let local_available = local.transient.available_bytes();
        let reusable = policy.reuse && reusable_bytes(requested) <= local_available;
        let mut capacity = requested;
        if reusable && requested.vertices >= 4096 {
            // Growing text and menus can reuse the same completed allocation
            // across small changes. Rounding never evicts storage for padding.
            let rounded = Capacity {
                vertices: requested.vertices.next_multiple_of(4096),
                indices: requested.indices.next_multiple_of(1024),
                ..requested
            };
            if reusable_bytes(rounded) <= local_available.min(budgets.transient.available_bytes())
                && staging_size(rounded) <= gpu.device.limits().max_buffer_size
            {
                capacity = rounded;
            }
        }
        let bytes = if reusable {
            reusable_bytes(capacity)
        } else {
            capacity.bytes() + metadata
        };
        let (ticket, local_ticket) = reserve_storage(&mut pool, budgets, local, bytes, limit)?;
        drop(pool);
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::BufferCreate);
        let create = |label, size, usage, mapped_at_creation| {
            gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage,
                mapped_at_creation,
            })
        };
        let (vertices, indices, staging) = if reusable {
            (
                create(
                    "reel reusable vertices",
                    capacity.vertices,
                    wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    false,
                ),
                create(
                    "reel reusable indices",
                    capacity.indices,
                    wgpu::BufferUsages::INDEX | wgpu::BufferUsages::COPY_DST,
                    false,
                ),
                Some(Staging::new(
                    gpu,
                    staging_size(capacity),
                    "reel geometry upload",
                )),
            )
        } else {
            let view = batch.full_view();
            reel_core::profile::geometry_upload(requested.vertices);
            reel_core::profile::geometry_upload(requested.indices);
            let vertices = create(
                "reel vertices",
                requested.vertices,
                wgpu::BufferUsages::VERTEX,
                true,
            );
            let indices = create(
                "reel indices",
                requested.indices,
                wgpu::BufferUsages::INDEX,
                true,
            );
            {
                let mut mapped = vertices
                    .slice(..)
                    .get_mapped_range_mut()
                    .map_err(|error| GpuError::Device(error.to_string()))?;
                view.vertices(|offset, bytes| {
                    mapped
                        .slice(offset..offset + bytes.len())
                        .copy_from_slice(bytes)
                });
                let mut mapped = indices
                    .slice(..)
                    .get_mapped_range_mut()
                    .map_err(|error| GpuError::Device(error.to_string()))?;
                view.indices(|offset, bytes| {
                    mapped
                        .slice(offset..offset + bytes.len())
                        .copy_from_slice(bytes)
                });
            }
            vertices.unmap();
            indices.unmap();
            (vertices, indices, None)
        };
        gpu.check()?;
        #[cfg(test)]
        {
            gpu.upload_creations
                .mesh_buffers
                .fetch_add(2, Ordering::Relaxed);
            gpu.upload_creations
                .geometry_staging
                .fetch_add(usize::from(reusable), Ordering::Relaxed);
        }
        Ok((
            Box::new(Allocation {
                capacity,
                ticket,
                storage: Buffers {
                    vertices,
                    indices,
                    instances: None,
                    staging,
                    layout: None,
                },
            }),
            local_ticket,
        ))
    }
}
#[path = "geometry_instances.rs"]
mod instances;
impl Buffers {
    pub fn has_staging(&self) -> bool {
        self.staging.is_some()
    }

    pub fn ready(&self) -> Result<bool, GpuError> {
        let Some(staging) = &self.staging else {
            return Ok(true);
        };
        match staging.mapping.load(Ordering::Acquire) {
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
    ) -> Result<u64, GpuError> {
        let Some(staging) = &self.staging else {
            // Immutable buffers were populated at creation.
            return Ok(batch.capacity().bytes());
        };
        let mut ranges = batch.upload_ranges(self.layout.as_ref()).peekable();
        if ranges.peek().is_none() {
            return Ok(0);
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
        let mut uploaded = 0;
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
            uploaded += vertex_bytes + (end - start);
        }
        staging.remap(encoder);
        Ok(uploaded)
    }
}
