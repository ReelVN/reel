use super::{GpuError, native};
use crate::common::draw_batch::{Capacity, Format};
use std::collections::VecDeque;
pub(super) struct Buffers {
    pub vertices: native::VertexBuffer,
    pub indices: native::IndexBuffer,
    pub instances: Option<Box<native::VertexBuffer>>,
}
pub(super) struct Allocation {
    capacity: Capacity,
    pub storage: Buffers,
}
pub(super) type Storage = Box<Allocation>;
#[path = "geometry_instances.rs"]
mod instances;
pub(super) use instances::{instance_attributes, upload as upload_instances, vertex_attributes};
type GlyphGeometry = crate::common::recording_cache::Cache<
    crate::common::recording_cache::GlyphDependency,
    crate::common::recording_cache::Glyphs<
        std::rc::Rc<super::draw::Page>,
        std::rc::Rc<super::draw::Glyph>,
    >,
>;

#[derive(Default)]
pub(super) struct Cache {
    completed: VecDeque<Storage>,
    scratch: Vec<u32>,
    pub sprites: crate::common::quad_instances::Batch,
    pub shapes: crate::common::recording_cache::Shapes,
    pub glyphs: GlyphGeometry,
}
impl Cache {
    fn take(&mut self, capacity: Capacity, instanced: bool) -> Option<Storage> {
        let i = self.completed.iter().position(|item| {
            item.storage.instances.is_some() == instanced
                && item.capacity.index_format == capacity.index_format
                && item.capacity.vertices >= capacity.vertices
                && item.capacity.indices >= capacity.indices
        })?;
        self.completed.remove(i)
    }
    // Only the fence owner returns these native buffers.
    pub fn put(&mut self, storage: Storage) {
        if self.completed.len() == 64 {
            self.completed.pop_front();
        }
        self.completed.push_back(storage);
    }
    pub fn bytes(&self) -> u64 {
        self.completed
            .iter()
            .map(|s| s.capacity.bytes())
            .sum::<u64>()
            + (self.scratch.capacity() * 4) as u64
            + self.sprites.bytes()
            + self.shapes.bytes()
            + self.glyphs.bytes()
    }
    pub fn begin_replay(&mut self) {
        self.shapes.begin_replay();
        self.glyphs.begin_replay();
    }
    pub fn clear(&mut self) {
        self.completed.clear();
        self.scratch = Vec::new();
        self.sprites = Default::default();
        self.shapes.clear();
        self.glyphs.clear();
    }
}
pub(super) fn upload_batch<T>(
    cache: &mut Cache,
    gpu: &super::ownership::Device,
    batch: &crate::common::draw_batch::Batch<T>,
) -> Result<Storage, GpuError> {
    let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::GeometryUpload);
    let capacity = batch.capacity();
    let reuse = cache.take(capacity, false);
    cache.scratch.resize(capacity.bytes() as usize / 4, 0);
    batch.pack(bytemuck::cast_slice_mut(&mut cache.scratch));
    let (vertices, indices) = cache.scratch.split_at(capacity.vertices as usize / 4);
    let vertices = bytemuck::cast_slice::<u32, f32>(vertices);
    reel_core::profile::geometry_upload(capacity.bytes());
    if let Some(mut slot) = reuse {
        gpu.update_vertices(&mut slot.storage.vertices, vertices)?;
        match capacity.index_format {
            Format::U16 => {
                gpu.update_indices_u16(&mut slot.storage.indices, bytemuck::cast_slice(indices))?
            }
            Format::U32 => gpu.update_indices(&mut slot.storage.indices, indices)?,
        }
        return Ok(slot);
    }
    let vertices = gpu.vertex_buffer(vertices, 12, &super::programs::attributes())?;
    let indices = match capacity.index_format {
        Format::U16 => gpu.index_buffer_u16(bytemuck::cast_slice(indices))?,
        Format::U32 => gpu.index_buffer(indices)?,
    };
    Ok(Box::new(Allocation {
        capacity,
        storage: Buffers {
            vertices,
            indices,
            instances: None,
        },
    }))
}
