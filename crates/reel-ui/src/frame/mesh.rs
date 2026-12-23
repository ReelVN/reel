// Copyright 2026 Reel contributors
// SPDX-License-Identifier: Apache-2.0

//! Image deformation shared by recorded widgets, portable frames and retained scenes.
use super::*;

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
struct Storage {
    points: Vec<[f32; 2]>,
    // Restored drawings are covered by the retained frame's own reservation.
    #[serde(skip)]
    _ticket: Option<BudgetTicket>,
}

/// Immutable displacement pairs shared by a stage node and its recorded views.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct WarpOffsets(Arc<Storage>);

impl WarpOffsets {
    /// CPU output reservation for the vector capacity and shared owner.
    pub fn bytes(capacity: usize) -> u64 {
        (size_of::<Storage>() + 2 * size_of::<usize>() + capacity * size_of::<[f32; 2]>()) as u64
    }

    /// The producer reserves before allocating and adjusts to actual capacity.
    pub fn new(points: Vec<[f32; 2]>, ticket: BudgetTicket) -> Self {
        assert_eq!(ticket.bytes(), Self::bytes(points.capacity()));
        Self(Arc::new(Storage {
            points,
            _ticket: Some(ticket),
        }))
    }
}

impl std::ops::Deref for WarpOffsets {
    type Target = [[f32; 2]];
    fn deref(&self) -> &Self::Target {
        &self.0.points
    }
}

/// Displacements from a regular grid over the fitted image. Coordinates are
/// fractions of the unwarped width and height, before applying the weight.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ImageWarp {
    /// Number of horizontal cells, from 1 through 32.
    pub columns: u8,
    /// Number of vertical cells, from 1 through 32.
    pub rows: u8,
    /// Displacement multiplier in -1..=1. Zero restores the fitted rectangle.
    pub weight: f32,
    /// One offset per vertex, left to right and then top to bottom.
    pub offsets: WarpOffsets,
}

impl PartialEq for ImageWarp {
    fn eq(&self, other: &Self) -> bool {
        self.weight == other.weight
            && self.columns == other.columns
            && self.rows == other.rows
            && (Arc::ptr_eq(&self.offsets.0, &other.offsets.0) || *self.offsets == *other.offsets)
    }
}

impl ImageWarp {
    /// Number of vertices in a row-major grid, or `None` if either axis is
    /// outside the supported range of 1 to 32 cells.
    pub fn vertex_count(columns: u8, rows: u8) -> Option<u32> {
        if !(1..=32).contains(&columns) || !(1..=32).contains(&rows) {
            return None;
        }
        Some((u32::from(columns) + 1) * (u32::from(rows) + 1))
    }

    /// Whether this grid has the exact vertex count and bounded, finite offsets.
    pub fn is_valid(&self) -> bool {
        Self::vertex_count(self.columns, self.rows)
            .is_some_and(|count| self.offsets.len() == count as usize)
            && self.weight.abs() <= 1.
            && self
                .offsets
                .iter()
                .all(|[x, y]| x.abs() <= 2. && y.abs() <= 2.)
    }

    pub(super) fn storage_bytes(&self) -> usize {
        WarpOffsets::bytes(self.offsets.0.points.capacity()) as usize
    }

    fn vertices(&self, bounds: Rect) -> impl DoubleEndedIterator<Item = ([f32; 2], [f32; 2])> + '_ {
        let stride = usize::from(self.columns) + 1;
        let width = bounds.width() as f32;
        let height = bounds.height() as f32;
        let dx = width / f32::from(self.columns);
        let dy = height / f32::from(self.rows);
        let sx = width * self.weight;
        let sy = height * self.weight;
        self.offsets
            .chunks_exact(stride)
            .enumerate()
            .flat_map(move |(row, points)| {
                let y = if row == usize::from(self.rows) {
                    bounds.y1 as f32
                } else {
                    bounds.y0 as f32 + row as f32 * dy
                };
                points.iter().enumerate().map(move |(col, &[ox, oy])| {
                    let x = if col == stride - 1 {
                        bounds.x1 as f32
                    } else {
                        bounds.x0 as f32 + col as f32 * dx
                    };
                    ([x, y], [x + ox * sx, y + oy * sy])
                })
            })
    }

    pub(crate) fn ink_bounds(&self, bounds: Rect) -> Rect {
        let mut left = f32::INFINITY;
        let mut top = f32::INFINITY;
        let mut right = f32::NEG_INFINITY;
        let mut bottom = f32::NEG_INFINITY;
        for (_, [x, y]) in self.vertices(bounds) {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x);
            bottom = bottom.max(y);
        }
        Rect::new(left.into(), top.into(), right.into(), bottom.into())
    }
}

/// A fitted image whose source coordinates stay fixed as its grid moves.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct FrameMesh {
    /// Maps the deformed image into frame coordinates.
    pub transform: Affine,
    /// Undeformed local image rectangle.
    pub bounds: Rect,
    /// Shared source, tint and sampling state.
    pub brush: ImageBrush<FrameImage>,
    /// Maps undeformed local coordinates to logical source pixels.
    pub brush_transform: Affine,
    /// Blend and opacity of the image.
    #[serde(with = "wire::CompositeDef")]
    pub composite: Composite,
    /// Immutable displacements applied only to positions.
    pub warp: ImageWarp,
}

impl FrameMesh {
    pub(super) fn from_fill(op: FrameOp, warp: &ImageWarp) -> Result<Self, BuildErrorKind> {
        let FrameOp::Draw(FrameDraw::Fill {
            transform,
            shape: Geometry::Rect(bounds),
            brush: Brush::Image(brush),
            brush_transform,
            composite,
            ..
        }) = op
        else {
            return Err(BuildErrorKind::InvalidRecord);
        };
        Ok(Self {
            transform,
            bounds,
            brush,
            brush_transform: brush_transform.unwrap_or(Affine::IDENTITY),
            composite,
            warp: warp.clone(),
        })
    }

    /// Row-major pairs of source and displaced local positions. The brush
    /// transform applies to the former and the image transform to the latter.
    pub fn vertices(&self) -> impl DoubleEndedIterator<Item = ([f32; 2], [f32; 2])> + '_ {
        self.warp.vertices(self.bounds)
    }

    /// Local ink bounds before the image transform. A piecewise linear
    /// triangle can only reach its extrema at one of the grid vertices.
    pub fn ink_bounds(&self) -> InkBounds {
        InkBounds::Rect(self.warp.ink_bounds(self.bounds))
    }
}

impl Building {
    pub(super) fn image_warp(&self) -> Option<&ImageWarp> {
        let c = self.cursors.last()?;
        if c.stream.is_some() {
            return None;
        }
        self.source.plan.layers[c.layer]
            .command_owners()
            .get(c.owner_range)?
            .image_warp
            .as_ref()
    }
}
