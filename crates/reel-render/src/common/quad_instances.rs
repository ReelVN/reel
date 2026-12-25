//! Ordered exact-position quads: shared sampling attributes and 48-byte instances.
use super::{
    GpuError,
    mesh::{self, ImageSampling},
};
use reel_core::texture::ImageLayout;
use reel_ui::{
    frame::{FrameSprites, RecordLocation},
    kurbo::{Affine, Rect},
    peniko::{Extend, ImageQuality},
};

pub(crate) const INDICES: [u16; 6] = [0, 1, 2, 0, 2, 3];
pub(crate) const MAX_INSTANCES: usize = u16::MAX as usize;
// Amortize the shared template/index payload to at most half of ordinary u16
// quad geometry. Smaller calls go through the ordinary draw batch.
pub(crate) const MIN_INSTANCES: usize = 3;
pub(crate) struct Attribute {
    pub location: u32,
    pub components: u32,
    pub offset: u64,
}
pub(crate) const VERTEX_ATTRIBUTES: [Attribute; 3] = [
    Attribute {
        location: 0,
        components: 1,
        offset: 0,
    },
    Attribute {
        location: 1,
        components: 2,
        offset: 4,
    },
    Attribute {
        location: 3,
        components: 4,
        offset: 12,
    },
];
pub(crate) const INSTANCE_ATTRIBUTES: [Attribute; 3] = [
    Attribute {
        location: 4,
        components: 4,
        offset: 0,
    },
    Attribute {
        location: 5,
        components: 4,
        offset: 16,
    },
    Attribute {
        location: 2,
        components: 4,
        offset: 32,
    },
];
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct QuadVertex {
    pub corner: f32,
    pub uv: [f32; 2],
    pub window: [f32; 4],
}
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct Template {
    pub vertices: [QuadVertex; 4],
}
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct Instance {
    pub positions: [[f32; 2]; 4],
    pub color: [f32; 4],
}
const _: [(); 48] = [(); size_of::<Instance>()];
#[derive(Default)]
pub(crate) struct Batch {
    pub template: Template,
    pub instances: Vec<Instance>,
    pub repeat: [bool; 2],
}
impl Batch {
    pub fn bytes(&self) -> u64 {
        (self.instances.capacity() * size_of::<Instance>()) as u64
    }
    pub fn project(
        &mut self,
        batch: &FrameSprites,
        outer: Affine,
        layout: ImageLayout,
        size: [u32; 2],
        at: RecordLocation,
    ) -> Result<(), GpuError> {
        let sampler = batch.brush.sampler;
        let extend = [sampler.x_extend, sampler.y_extend];
        if sampler.quality == ImageQuality::High || extend.contains(&Extend::Reflect) {
            return Err(GpuError::Unsupported {
                at,
                record: "sprite image sampling",
            });
        }
        let repeat = extend.map(|mode| mode == Extend::Repeat);
        let window =
            ImageSampling::for_image(batch.brush.image.source_rect, layout, repeat).window();
        let local = mesh::quad_local(batch.bounds);
        let uv = super::replay::schedule::uv(layout);
        let vertices = std::array::from_fn(|corner| QuadVertex {
            corner: corner as f32,
            uv: mesh::project_uv(local[corner], uv),
            window,
        });
        let instances = &mut self.instances;
        instances.clear();
        let outer = outer * batch.transform;
        let viewport = Rect::new(0., 0., f64::from(size[0]), f64::from(size[1]));
        for sprite in &batch.instances {
            if sprite.alpha <= 0. || !sprite.has_area() {
                continue;
            }
            let transform = outer * sprite.transform(batch.bounds);
            let visible = transform
                .transform_rect_bbox(batch.bounds)
                .inflate(1., 1.)
                .intersect(viewport);
            if visible.width() <= 0. || visible.height() <= 0. {
                continue;
            }
            let positions = local.map(|p| mesh::project_position(p, transform, size));
            if positions.iter().flatten().any(|v| !v.is_finite()) {
                return Err(GpuError::Unsupported {
                    at,
                    record: "transformed geometry outside float32 range",
                });
            }
            let alpha = sprite.alpha * batch.composite.alpha * sampler.alpha;
            let color = batch.brush.image.color.map(|v| v * alpha);
            instances.push(Instance { positions, color });
        }
        if !instances.is_empty() && vertices.iter().flat_map(|v| v.uv).any(|v| !v.is_finite()) {
            return Err(GpuError::Unsupported {
                at,
                record: "sprite UV outside float32 range",
            });
        }
        self.template = Template { vertices };
        self.repeat = repeat;
        Ok(())
    }

    /// Clipped quads and video draws share the same projected vertices as instancing.
    pub fn mesh(&self) -> Result<mesh::Mesh, GpuError> {
        let mut mesh = mesh::Mesh::new();
        for sprite in &self.instances {
            let base = mesh.vertex_base(4)?;
            for (position, vertex) in sprite.positions.into_iter().zip(self.template.vertices) {
                mesh.vertices.push(mesh::Vertex {
                    position,
                    uv: vertex.uv,
                    color: sprite.color,
                    source_window: vertex.window,
                });
            }
            mesh.indices.extend(INDICES.map(|i| base + u32::from(i)));
        }
        Ok(mesh)
    }
}
