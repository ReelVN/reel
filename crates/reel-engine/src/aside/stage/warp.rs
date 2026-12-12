//! Image-local grid decoding. Animation changes one scalar and reuses the
//! immutable vertex array until the author supplies new displacement data.
use super::*;
use reel_ui::frame::ImageWarp;

pub(super) type Stamp = (HeapHandle, u64);

// Only deformed images pay for an identity stamp. A point is an immutable
// tuple, so the array's identity and revision cover the entire point list.
pub(super) fn initial_stamp(
    heap: &Heap,
    kind: &NodeKind,
    fields: Value,
) -> Result<Option<Box<Stamp>>, AdapterError> {
    if !matches!(kind, NodeKind::Image { warp: Some(_), .. }) {
        return Ok(None);
    }
    let field = appearance::ImageField::Warp.index() as u32;
    let grid = Grid::read(heap, heap.table_entry(fields, field)?.1)?;
    Ok(Some(Box::new(grid.stamp)))
}

struct Grid {
    columns: u8,
    rows: u8,
    points: Value,
    count: u32,
    stamp: Stamp,
}

impl Grid {
    fn read(heap: &Heap, value: Value) -> Result<Self, AdapterError> {
        let invalid = || {
            AdapterError::Input("warp requires (columns, rows, offsets) with 1..32 cells per axis")
        };
        let info = heap.info(value)?;
        if info.kind != ObjectKind::Tuple || info.len != 3 {
            return Err(invalid());
        }
        let dimension = |index| {
            heap.sequence_get(value, index)?
                .as_int()
                .filter(|n| (1..=32).contains(n))
                .map(|n| n as u8)
                .ok_or_else(invalid)
        };
        let columns = dimension(0)?;
        let rows = dimension(1)?;
        let points = heap.sequence_get(value, 2)?;
        let info = heap.info(points)?;
        let count = (u32::from(columns) + 1) * (u32::from(rows) + 1);
        if info.kind != ObjectKind::Array || info.len != count {
            return Err(AdapterError::Input(
                "warp requires (columns + 1) * (rows + 1) displacement pairs",
            ));
        }
        Ok(Self {
            columns,
            rows,
            points,
            count,
            stamp: (heap.handle(points)?, info.content_version),
        })
    }

    fn visit(&self, heap: &Heap, mut accept: impl FnMut([f32; 2])) -> Result<(), AdapterError> {
        let invalid = || AdapterError::Input("warp offsets require finite (dx, dy) pairs in -2..2");
        for index in 0..self.count {
            let pair = heap.sequence_get(self.points, index)?;
            let info = heap.info(pair)?;
            if info.kind != ObjectKind::Tuple || info.len != 2 {
                return Err(invalid());
            }
            let x = number(heap.sequence_get(pair, 0)?)?;
            let y = number(heap.sequence_get(pair, 1)?)?;
            if x.abs() > 2. || y.abs() > 2. {
                return Err(invalid());
            }
            accept([x as f32, y as f32]);
        }
        Ok(())
    }
}

pub(super) fn validate_grid(heap: &Heap, value: Value) -> Result<(), HeapError> {
    if value.tag() == ValueTag::Null {
        return Ok(());
    }
    Grid::read(heap, value)
        .and_then(|grid| grid.visit(heap, |_| {}))
        .map_err(|_| HeapError::TypeMismatch)
}

fn weight(value: Value) -> Result<f32, AdapterError> {
    let strength = number(value)?;
    if strength.abs() > 1. {
        return Err(AdapterError::Input("warp_weight must be between -1 and 1"));
    }
    Ok(strength as f32)
}

pub(super) fn validate_weight(_: &Heap, value: Value) -> Result<(), HeapError> {
    weight(value)
        .map(|_| ())
        .map_err(|_| HeapError::TypeMismatch)
}

pub(super) fn project(
    heap: &Heap,
    value: Value,
    strength: Value,
    ordinary_fit: bool,
    previous: Option<(&ImageWarp, Stamp)>,
) -> Result<(Option<ImageWarp>, Option<Stamp>), AdapterError> {
    let weight = weight(strength)?;
    if value.tag() == ValueTag::Null {
        return Ok((None, None));
    }
    if !ordinary_fit {
        return Err(AdapterError::Input(
            "warp excludes corners, nine-slicing and repetition",
        ));
    }
    let grid = Grid::read(heap, value)?;
    let offsets = if let Some((old, stamp)) = previous
        && stamp == grid.stamp
    {
        old.offsets.clone()
    } else {
        let mut offsets = Vec::with_capacity(grid.count as usize);
        grid.visit(heap, |point| offsets.push(point))?;
        offsets.into()
    };
    Ok((
        Some(ImageWarp {
            columns: grid.columns,
            rows: grid.rows,
            weight,
            offsets,
        }),
        Some(grid.stamp),
    ))
}
