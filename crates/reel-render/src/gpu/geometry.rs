//! Geometry occupies byte ranges in the same fence-owned pages as uniforms.
use super::GpuError;
use crate::common::{draw_batch, quad_instances};
use std::{
    sync::{Arc, Mutex},
    ops::Range,
};

type GlyphGeometry = crate::common::recording_cache::Cache<
    crate::common::recording_cache::GlyphDependency,
    crate::common::recording_cache::Glyphs<
        Arc<super::glyph_cache::Page>,
        Arc<super::glyph_cache::Glyph>,
    >,
>;
#[derive(Default)]
pub(super) struct Cache {
    pub sprites: Mutex<quad_instances::Batch>,
    pub shapes: Mutex<crate::common::recording_cache::Shapes>,
    pub glyphs: Mutex<GlyphGeometry>,
}
impl Cache {
    pub fn bytes(&self) -> u64 {
        self.shapes.lock().unwrap().bytes()
            + self.glyphs.lock().unwrap().bytes()
            + self.sprites.lock().unwrap().bytes()
    }
    pub fn begin_replay(&self) {
        self.shapes.lock().unwrap().begin_replay();
        self.glyphs.lock().unwrap().begin_replay();
    }
    pub fn clear(&self) {
        self.shapes.lock().unwrap().clear();
        self.glyphs.lock().unwrap().clear();
        *self.sprites.lock().unwrap() = Default::default();
    }
}

pub(super) struct Geometry {
    buffer: wgpu::Buffer,
    vertices: Range<u64>,
    indices: Range<u64>,
    instances: Option<Range<u64>>,
    format: wgpu::IndexFormat,
}
impl Geometry {
    pub fn bind(self, pass: &mut wgpu::RenderPass<'_>) {
        pass.set_vertex_buffer(0, self.buffer.slice(self.vertices));
        if let Some(instances) = self.instances {
            pass.set_vertex_buffer(1, self.buffer.slice(instances));
        }
        pass.set_index_buffer(self.buffer.slice(self.indices), self.format);
    }
}
impl super::uniform::Batch<'_> {
    pub fn mesh<T>(&mut self, batch: &draw_batch::Batch<T>) -> Result<Geometry, GpuError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::GeometryUpload);
        let size = batch.capacity();
        let (buffer, start, data) = self.geometry(size.bytes() as usize)?;
        batch.pack(data);
        let index = start + size.vertices;
        Ok(Geometry {
            buffer,
            vertices: start..index,
            indices: index..index + size.indices,
            instances: None,
            format: match size.index_format {
                draw_batch::Format::U16 => wgpu::IndexFormat::Uint16,
                draw_batch::Format::U32 => wgpu::IndexFormat::Uint32,
            },
        })
    }
    pub fn instances(&mut self, batch: &quad_instances::Batch) -> Result<Geometry, GpuError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::GeometryUpload);
        let vertices = bytemuck::bytes_of(&batch.template);
        let indices: &[u8] = bytemuck::cast_slice(&quad_instances::INDICES);
        let instances: &[u8] = bytemuck::cast_slice(&batch.instances);
        let (buffer, start, data) =
            self.geometry(vertices.len() + indices.len() + instances.len())?;
        let mut cursor = 0;
        let mut write = |bytes: &[u8]| {
            let from = cursor;
            cursor += bytes.len();
            data[from..cursor].copy_from_slice(bytes);
            start + from as u64..start + cursor as u64
        };
        Ok(Geometry {
            buffer,
            vertices: write(vertices),
            indices: write(indices),
            instances: Some(write(instances)),
            format: wgpu::IndexFormat::Uint16,
        })
    }
}
