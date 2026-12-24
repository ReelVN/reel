//! Resolve names once. A clip has a single set of claims, independent of
//! key count, and an immutable row of (time, incoming easing, values...) per key.
use super::*;
use crate::aside::{model, text};
use aside_vm::ObjectKind;

pub(in crate::aside::activity) mod driver;

const MAX_CHANNELS: u32 = 16;
const MAX_VALUES: u32 = 256;
// Every key stores its time and incoming easing before the channel values.
const KEY_HEADER: u32 = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::aside) enum Operation {
    To,
    Keyframes,
    Blend,
    Spring,
}

// Admission inspects only the first row and dict sizes. A budget retry
// keeps the arguments on the ticket and allocates no channel or key storage.
pub(super) struct Plan<'a> {
    operation: Operation,
    args: &'a [Value],
    fields: Value,
    channels: u32,
    rows: u32,
    pub(super) work: u32,
}

fn check_channels(count: u32) -> Result<(), AdapterError> {
    if !(1..=MAX_CHANNELS).contains(&count) {
        return Err(AdapterError::Input("motion requires 1..16 numeric fields"));
    }
    Ok(())
}

fn keyframe_work(channels: u32, keys: u32) -> Result<u32, AdapterError> {
    check_channels(channels)?;
    if keys < 2 {
        return Err(AdapterError::Input(
            "keyframes requires at least two timed keys",
        ));
    }
    if keys > MAX_VALUES / channels {
        return Err(AdapterError::Input(
            "keyframes accepts at most 256 field values",
        ));
    }
    // Each immutable row also has a time and an incoming easing. Including
    // them here bounds single-channel clips to 3 * MAX_VALUES work units.
    Ok(keys * (channels + KEY_HEADER))
}

impl Operation {
    pub(super) fn plan<'a>(self, heap: &Heap, args: &'a [Value]) -> Result<Plan<'a>, AdapterError> {
        let (fields, rows) = match self {
            Self::Keyframes => {
                let keys = heap.info(args[1])?;
                if keys.kind != ObjectKind::Array || keys.len < 2 {
                    return Err(AdapterError::Input(
                        "keyframes requires an array of at least two timed keys",
                    ));
                }
                let first = heap.sequence_get(args[1], 0)?;
                let info = heap.info(first)?;
                if info.kind != ObjectKind::Tuple
                    || info.len != 2
                    || stage::number(heap, heap.sequence_get(first, 0)?)? != 0.
                {
                    return Err(AdapterError::Input("keyframes must start with (0, values)"));
                }
                (heap.sequence_get(first, 1)?, keys.len)
            }
            Self::To => (args[1], 2),
            Self::Blend => (args[2], 3),
            Self::Spring => (args[1], 3),
        };
        let channels = heap.dict_len(fields)?;
        let work = if self == Self::Keyframes {
            keyframe_work(channels, rows)?
        } else {
            check_channels(channels)?;
            channels * rows
        };
        Ok(Plan {
            operation: self,
            args,
            fields,
            channels,
            rows,
            work,
        })
    }
}

impl Plan<'_> {
    pub(super) fn build(
        self,
        heap: &mut Heap,
        stage: &StageBinding,
    ) -> Result<Value, AdapterError> {
        let args = self.args;
        let target = args[0];
        let is_model = model::is_pose(heap, target)?;
        if self.operation == Operation::Blend {
            if !is_model || !model::is_pose(heap, args[1])? || !model::is_pose(heap, self.fields)? {
                return Err(AdapterError::Input("blend_pose requires three models"));
            }
        } else if !is_model {
            stage.id(heap, target)?;
        }
        let mut channels = Vec::new();
        channels
            .try_reserve_exact(self.channels as usize)
            .map_err(|_| AdapterError::Allocation)?;
        for index in 0..self.channels {
            let (key, _) = heap.dict_entry(self.fields, index)?;
            let name = model::pose_name(heap, key)?;
            let field = if is_model {
                let field = model::field(heap, target, &name)?;
                stage::number(
                    heap,
                    heap.host_property(PropertyId {
                        host: target,
                        field,
                    })?,
                )?;
                field
            } else {
                node_field(heap, stage, target, &name)?
            };
            let goal = graph::goal_field(heap, target, field)?;
            channels.push(Channel { name, field, goal });
        }
        let clip = Clip { target, channels };
        match self.operation {
            Operation::To => {
                let end = clip.values(heap, self.fields, false)?;
                let start = if present(args[4]) {
                    clip.values(heap, args[4], true)?
                } else {
                    [Value::NULL; MAX_CHANNELS as usize]
                };
                let easing = tween_easing(heap, args[3])?;
                let goals = clip.goals(heap, &start, &end)?;
                tween_description(
                    heap,
                    target,
                    stage::nonnegative(heap, args[2])?,
                    easing,
                    goals,
                )
            }
            Operation::Keyframes => clip.keyframes(heap, args[1], self.rows, self.fields, args[2]),
            Operation::Blend => driver::blend(heap, &clip, args[1], self.fields, args[3], args[4]),
            Operation::Spring => driver::spring(heap, &clip, self.fields, args[2], args[3]),
        }
    }
}

struct Channel {
    name: model::PoseName,
    field: u32,
    goal: Value,
}

struct Clip {
    target: Value,
    channels: Vec<Channel>,
}

impl Clip {
    fn keyframes(
        &self,
        heap: &mut Heap,
        keys: Value,
        rows: u32,
        first: Value,
        default: Value,
    ) -> Result<Value, AdapterError> {
        let default = tween_easing(heap, default)?;
        let start = self.values(heap, first, false)?;
        let count = self.channels.len();
        let offset = KEY_HEADER as usize;
        let mut row = [Value::NULL; (MAX_CHANNELS + KEY_HEADER) as usize];
        let row = &mut row[..offset + count];
        row[0] = Value::float(0.);
        row[1] = Value::int(0);
        row[offset..].copy_from_slice(&start[..count]);
        let initial = heap.alloc_tuple(row)?;
        // Keep the growing sequence in the charged heap. Sealing preserves its
        // edges and avoids a second host-side copy of every key.
        let frames = heap.alloc_array(&[initial])?;
        let mut time = 0.;
        for i in 1..rows {
            let key = heap.sequence_get(keys, i)?;
            let shape = heap.info(key)?;
            if shape.kind != ObjectKind::Tuple || !(2..=3).contains(&shape.len) {
                return Err(AdapterError::Input("expected (seconds, values[, easing])"));
            }
            let next = stage::number(heap, heap.sequence_get(key, 0)?)?;
            if next <= time {
                return Err(AdapterError::Input("keyframe times must strictly increase"));
            }
            let easing = if shape.len == 3 {
                tween_easing(heap, heap.sequence_get(key, 2)?)?
            } else {
                default
            };
            let values = self.values(heap, heap.sequence_get(key, 1)?, false)?;
            row[0] = Value::float(next);
            row[1] = easing;
            row[offset..].copy_from_slice(&values[..count]);
            let entry = heap.alloc_tuple(row)?;
            heap.array_push(frames, entry)?;
            time = next;
        }
        heap.seal_tuple(frames)?;
        let goals = self.goals(heap, &start, &row[offset..])?;
        tracked_description(
            heap,
            Kind::Keyframes,
            self.target,
            Value::float(time),
            frames,
            goals,
        )
    }

    fn values(
        &self,
        heap: &mut Heap,
        fields: Value,
        partial: bool,
    ) -> Result<[Value; MAX_CHANNELS as usize], AdapterError> {
        let mut values = [Value::NULL; MAX_CHANNELS as usize];
        let len = heap.dict_len(fields)? as usize;
        if len > self.channels.len() || (!partial && len != self.channels.len()) {
            return Err(AdapterError::Input(
                "motion keys must match the animated fields",
            ));
        }
        for i in 0..len {
            let (key, value) = heap.dict_entry(fields, i as u32)?;
            // Keys normally retain the channel order chosen by the first row.
            let expected = &self.channels[i].name;
            let slot = if text::matches_string(heap, key, expected)? {
                i
            } else {
                let name = model::pose_name(heap, key)?;
                self.channels
                    .iter()
                    .position(|channel| channel.name == name)
                    .ok_or(AdapterError::Input("motion key contains an unknown field"))?
            };
            let property = PropertyId {
                host: self.target,
                field: self.channels[slot].field,
            };
            let number = Value::float(stage::number(heap, value)?);
            heap.validate_property_write(property, number)?;
            values[slot] = number;
        }
        Ok(values)
    }

    fn goals(
        &self,
        heap: &mut Heap,
        start: &[Value],
        end: &[Value],
    ) -> Result<Value, AdapterError> {
        let mut goals = [Value::NULL; MAX_CHANNELS as usize * GOAL_LEN];
        for (i, channel) in self.channels.iter().enumerate() {
            let first = i * GOAL_LEN;
            goals[first..first + GOAL_LEN].copy_from_slice(&[channel.goal, start[i], end[i]]);
        }
        Ok(heap.alloc_array(&goals[..self.channels.len() * GOAL_LEN])?)
    }
}

fn node_field(
    heap: &Heap,
    stage: &StageBinding,
    target: Value,
    name: &str,
) -> Result<u32, AdapterError> {
    if let Some(index) = NodeProperty::PROPERTIES
        .iter()
        .position(|p| p.animatable && p.name == name)
    {
        return stage.animation_field(heap, target, index);
    }
    for (kind, fields) in stage::animation_prefixes() {
        if let Some(index) = fields.iter().position(|p| p.animatable && p.name == name) {
            check_prefix(stage, heap, target, kind)?;
            return Ok(index as u32);
        }
    }
    Err(AdapterError::Input(
        "motion requires an animatable node property",
    ))
}

pub(in crate::aside::activity) struct Interval {
    start: Value,
    end: Value,
    pub(in crate::aside::activity) fraction: f64,
    pub(in crate::aside::activity) easing: Value,
}

impl Interval {
    pub(in crate::aside::activity) fn endpoints(
        &self,
        heap: &Heap,
        channel: u32,
    ) -> Result<(f64, f64), AdapterError> {
        let index = KEY_HEADER + channel;
        Ok((
            stage::number(heap, heap.sequence_get(self.start, index)?)?,
            stage::number(heap, heap.sequence_get(self.end, index)?)?,
        ))
    }
}

fn key_time(heap: &Heap, row: Value) -> Result<f64, AdapterError> {
    stage::number(heap, heap.sequence_get(row, 0)?)
}

/// The search also handles a late sample that skips multiple segment boundaries.
pub(in crate::aside::activity) fn interval(
    heap: &Heap,
    frames: Value,
    elapsed: f64,
) -> Result<Interval, AdapterError> {
    let mut first = 0;
    let mut last = heap.sequence_len(frames)? - 1;
    while last - first > 1 {
        let middle = (first + last) / 2;
        if key_time(heap, heap.sequence_get(frames, middle)?)? <= elapsed {
            first = middle;
        } else {
            last = middle;
        }
    }
    let start = heap.sequence_get(frames, first)?;
    let end = heap.sequence_get(frames, last)?;
    let t0 = key_time(heap, start)?;
    let t1 = key_time(heap, end)?;
    Ok(Interval {
        start,
        end,
        fraction: ((elapsed - t0) / (t1 - t0)).clamp(0., 1.),
        easing: heap.sequence_get(end, 1)?,
    })
}

/// Restore one immutable row per resource step. The prior row has already
/// passed validation and supplies the lower time bound without extra state.
pub(in crate::aside::activity) fn validate_key_step(
    heap: &Heap,
    action: Value,
    cursor: &mut u32,
) -> Result<bool, AdapterError> {
    let invalid = AdapterError::Input("invalid saved keyframe data");
    let frames = payload(heap, action, PARAMETERS)?;
    let keys = heap.info(frames)?;
    let channels = heap.sequence_len(payload(heap, action, GOALS)?)? / GOAL_LEN as u32;
    if *cursor == 0
        && (keys.kind != ObjectKind::Tuple || keyframe_work(channels, keys.len).is_err())
    {
        return Err(invalid);
    }
    let row = heap.sequence_get(frames, *cursor)?;
    let info = heap.info(row)?;
    if info.kind != ObjectKind::Tuple || info.len != channels + KEY_HEADER {
        return Err(invalid);
    }
    let time = key_time(heap, row)?;
    if *cursor == 0 {
        if time != 0. {
            return Err(invalid);
        }
    } else {
        let previous = heap.sequence_get(frames, *cursor - 1)?;
        if time <= key_time(heap, previous)? {
            return Err(invalid);
        }
    }
    let easing = heap.sequence_get(row, 1)?;
    if !easing
        .as_int()
        .is_some_and(super::super::easing::Easing::valid_code)
        && aside_std::curve_key_count(heap, easing).is_err()
    {
        return Err(invalid);
    }
    for field in KEY_HEADER..info.len {
        stage::number(heap, heap.sequence_get(row, field)?)?;
    }
    let last = *cursor + 1 == keys.len;
    if last && time != stage::nonnegative(heap, payload(heap, action, DURATION)?)? {
        return Err(invalid);
    }
    *cursor += 1;
    Ok(last)
}
