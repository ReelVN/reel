//! Resolve names once. A clip has a single set of claims, independent of
//! key count, and an immutable row of (time, incoming easing, values...) per key.
use super::*;
use crate::aside::text;
use aside_vm::ObjectKind;

pub(in crate::aside::activity) mod driver;

const MAX_CHANNELS: u32 = 16;
const MAX_KEYS: u32 = 64;
const MAX_VALUES: u32 = 256;

struct Channel {
    name: String,
    field: u32,
    goal: Value,
}

struct Clip {
    target: Value,
    channels: Vec<Channel>,
    read_limit: usize,
}

impl Clip {
    fn new(
        heap: &mut Heap,
        stage: &StageBinding,
        target: Value,
        fields: Value,
        read_limit: usize,
    ) -> Result<Self, AdapterError> {
        let is_model = heap.is_model_table(target)?;
        if is_model {
            if heap.table_len(target)? > 64 {
                return Err(AdapterError::Input(
                    "motion model accepts at most 64 fields",
                ));
            }
        } else {
            stage.id(heap, target)?;
        }
        let count = heap.table_len(fields)?;
        let mut channels = Vec::with_capacity(count as usize);
        for index in 0..count {
            let (key, _) = heap.table_entry(fields, index)?;
            let info = heap.info(key)?;
            if info.kind != ObjectKind::String || !(1..=64).contains(&info.len) {
                return Err(AdapterError::Input(
                    "motion field names require 1..64 UTF-8 bytes",
                ));
            }
            let name = text::read_string(heap, key, read_limit)?;
            let field = if is_model {
                let field = stage.resource_property_index(heap, target, &name)?;
                stage::number(heap.host_property(PropertyId {
                    host: target,
                    field,
                })?)?;
                field
            } else {
                node_field(heap, stage, target, &name)?
            };
            let goal = graph::goal_field(heap, target, field)?;
            channels.push(Channel { name, field, goal });
        }
        Ok(Self {
            target,
            channels,
            read_limit,
        })
    }

    fn values(
        &self,
        heap: &mut Heap,
        fields: Value,
        partial: bool,
    ) -> Result<[Value; MAX_CHANNELS as usize], AdapterError> {
        let mut values = [Value::NULL; MAX_CHANNELS as usize];
        let len = heap.table_len(fields)? as usize;
        if len > self.channels.len() || (!partial && len != self.channels.len()) {
            return Err(AdapterError::Input(
                "motion keys must match the animated fields",
            ));
        }
        for i in 0..len {
            let (key, value) = heap.table_entry(fields, i as u32)?;
            // The typical case has every table in the same order.
            let mut slot = i;
            if !text::matches_string(heap, key, &self.channels[i].name, self.read_limit)? {
                slot = 0;
                while slot < self.channels.len()
                    && !text::matches_string(heap, key, &self.channels[slot].name, self.read_limit)?
                {
                    slot += 1;
                }
                if slot == self.channels.len() {
                    return Err(AdapterError::Input("motion key contains an unknown field"));
                }
            }
            let property = PropertyId {
                host: self.target,
                field: self.channels[slot].field,
            };
            let number = Value::float(stage::number(value)?);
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

pub(in crate::aside) fn required_work(
    heap: &Heap,
    symbol: &str,
    args: &[Value],
) -> Result<u32, AdapterError> {
    let (fields, rows) = match symbol {
        "reel::keyframes" => {
            let keys = heap.info(args[1])?;
            if keys.kind != ObjectKind::Array || !(2..=MAX_KEYS).contains(&keys.len) {
                return Err(AdapterError::Input(
                    "keyframes requires an array of 2..64 timed keys",
                ));
            }
            let first = heap.sequence_get(args[1], 0)?;
            let info = heap.info(first)?;
            if info.kind != ObjectKind::Tuple
                || info.len != 2
                || stage::number(heap.sequence_get(first, 0)?)? != 0.
            {
                return Err(AdapterError::Input("keyframes must start with (0, values)"));
            }
            (heap.sequence_get(first, 1)?, keys.len)
        }
        "reel::blend_pose" => (args[2], 3),
        "reel::spring" => (args[1], 3),
        _ => (args[1], 2),
    };
    let count = heap.table_len(fields)?;
    if !(1..=MAX_CHANNELS).contains(&count) {
        return Err(AdapterError::Input("motion requires 1..16 numeric fields"));
    }
    if rows * count > MAX_VALUES {
        return Err(AdapterError::Input(
            "keyframes accepts at most 256 field values",
        ));
    }
    Ok(count * rows)
}

pub(in crate::aside) fn build(
    heap: &mut Heap,
    stage: &StageBinding,
    args: &[Value],
    symbol: &str,
    read_limit: usize,
) -> Result<Value, AdapterError> {
    let target = args[0];
    if symbol == "reel::blend_pose" || symbol == "reel::spring" {
        return driver::build(heap, stage, args, symbol, read_limit);
    }
    if symbol == "reel::motion" {
        let clip = Clip::new(heap, stage, target, args[1], read_limit)?;
        let end = clip.values(heap, args[1], false)?;
        let start = if present(args[4]) {
            clip.values(heap, args[4], true)?
        } else {
            [Value::NULL; MAX_CHANNELS as usize]
        };
        let easing = tween_easing(heap, args[3], read_limit)?;
        let goals = clip.goals(heap, &start, &end)?;
        return tween_description(heap, target, stage::nonnegative(args[2])?, easing, goals);
    }

    let keys = args[1];
    let info = heap.info(keys)?;
    let default = tween_easing(heap, args[2], read_limit)?;
    let first = heap.sequence_get(keys, 0)?;
    let fields = heap.sequence_get(first, 1)?;
    let clip = Clip::new(heap, stage, target, fields, read_limit)?;
    let start = clip.values(heap, fields, false)?;
    let count = clip.channels.len();
    let mut row = [Value::NULL; MAX_CHANNELS as usize + 2];
    row[0] = Value::float(0.);
    row[1] = Value::int(0);
    row[2..2 + count].copy_from_slice(&start[..count]);
    let mut rows = Vec::with_capacity(info.len as usize);
    rows.push(heap.alloc_tuple(&row[..2 + count])?);
    let mut time = 0.;
    for i in 1..info.len {
        let key = heap.sequence_get(keys, i)?;
        let shape = heap.info(key)?;
        if shape.kind != ObjectKind::Tuple || !(2..=3).contains(&shape.len) {
            return Err(AdapterError::Input("expected (seconds, values[, easing])"));
        }
        let next = stage::number(heap.sequence_get(key, 0)?)?;
        if next <= time {
            return Err(AdapterError::Input("keyframe times must strictly increase"));
        }
        let easing = if shape.len == 3 {
            tween_easing(heap, heap.sequence_get(key, 2)?, read_limit)?
        } else {
            default
        };
        let values = clip.values(heap, heap.sequence_get(key, 1)?, false)?;
        row[0] = Value::float(next);
        row[1] = easing;
        row[2..2 + count].copy_from_slice(&values[..count]);
        rows.push(heap.alloc_tuple(&row[..2 + count])?);
        time = next;
    }
    let frames = heap.alloc_tuple(&rows)?;
    let goals = clip.goals(heap, &start, &row[2..])?;
    let action = tracked_description(
        heap,
        Kind::Keyframes,
        target,
        Value::float(time),
        frames,
        goals,
    )?;
    Ok(action)
}

/// The search also handles a late sample that skips multiple segment boundaries.
pub(in crate::aside::activity) fn interval(
    heap: &Heap,
    frames: Value,
    elapsed: f64,
) -> Result<(Value, Value, f64), AdapterError> {
    let mut first = 0;
    let mut last = heap.sequence_len(frames)? - 1;
    let row_time = |row| stage::number(heap.sequence_get(row, 0)?);
    while last - first > 1 {
        let middle = (first + last) / 2;
        if row_time(heap.sequence_get(frames, middle)?)? <= elapsed {
            first = middle;
        } else {
            last = middle;
        }
    }
    let a = heap.sequence_get(frames, first)?;
    let b = heap.sequence_get(frames, last)?;
    let t0 = row_time(a)?;
    let fraction = ((elapsed - t0) / (row_time(b)? - t0)).clamp(0., 1.);
    Ok((a, b, fraction))
}

pub(in crate::aside::activity) fn validate_frames(
    heap: &Heap,
    frames: Value,
    channels: u32,
    duration: f64,
) -> Result<(), AdapterError> {
    let invalid = AdapterError::Input("invalid saved keyframe data");
    let info = heap.info(frames)?;
    if info.kind != ObjectKind::Tuple
        || !(2..=MAX_KEYS).contains(&info.len)
        || !(1..=MAX_CHANNELS).contains(&channels)
        || info.len * channels > MAX_VALUES
    {
        return Err(invalid);
    }
    let mut previous = 0.;
    for index in 0..info.len {
        let row = heap.sequence_get(frames, index)?;
        let info = heap.info(row)?;
        if info.kind != ObjectKind::Tuple || info.len != channels + 2 {
            return Err(invalid);
        }
        let time = stage::number(heap.sequence_get(row, 0)?)?;
        let easing = heap.sequence_get(row, 1)?;
        if (index == 0 && time != 0.)
            || (index != 0 && time <= previous)
            || !(easing
                .as_int()
                .is_some_and(super::super::easing::Easing::valid_code)
                || aside_std::curve_key_count(heap, easing).is_ok())
        {
            return Err(invalid);
        }
        for field in 2..info.len {
            stage::number(heap.sequence_get(row, field)?)?;
        }
        previous = time;
    }
    if previous != duration {
        return Err(invalid);
    }
    Ok(())
}
