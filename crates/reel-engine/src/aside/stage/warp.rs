//! Decode the authored shapes once. Pose updates touch only the selected
//! model fields and publish one immutable grid for all drawing backends.
use super::*;
use aside_vm::HeapReservation;
use reel_ui::frame::{ImageWarp, WarpOffsets};
use std::rc::Rc;

const MAX_SHAPES: usize = 8;
pub(super) const FIT_MESSAGE: &str = "warp excludes corners, nine-slicing and repetition";
type Offset = [f32; 2];
type Version = (HeapHandle, u64);

pub(super) struct Stamp {
    descriptor: HeapHandle,
    points: Version,
    mix: Option<Rc<Mix>>,
    pose_version: u64,
    weights: [f32; MAX_SHAPES],
}

struct Mix {
    pose: HeapHandle,
    structure_version: u64,
    channels: Vec<Channel>,
    _charge: HeapReservation,
}

struct Channel {
    position: Option<u32>,
    offsets: Vec<Offset>,
}

pub(super) fn pose(stamp: Option<&Stamp>) -> Option<HeapHandle> {
    Some(stamp?.mix.as_ref()?.pose)
}

pub(super) fn pose_changed(heap: &Heap, stamp: Option<&Stamp>) -> Result<bool, AdapterError> {
    let Some(stamp) = stamp else { return Ok(false) };
    let Some(mix) = &stamp.mix else {
        return Ok(false);
    };
    Ok(heap.info(heap.import_handle(mix.pose)?)?.content_version != stamp.pose_version)
}

struct Grid {
    columns: u8,
    rows: u8,
    points: Value,
    count: u32,
    version: Version,
    pose: Option<Value>,
}

impl Grid {
    fn read(heap: &Heap, value: Value) -> Result<Self, AdapterError> {
        let invalid = || {
            AdapterError::Input(
                "warp requires (columns, rows, offsets) or (columns, rows, shapes, pose) with 1..32 cells per axis",
            )
        };
        let info = heap.info(value)?;
        if info.kind != ObjectKind::Tuple || !(3..=4).contains(&info.len) {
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
        let count = (u32::from(columns) + 1) * (u32::from(rows) + 1);
        let pose = if info.len == 4 {
            let pose = heap.sequence_get(value, 3)?;
            if !heap.is_model_table(pose)? || heap.table_len(pose)? > 64 {
                return Err(AdapterError::Input(
                    "warp pose requires a model table of up to 64 fields",
                ));
            }
            if !(1..=MAX_SHAPES as u32).contains(&heap.table_len(points)?) {
                return Err(AdapterError::Input("warp requires 1..8 named shapes"));
            }
            Some(pose)
        } else {
            None
        };
        Ok(Self {
            columns,
            rows,
            points,
            count,
            version: (heap.handle(points)?, heap.info(points)?.content_version),
            pose,
        })
    }

    fn visit(
        &self,
        heap: &Heap,
        points: Value,
        mut accept: impl FnMut(Offset),
    ) -> Result<(), AdapterError> {
        let info = heap.info(points)?;
        if info.kind != ObjectKind::Array || info.len != self.count {
            return Err(AdapterError::Input(
                "warp requires (columns + 1) * (rows + 1) displacement pairs",
            ));
        }
        for index in 0..self.count {
            accept(offset(heap, heap.sequence_get(points, index)?)?);
        }
        Ok(())
    }

    fn offsets(&self) -> Result<Vec<Offset>, AdapterError> {
        let mut points = Vec::new();
        points
            .try_reserve_exact(self.count as usize)
            .map_err(|_| AdapterError::Allocation)?;
        Ok(points)
    }

    fn project_offsets(
        &self,
        heap: &Heap,
        pool: &BudgetPool,
        mix: Option<&Mix>,
        weights: &[f32; MAX_SHAPES],
    ) -> Result<WarpOffsets, AdapterError> {
        // Keep the previous grid charged until its last recorded view drops.
        let mut ticket = pool
            .reserve(WarpOffsets::bytes(self.count as usize))
            .map_err(|_| AdapterError::Allocation)?;
        let mut points = self.offsets()?;
        ticket
            .resize(WarpOffsets::bytes(points.capacity()))
            .map_err(|_| AdapterError::Allocation)?;
        if let Some(mix) = mix {
            mix.blend(weights, &mut points);
        } else {
            self.visit(heap, self.points, |point| points.push(point))?;
        }
        Ok(WarpOffsets::new(points, ticket))
    }

    fn mix(&self, heap: &Heap, pose: Value) -> Result<Mix, AdapterError> {
        let count = heap.table_len(self.points)? as usize;
        let bytes = size_of::<Mix>()
            + 2 * size_of::<usize>()
            + count * (size_of::<Channel>() + self.count as usize * size_of::<Offset>());
        let mut charge = heap.budget_usage().reserve(bytes as u64)?;
        let mut channels = Vec::new();
        channels
            .try_reserve_exact(count)
            .map_err(|_| AdapterError::Allocation)?;
        let mut allocated = bytes + (channels.capacity() - count) * size_of::<Channel>();
        charge.resize(allocated as u64)?;
        for i in 0..count {
            let (name, points) = heap.table_entry(self.points, i as u32)?;
            let position = channel_position(heap, pose, name)?;
            let mut offsets = self.offsets()?;
            allocated += (offsets.capacity() - self.count as usize) * size_of::<Offset>();
            charge.resize(allocated as u64)?;
            self.visit(heap, points, |point| offsets.push(point))?;
            channels.push(Channel { position, offsets });
        }
        Ok(Mix {
            pose: heap.handle(pose)?,
            structure_version: heap.info(pose)?.structure_version,
            channels,
            _charge: charge,
        })
    }
}

fn offset(heap: &Heap, pair: Value) -> Result<Offset, AdapterError> {
    let invalid = || AdapterError::Input("warp offsets require finite (dx, dy) pairs in -2..2");
    let info = heap.info(pair)?;
    if info.kind != ObjectKind::Tuple || info.len != 2 {
        return Err(invalid());
    }
    let x = number(heap.sequence_get(pair, 0)?)?;
    let y = number(heap.sequence_get(pair, 1)?)?;
    if x.abs() > 2. || y.abs() > 2. {
        return Err(invalid());
    }
    Ok([x as f32, y as f32])
}

pub(in crate::aside) fn sample_field(
    vm: &mut aside_vm::executor::Vm,
    ticket: crate::aside::HostTicket,
) -> Result<(), AdapterError> {
    use aside_vm::executor::{Continuation, FaultRetention, HostResponse, NativeInput};
    let args = vm.host_arguments(ticket)?;
    let dimension = |n: Value| {
        n.as_int()
            .filter(|n| (1..=32).contains(n))
            .map(|n| n as u32)
            .ok_or(AdapterError::Input(
                "warp_field requires 1..32 cells per axis",
            ))
    };
    let columns = dimension(args[0])?;
    let rows = dimension(args[1])?;
    let closure = args[2];
    // Only the private result array crosses the callback boundary. The next
    // vertex follows from its length, even when the VM yields mid-callback.
    let points = match ticket.input {
        NativeInput::Entry => vm.heap_mut().alloc_array(&[])?,
        NativeInput::CallbackReturned => {
            let points = vm.host_continuation(ticket)?[0];
            let pair = vm.host_resume_value(ticket)?;
            offset(vm.heap(), pair)?;
            vm.heap_mut().array_push(points, pair)?;
            points
        }
        NativeInput::CallbackFault => {
            let fault = vm.host_callback_fault(ticket)?.unwrap();
            vm.respond(ticket, HostResponse::ForwardFault(fault.id))?;
            return Ok(());
        }
        _ => return Err(AdapterError::Input("warp_field callback interrupted")),
    };
    let next = vm.heap().sequence_len(points)?;
    if next == (columns + 1) * (rows + 1) {
        vm.respond(ticket, HostResponse::Ready(points))?;
    } else {
        let x = f64::from(next % (columns + 1)) / f64::from(columns);
        let y = f64::from(next / (columns + 1)) / f64::from(rows);
        vm.respond(
            ticket,
            HostResponse::CallScript {
                closure,
                arguments: &[Value::float(x), Value::float(y)],
                continuation: Continuation {
                    version: 1,
                    stage: 0,
                    values: &[points],
                    faults: FaultRetention::Preserve,
                },
            },
        )?;
    }
    Ok(())
}

fn channel_position(heap: &Heap, pose: Value, key: Value) -> Result<Option<u32>, AdapterError> {
    let info = heap.info(key)?;
    if info.kind != ObjectKind::String || !(1..=64).contains(&info.len) {
        return Err(AdapterError::Input(
            "warp shape names require 1..64 UTF-8 bytes",
        ));
    }
    let name = text::read_string(heap, key, 64)?;
    let table = heap.table_read(pose)?;
    for index in 0..table.len() {
        let (key, value) = table.entry(index)?;
        if heap
            .info(key)
            .is_ok_and(|info| info.kind == ObjectKind::String)
            && text::matches_string(heap, key, &name, 64)?
        {
            number(value)?;
            return Ok(Some(index));
        }
    }
    Ok(None)
}

pub(super) fn validate_grid(heap: &Heap, value: Value) -> Result<(), HeapError> {
    if value.tag() == ValueTag::Null {
        return Ok(());
    }
    Grid::read(heap, value)
        .and_then(|grid| {
            if let Some(pose) = grid.pose {
                for i in 0..heap.table_len(grid.points)? {
                    let (key, points) = heap.table_entry(grid.points, i)?;
                    channel_position(heap, pose, key)?;
                    grid.visit(heap, points, |_| {})?;
                }
                Ok(())
            } else {
                grid.visit(heap, grid.points, |_| {})
            }
        })
        .map_err(|error| match error {
            AdapterError::Input(msg) => HeapError::PropertyInput(msg),
            AdapterError::Heap(error) => error,
            _ => HeapError::TypeMismatch,
        })
}

pub(super) fn validate_weight(_: &Heap, value: Value) -> Result<(), HeapError> {
    weight(value)
        .map(|_| ())
        .map_err(|_| HeapError::TypeMismatch)
}

fn weight(value: Value) -> Result<f32, AdapterError> {
    let strength = number(value)?;
    if strength.abs() > 1. {
        return Err(AdapterError::Input("warp_weight must be between -1 and 1"));
    }
    Ok(strength as f32)
}

impl Mix {
    fn sample(&self, heap: &Heap, pose: Value) -> Result<[f32; MAX_SHAPES], AdapterError> {
        let table = heap.table_read(pose)?;
        let mut weights = [0.; MAX_SHAPES];
        for (weight, channel) in weights.iter_mut().zip(&self.channels) {
            if let Some(index) = channel.position {
                *weight = number(table.value(index)?)?.clamp(-1., 1.) as f32;
            }
        }
        Ok(weights)
    }

    fn blend(&self, weights: &[f32; MAX_SHAPES], result: &mut Vec<Offset>) {
        if let [first, second] = self.channels.as_slice() {
            // Both channels have the validated grid length. Collect the exact
            // zip directly into the reserved output, clamping only the final sum.
            let blend_axis = |a: f32, b: f32| {
                let mut value = 0.0_f32;
                value += a * weights[0];
                value += b * weights[1];
                value.clamp(-2., 2.)
            };
            result.extend(
                first
                    .offsets
                    .iter()
                    .zip(&second.offsets)
                    .map(|(a, b)| [blend_axis(a[0], b[0]), blend_axis(a[1], b[1])]),
            );
            return;
        }
        result.resize(self.channels[0].offsets.len(), [0.; 2]);
        for (&strength, channel) in weights.iter().zip(&self.channels) {
            if strength == 0. {
                continue;
            }
            for (point, delta) in result.iter_mut().zip(&channel.offsets) {
                point[0] += delta[0] * strength;
                point[1] += delta[1] * strength;
            }
        }
        for [x, y] in result {
            *x = x.clamp(-2., 2.);
            *y = y.clamp(-2., 2.);
        }
    }
}

pub(super) fn project(
    heap: &Heap,
    pool: &BudgetPool,
    value: Value,
    strength: Value,
    ordinary_fit: bool,
    previous: Option<(&ImageWarp, &Stamp)>,
) -> Result<(Option<ImageWarp>, Option<Stamp>), AdapterError> {
    let weight = weight(strength)?;
    if value.tag() == ValueTag::Null {
        return Ok((None, None));
    }
    if !ordinary_fit {
        return Err(AdapterError::Input(FIT_MESSAGE));
    }
    let grid = Grid::read(heap, value)?;
    let descriptor = heap.handle(value)?;
    let previous = previous.filter(|(old, stamp)| {
        stamp.descriptor == descriptor
            && stamp.points == grid.version
            && old.columns == grid.columns
            && old.rows == grid.rows
    });
    let mut stamp = Stamp {
        descriptor,
        points: grid.version,
        mix: None,
        pose_version: 0,
        weights: [0.; MAX_SHAPES],
    };
    let offsets = if let Some(pose) = grid.pose {
        let info = heap.info(pose)?;
        let handle = heap.handle(pose)?;
        let cached = previous.and_then(|(old, stamp)| {
            let mix = stamp.mix.as_ref()?;
            (mix.pose == handle && mix.structure_version == info.structure_version)
                .then_some((old, stamp, mix))
        });
        let mix = match cached {
            Some((_, _, mix)) => mix.clone(),
            None => Rc::new(grid.mix(heap, pose)?),
        };
        stamp.weights = mix.sample(heap, pose)?;
        stamp.pose_version = info.content_version;
        let blended = if let Some((old, prior, _)) = cached
            && prior.weights == stamp.weights
        {
            old.offsets.clone()
        } else {
            grid.project_offsets(heap, pool, Some(&mix), &stamp.weights)?
        };
        stamp.mix = Some(mix);
        blended
    } else if let Some((old, _)) = previous {
        old.offsets.clone()
    } else {
        grid.project_offsets(heap, pool, None, &stamp.weights)?
    };
    let image = ImageWarp {
        columns: grid.columns,
        rows: grid.rows,
        weight,
        offsets,
    };
    Ok((Some(image), Some(stamp)))
}
