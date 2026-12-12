//! A deformed image is one indexed draw. Adjacent cells share their edge
//! vertices, including the original source UVs, on both graphics backends.
use super::{Allocation, GpuError, ImageSampling, Mesh, Vertex, project_position, project_uv};
use crate::common::precision::BoundedColor;
use reel_ui::{
    frame::{FrameMesh, RecordLocation},
    kurbo::Affine,
    peniko::{Extend, ImageQuality},
};

impl Mesh {
    pub(crate) fn warped_image(
        allocation: Allocation,
        draw: &FrameMesh,
        outer: Affine,
        size: [u32; 2],
        texture_uv: Affine,
        sampling: ImageSampling,
        at: RecordLocation,
    ) -> Result<Self, GpuError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::GeometryPrepare);
        let sampler = &draw.brush.sampler;
        if sampler.quality == ImageQuality::High
            || sampler.x_extend != Extend::Pad
            || sampler.y_extend != Extend::Pad
        {
            return Err(GpuError::Unsupported {
                at,
                record: "mesh image sampling",
            });
        }
        let mut mesh = Self::new(allocation);
        let warp = &draw.warp;
        debug_assert!(warp.is_valid());
        let columns = usize::from(warp.columns);
        let rows = usize::from(warp.rows);
        let stride = columns + 1;
        mesh.allocation
            .grow(&mut mesh.vertices, warp.offsets.len())?;
        mesh.allocation
            .grow(&mut mesh.indices, columns * rows * 6)?;

        let transform = outer * draw.transform;
        let source_uv = texture_uv * draw.brush_transform;
        let alpha = draw.composite.alpha * sampler.alpha;
        let color = draw.brush.image.color.map(|channel| channel * alpha);
        mesh.bounded_color = BoundedColor::new(color);
        let source_window = sampling.window();
        for (source, displaced) in draw.vertices() {
            let position = project_position(displaced, transform, size);
            let uv = project_uv(source, source_uv);
            if position.iter().chain(&uv).any(|n| !n.is_finite()) {
                return Err(GpuError::Unsupported {
                    at,
                    record: "transformed geometry outside float32 range",
                });
            }
            mesh.vertices.push(Vertex {
                position,
                uv,
                color,
                source_window,
            });
        }

        // Preserve the ordinary image quad's top-left to bottom-right diagonal.
        for row in 0..rows {
            for column in 0..columns {
                let top = (row * stride + column) as u32;
                let bottom = top + stride as u32;
                mesh.indices
                    .extend([top, top + 1, bottom + 1, top, bottom + 1, bottom]);
            }
        }
        Ok(mesh)
    }
}
