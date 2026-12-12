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
        let stride = columns + 1;
        let transform = outer * draw.transform;
        let source_uv = texture_uv * draw.brush_transform;
        let alpha = draw.composite.alpha * sampler.alpha;
        let color = draw.brush.image.color.map(|channel| channel * alpha);
        mesh.bounded_color = BoundedColor::new(color);
        let source_window = sampling.window();
        let project = |(source, displaced)| {
            let position = project_position(displaced, transform, size);
            let uv = project_uv(source, source_uv);
            if position.iter().chain(&uv).any(|n| !n.is_finite()) {
                return Err(GpuError::Unsupported {
                    at,
                    record: "transformed geometry outside float32 range",
                });
            }
            Ok(Vertex {
                position,
                uv,
                color,
                source_window,
            })
        };

        // Size scratch for the visible rows only. Even a discarded vertex
        // must pass the same position and UV range checks as visible ones.
        let limit = 1. + 2. / size[1] as f32;
        let top = outside_bands(draw.vertices().map(project), stride, limit)?;
        if top == usize::from(warp.rows) {
            return Ok(mesh);
        }
        let bottom = outside_bands(draw.vertices().rev().map(project), stride, limit)?;
        let rows = usize::from(warp.rows) - top - bottom;
        let count = (rows + 1) * stride;
        mesh.allocation.grow(&mut mesh.vertices, count)?;
        for point in draw.vertices().skip(top * stride).take(count) {
            mesh.vertices.push(project(point)?);
        }
        mesh.allocation
            .grow(&mut mesh.indices, columns * rows * 6)?;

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

/// Two adjacent rows entirely beyond the same vertical edge cannot cover
/// a pixel. Stop at the first crossing, even on folded or inverted grids.
fn outside_bands(
    mut vertices: impl Iterator<Item = Result<Vertex, GpuError>>,
    stride: usize,
    limit: f32,
) -> Result<usize, GpuError> {
    let y = vertices.next().expect("validated image grid")?.position[1];
    if y.abs() <= limit {
        return Ok(0);
    }
    let side = y.signum();
    let mut outside = 1;
    for vertex in vertices {
        if side * vertex?.position[1] <= limit {
            break;
        }
        outside += 1;
    }
    Ok((outside / stride).saturating_sub(1))
}
