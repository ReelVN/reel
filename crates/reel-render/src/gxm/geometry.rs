use super::{GpuError, native};
use crate::common::geometry::{Allocation, Capacity, Pool};

pub(super) struct Buffers {
    pub vertices: native::VertexBuffer,
    pub indices: native::IndexBuffer,
    pub instances: Option<Box<native::VertexBuffer>>,
    pub layout: Option<crate::common::draw_batch::Layout>,
}
pub(super) type Storage = Box<Allocation<Buffers>>;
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
impl Buffers {
    pub fn upload_segments<T>(
        &mut self,
        gpu: &super::ownership::Device,
        capacity: Capacity,
        batch: &crate::common::draw_batch::Batch<T>,
    ) -> Result<bool, GpuError> {
        let Some(layout) = self
            .layout
            .as_ref()
            .filter(|layout| layout.score(batch) != 0)
        else {
            return Ok(false);
        };
        let narrow = capacity.index_format == crate::common::indices::Format::U16;
        for range in batch.upload_ranges(Some(layout)) {
            let packed = batch.view(range.clone()).pack();
            gpu.update_vertex_range(
                &mut self.vertices,
                range.vertices.start,
                bytemuck::cast_slice(&packed.vertices),
            )?;
            reel_core::profile::geometry_upload(
                std::mem::size_of_val(packed.vertices.as_ref()) as u64
            );
            if narrow {
                let values =
                    &bytemuck::cast_slice::<u32, u16>(&packed.indices)[..range.indices.len()];
                gpu.update_index_range_u16(&mut self.indices, range.indices.start, values)?;
                reel_core::profile::geometry_upload(std::mem::size_of_val(values) as u64);
            } else {
                gpu.update_index_range(&mut self.indices, range.indices.start, &packed.indices)?;
                reel_core::profile::geometry_upload(
                    std::mem::size_of_val(packed.indices.as_slice()) as u64,
                );
            }
        }
        Ok(true)
    }
}
#[derive(Default)]
pub(super) struct Cache {
    pool: Pool<Buffers>,
    pub shapes: crate::common::recording_cache::Shapes,
    pub glyphs: GlyphGeometry,
}
impl Cache {
    pub fn take_batch<T>(
        &mut self,
        batch: &crate::common::draw_batch::Batch<T>,
    ) -> Option<Storage> {
        self.pool.take_eligible(
            batch.capacity(),
            |storage| storage.instances.is_none(),
            |storage| {
                storage
                    .layout
                    .as_ref()
                    .map_or(0, |layout| layout.score(batch))
            },
        )
    }
    pub fn put(&mut self, storage: Storage) {
        self.pool.put(storage);
    }
    pub fn bytes(&self) -> u64 {
        self.pool.bytes()
            + self.pool.additional_bytes(|storage| {
                storage.layout.as_ref().map_or(0, |layout| layout.bytes())
            })
            + self.shapes.bytes()
            + self.glyphs.bytes()
    }
    pub fn begin_replay(&mut self) {
        self.shapes.begin_replay();
        self.glyphs.begin_replay();
    }
    pub fn clear(&mut self) {
        self.pool.clear();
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
    let mut storage = if let Some(mut storage) = cache.take_batch(batch) {
        if !storage
            .storage
            .upload_segments(gpu, storage.capacity, batch)?
        {
            let packed = batch.full_view().pack();
            gpu.update_vertices(
                &mut storage.storage.vertices,
                bytemuck::cast_slice(&packed.vertices),
            )?;
            reel_core::profile::geometry_upload(
                std::mem::size_of_val(packed.vertices.as_ref()) as u64
            );
            match packed.format {
                crate::common::indices::Format::U16 => gpu.update_indices_u16(
                    &mut storage.storage.indices,
                    bytemuck::cast_slice(&packed.indices),
                )?,
                crate::common::indices::Format::U32 => {
                    gpu.update_indices(&mut storage.storage.indices, &packed.indices)?
                }
            }
            reel_core::profile::geometry_upload(
                std::mem::size_of_val(packed.indices.as_slice()) as u64
            );
        }
        storage
    } else {
        let packed = batch.full_view().pack();
        create(gpu, batch.capacity(), &packed)?
    };
    crate::common::draw_batch::Layout::record(&mut storage.storage.layout, batch);
    Ok(storage)
}
fn create(
    gpu: &super::ownership::Device,
    requested: Capacity,
    packed: &crate::common::draw_batch::Packed<'_>,
) -> Result<Storage, GpuError> {
    let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::BufferCreate);
    let vertices = gpu.vertex_buffer(
        bytemuck::cast_slice(&packed.vertices),
        12,
        &super::programs::attributes(),
    )?;
    reel_core::profile::geometry_upload(requested.vertices);
    let indices = match packed.format {
        crate::common::indices::Format::U16 => {
            gpu.index_buffer_u16(bytemuck::cast_slice(&packed.indices))?
        }
        crate::common::indices::Format::U32 => gpu.index_buffer(&packed.indices)?,
    };
    reel_core::profile::geometry_upload(requested.indices);
    Ok(Box::new(Allocation {
        capacity: requested,
        storage: Buffers {
            vertices,
            indices,
            instances: None,
            layout: None,
        },
    }))
}
