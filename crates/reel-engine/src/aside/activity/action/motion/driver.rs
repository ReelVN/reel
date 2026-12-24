//! Continuous pose controls use ordinary action claims. The private tuple
//! contains (weight, additive, base0, layer0, ...) or (Hz, damping, input0, ...).
use super::*;
use crate::aside::activity::graph::{Slot, Track, get, set, track};

pub(super) fn blend(
    heap: &mut Heap,
    clip: &Clip,
    base: Value,
    layer: Value,
    weight: Value,
    additive: Value,
) -> Result<Value, AdapterError> {
    let mut inputs = [Value::NULL; 2 + 2 * MAX_CHANNELS as usize];
    inputs[0] = weight;
    inputs[1] = additive;
    for (index, channel) in clip.channels.iter().enumerate() {
        let base_field = model::field(heap, base, &channel.name)?;
        // The layer supplied the channel order. Translate each position to a
        // stable field ID once, including after an earlier field was removed.
        let layer_field = heap.model_field(layer, index as u32)?;
        inputs[2 + 2 * index] = heap.alloc_property_ref(
            PropertyId {
                host: base,
                field: base_field,
            },
            false,
        )?;
        inputs[3 + 2 * index] = heap.alloc_property_ref(
            PropertyId {
                host: layer,
                field: layer_field,
            },
            false,
        )?;
    }
    build(
        heap,
        clip,
        Kind::Blend,
        &inputs[..2 + 2 * clip.channels.len()],
    )
}

pub(super) fn spring(
    heap: &mut Heap,
    clip: &Clip,
    fields: Value,
    frequency: Value,
    damping: Value,
) -> Result<Value, AdapterError> {
    let mut inputs = [Value::NULL; 2 + MAX_CHANNELS as usize];
    inputs[0] = frequency;
    inputs[1] = damping;
    for index in 0..clip.channels.len() {
        inputs[2 + index] = heap.dict_entry(fields, index as u32)?.1;
    }
    build(heap, clip, Kind::Spring, &inputs[..2 + clip.channels.len()])
}

fn build(
    heap: &mut Heap,
    clip: &Clip,
    kind: Kind,
    inputs: &[Value],
) -> Result<Value, AdapterError> {
    let target = clip.target;
    let inputs = heap.alloc_tuple(inputs)?;
    // Drivers have no endpoint. The goal carries the original value for the
    // common claim validation path. A spring starts at rest on each activation.
    let mut values = [Value::NULL; MAX_CHANNELS as usize];
    for (value, channel) in values.iter_mut().zip(&clip.channels) {
        *value = heap.host_property(PropertyId {
            host: target,
            field: channel.field,
        })?;
    }
    let goals = clip.goals(heap, &[Value::NULL; MAX_CHANNELS as usize], &values)?;
    validate(heap, kind, inputs, clip.channels.len() as u32)?;
    let action = tracked_description(heap, kind, target, Value::NULL, inputs, goals)?;
    check_inputs(heap, action, kind)?;
    Ok(action)
}

pub(in crate::aside::activity) fn validate(
    heap: &Heap,
    kind: Kind,
    inputs: Value,
    count: u32,
) -> Result<(), AdapterError> {
    let info = heap.info(inputs)?;
    let blend = kind == Kind::Blend;
    if info.kind != ObjectKind::Tuple
        || check_channels(count).is_err()
        || info.len != 2 + count * if blend { 2 } else { 1 }
    {
        return Err(AdapterError::Input("invalid pose driver inputs"));
    }
    if blend {
        if heap.sequence_get(inputs, 1)?.as_bool().is_none() {
            return Err(AdapterError::Input("blend_pose additive must be a boolean"));
        }
    } else {
        let frequency = stage::number(heap, heap.sequence_get(inputs, 0)?)?;
        let damping = stage::number(heap, heap.sequence_get(inputs, 1)?)?;
        if !(0.01..=60.).contains(&frequency) || !(0.01..=1.).contains(&damping) {
            return Err(AdapterError::Input(
                "spring requires frequency in 0.01..60 Hz and damping in 0.01..1",
            ));
        }
    }
    Ok(())
}

fn source_slots(kind: Kind, len: u32) -> impl Iterator<Item = u32> {
    (kind == Kind::Blend).then_some(0).into_iter().chain(2..len)
}

/// Check aliases at admission, before an existing producer can lose its claim.
pub(in crate::aside::activity) fn check_inputs(
    heap: &Heap,
    action: Value,
    kind: Kind,
) -> Result<(), AdapterError> {
    let target = payload(heap, action, TARGET)?;
    let goals = payload(heap, action, GOALS)?;
    let inputs = payload(heap, action, PARAMETERS)?;
    let mut writers = [None; MAX_CHANNELS as usize];
    let count = heap.sequence_len(goals)? / GOAL_LEN as u32;
    check_channels(count)?;
    for i in 0..count {
        let field = graph::field_id(heap, heap.sequence_get(goals, i * GOAL_LEN as u32)?)?;
        writers[i as usize] = Some(
            heap.property_source(PropertyId {
                host: target,
                field,
            })?
            .0,
        );
    }
    for slot in source_slots(kind, heap.sequence_len(inputs)?) {
        let input = heap.sequence_get(inputs, slot)?;
        stage::number(heap, heap.property_argument(input)?)?;
        if heap.is_property_ref(input) {
            let source = heap.property_source(heap.property_ref(input)?.0)?.0;
            if writers[..count as usize]
                .iter()
                .flatten()
                .any(|writer| writer.host.same_bits(source.host) && writer.field == source.field)
            {
                return Err(AdapterError::Input(
                    "a pose driver cannot follow its own output",
                ));
            }
        }
    }
    Ok(())
}

// Exact damped-oscillator step with a held target. The same coefficients
// serve every channel in the spring, including after a long frame.
struct SpringStep {
    position: f64,
    velocity: f64,
    acceleration: f64,
    momentum: f64,
}

impl SpringStep {
    fn new(frequency: f64, damping: f64, dt: f64) -> Self {
        let omega = std::f64::consts::TAU * frequency;
        let decay = damping * omega;
        let damped = omega * (1. - damping * damping).sqrt();
        let (cosine, sine) = if decay * dt >= 40. {
            (0., 0.)
        } else if damped == 0. {
            let envelope = (-decay * dt).exp();
            (envelope, dt * envelope)
        } else {
            let (sin, cos) = (damped * dt).sin_cos();
            let envelope = (-decay * dt).exp();
            (cos * envelope, sin * envelope / damped)
        };
        Self {
            position: cosine + decay * sine,
            velocity: sine,
            acceleration: -omega * omega * sine,
            momentum: cosine - decay * sine,
        }
    }

    fn advance(&self, position: f64, velocity: f64, goal: f64) -> (f64, f64) {
        let delta = position - goal;
        let distance = self.position * delta + self.velocity * velocity;
        let speed = self.acceleration * delta + self.momentum * velocity;
        if distance.abs() <= 1e-5 && speed.abs() <= 1e-5 {
            (goal, 0.)
        } else {
            (goal + distance, speed)
        }
    }
}

fn read(heap: &Heap, inputs: Value, index: u32) -> Result<f64, AdapterError> {
    stage::number(
        heap,
        heap.property_argument(heap.sequence_get(inputs, index)?)?,
    )
}

pub(in crate::aside::activity) fn sample(
    heap: &mut Heap,
    leaf: Value,
    kind: Kind,
    time: f64,
    earlier_driver: bool,
) -> Result<bool, AdapterError> {
    let action = get(heap, leaf, Slot::Action)?;
    let target = payload(heap, action, TARGET)?;
    let inputs = payload(heap, action, PARAMETERS)?;
    let tracks = get(heap, leaf, Slot::Tracks)?;
    let first = read(heap, inputs, 0)?;
    let weight = first.clamp(0., 1.);
    let additive = kind == Kind::Blend && heap.sequence_get(inputs, 1)?.as_bool() == Some(true);
    let spring = if kind == Kind::Spring {
        let previous = get(heap, leaf, Slot::StartedAt)?.as_float().unwrap();
        let dt = (time - previous).max(0.);
        if dt == 0. {
            None
        } else {
            set(heap, leaf, Slot::StartedAt, Value::float(time))?;
            Some(SpringStep::new(first, read(heap, inputs, 1)?, dt))
        }
    } else {
        None
    };

    let mut moving = false;
    for (channel, i) in (0..heap.sequence_len(tracks)?)
        .step_by(Track::LEN)
        .enumerate()
    {
        let field = track(heap, tracks, i, Track::Field)?.as_int().unwrap() as u32;
        let property = PropertyId {
            host: target,
            field,
        };
        let current = heap.host_property(property)?;
        let next = if kind == Kind::Spring {
            let goal = read(heap, inputs, 2 + channel as u32)?;
            // Continuous actions never interpolate from a fixed starting
            // point. Retain velocity in its saved per-occurrence scalar.
            let velocity = stage::number(heap, track(heap, tracks, i, Track::Start)?)?;
            let Some(step) = &spring else {
                // A script write wakes a settled follower without advancing its clock.
                moving |= stage::number(heap, current)? != goal || velocity != 0.;
                continue;
            };
            let (position, speed) = step.advance(stage::number(heap, current)?, velocity, goal);
            if !speed.is_finite() {
                return Err(AdapterError::Input("spring velocity overflow"));
            }
            if speed != velocity {
                heap.set_field(tracks, i + Track::Start as u32, Value::float(speed))?;
            }
            moving |= position != goal || speed != 0.;
            position
        } else {
            let base = read(heap, inputs, 2 + 2 * channel as u32)?;
            let layer = read(heap, inputs, 3 + 2 * channel as u32)?;
            if additive {
                base + weight * layer
            } else {
                base * (1. - weight) + layer * weight
            }
        };
        if !next.is_finite() {
            return Err(AdapterError::Input("pose driver output overflow"));
        }
        let value = Value::float(next);
        if !value.same_bits(current) {
            heap.write_host_property(property, value, false)?;
            // A driver sampled earlier in this pass may consume this output.
            // Give it one more turn even when a late step landed at rest.
            moving |= earlier_driver;
        }
    }
    Ok(moving)
}
