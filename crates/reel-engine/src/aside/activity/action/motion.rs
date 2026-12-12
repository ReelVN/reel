//! Named pose channels and timed keys lower to the ordinary immutable action
//! graph. No script callbacks or dictionary lookups run while a clip plays.
use super::*;
use crate::aside::text;
use aside_vm::ObjectKind;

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
        if !(1..=MAX_CHANNELS).contains(&count) {
            return Err(AdapterError::Input("motion requires 1..16 numeric fields"));
        }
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

    fn segment(
        &self,
        heap: &mut Heap,
        start: &[Value],
        end: &[Value],
        seconds: f64,
        easing: Value,
    ) -> Result<Value, AdapterError> {
        let mut goals = [Value::NULL; MAX_CHANNELS as usize * GOAL_LEN];
        for (i, channel) in self.channels.iter().enumerate() {
            let first = i * GOAL_LEN;
            goals[first..first + GOAL_LEN].copy_from_slice(&[channel.goal, start[i], end[i]]);
        }
        let goals = heap.alloc_array(&goals[..self.channels.len() * GOAL_LEN])?;
        tween_description(heap, self.target, seconds, easing, goals)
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

pub(in crate::aside) fn build(
    heap: &mut Heap,
    stage: &StageBinding,
    args: &[Value],
    timeline: bool,
    read_limit: usize,
) -> Result<(Value, u32), AdapterError> {
    let target = args[0];
    if !timeline {
        let clip = Clip::new(heap, stage, target, args[1], read_limit)?;
        let end = clip.values(heap, args[1], false)?;
        let start = if present(args[4]) {
            clip.values(heap, args[4], true)?
        } else {
            [Value::NULL; MAX_CHANNELS as usize]
        };
        let easing = tween_easing(heap, args[3], read_limit)?;
        let action = clip.segment(heap, &start, &end, stage::nonnegative(args[2])?, easing)?;
        return Ok((action, clip.channels.len() as u32 * 2));
    }

    let keys = args[1];
    let info = heap.info(keys)?;
    if info.kind != ObjectKind::Array || !(2..=MAX_KEYS).contains(&info.len) {
        return Err(AdapterError::Input(
            "keyframes requires an array of 2..64 timed keys",
        ));
    }
    let default = tween_easing(heap, args[2], read_limit)?;
    let first = heap.sequence_get(keys, 0)?;
    let info_first = heap.info(first)?;
    if info_first.kind != ObjectKind::Tuple
        || info_first.len != 2
        || stage::number(heap.sequence_get(first, 0)?)? != 0.
    {
        return Err(AdapterError::Input("keyframes must start with (0, values)"));
    }
    let fields = heap.sequence_get(first, 1)?;
    let clip = Clip::new(heap, stage, target, fields, read_limit)?;
    let work = info.len * clip.channels.len() as u32;
    if work > MAX_VALUES {
        return Err(AdapterError::Input(
            "keyframes accepts at most 256 field values",
        ));
    }
    let mut previous = clip.values(heap, fields, false)?;
    let mut time = 0.;
    let children = heap.alloc_array(&[])?;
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
        let segment = clip.segment(heap, &previous, &values, next - time, easing)?;
        heap.array_push(children, segment)?;
        previous = values;
        time = next;
    }
    let action = description(heap, Kind::Sequence, children, time, Value::NULL)?;
    Ok((action, work))
}
