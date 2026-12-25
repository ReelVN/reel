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
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct QuadVertex {
    pub corner: f32,
    pub uv: [f32; 2],
    pub window: [f32; 4],
}
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct Template {
    pub vertices: [QuadVertex; 4],
}
#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
pub(crate) struct Instance {
    pub positions: [[f32; 4]; 2],
    pub color: [f32; 4],
}
const _: [(); 48] = [(); size_of::<Instance>()];
impl Instance {
    pub fn position(&self, corner: usize) -> [f32; 2] {
        let pair = &self.positions[corner / 2];
        let offset = corner % 2 * 2;
        [pair[offset], pair[offset + 1]]
    }
}
/// Validated stack-only input. Both backends use the original filtering order,
/// f64 affine operations and local f32 conversion from ordinary mesh expansion.
pub(crate) struct Input<'a> {
    batch: &'a FrameSprites,
    pub template: Template,
    local: [[f32; 2]; 4],
    outer: Affine,
    size: [u32; 2],
    at: RecordLocation,
}
impl<'a> Input<'a> {
    pub fn sprites(
        batch: &'a FrameSprites,
        outer: Affine,
        layout: ImageLayout,
        uv: Affine,
        size: [u32; 2],
        at: RecordLocation,
    ) -> Result<Option<Self>, GpuError> {
        if batch.brush.sampler.quality == ImageQuality::High
            || batch.brush.sampler.x_extend == Extend::Reflect
            || batch.brush.sampler.y_extend == Extend::Reflect
        {
            return Err(GpuError::Unsupported {
                at,
                record: "sprite image sampling",
            });
        }
        if batch.composite.blend != Default::default() {
            return Ok(None);
        }
        let local = mesh::quad_local(batch.bounds);
        let window = ImageSampling::for_image(
            batch.brush.image.source_rect,
            layout,
            [
                batch.brush.sampler.x_extend == Extend::Repeat,
                batch.brush.sampler.y_extend == Extend::Repeat,
            ],
        )
        .window();
        let vertices = std::array::from_fn(|corner| QuadVertex {
            corner: corner as f32,
            uv: mesh::project_uv(local[corner], uv),
            window,
        });
        if vertices
            .iter()
            .flat_map(|vertex| vertex.uv)
            .any(|value| !value.is_finite())
        {
            // The ordinary path validates UV only for visible quads.
            return Ok(None);
        }
        Ok(Some(Self {
            batch,
            template: Template { vertices },
            local,
            outer: outer * batch.transform,
            size,
            at,
        }))
    }
}
pub(crate) struct Batch {
    pub template: Template,
    pub instances: smallvec::SmallVec<[Instance; 8]>,
}
impl Batch {
    pub fn new(input: &Input<'_>) -> Result<Self, GpuError> {
        let mut batch = Self {
            template: input.template,
            instances: Default::default(),
        };
        let viewport = Rect::new(0., 0., f64::from(input.size[0]), f64::from(input.size[1]));
        for sprite in &input.batch.instances {
            if sprite.alpha <= 0. || !sprite.has_area() {
                continue;
            }
            let transform = input.outer * sprite.transform(input.batch.bounds);
            let visible = transform
                .transform_rect_bbox(input.batch.bounds)
                .inflate(1., 1.)
                .intersect(viewport);
            if visible.width() <= 0. || visible.height() <= 0. {
                continue;
            }
            let positions = input
                .local
                .map(|position| mesh::project_position(position, transform, input.size));
            if positions.iter().flatten().any(|value| !value.is_finite()) {
                return Err(GpuError::Unsupported {
                    at: input.at,
                    record: "transformed geometry outside float32 range",
                });
            }
            let alpha =
                sprite.alpha * input.batch.composite.alpha * input.batch.brush.sampler.alpha;
            let color = input.batch.brush.image.color.map(|value| value * alpha);
            batch.instances.push(Instance {
                positions: [
                    [
                        positions[0][0],
                        positions[0][1],
                        positions[1][0],
                        positions[1][1],
                    ],
                    [
                        positions[2][0],
                        positions[2][1],
                        positions[3][0],
                        positions[3][1],
                    ],
                ],
                color,
            });
        }
        Ok(batch)
    }
    pub fn scissor(
        &self,
        scissor: super::scissor::Scissor,
        size: [u32; 2],
    ) -> super::scissor::Scissor {
        scissor.for_positions(
            self.instances
                .iter()
                .flat_map(|instance| (0..4).map(|corner| instance.position(corner))),
            size,
        )
    }
}
