//! Immutable author descriptions. Combinators share their child descriptions.
use super::*;
use crate::aside::{NativeBudget, NativeCall, NativeDispatch, native_continuation};
use aside_vm::executor::NativeInput;
pub(in crate::aside) mod motion;

pub(super) const KIND: u32 = 5;
pub(super) const TIMES: u32 = 6;
pub(super) const GOAL_LEN: usize = 3;
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
pub(in crate::aside) enum Kind {
    Tween,
    Sequence,
    Parallel,
    Repeat,
    Delay,
    Clock,
    Keyframes,
    Blend,
    Spring,
}

impl Kind {
    pub(super) fn is_leaf(self) -> bool {
        self.has_tracks() || matches!(self, Self::Delay | Self::Clock)
    }

    pub(super) fn has_tracks(self) -> bool {
        matches!(
            self,
            Self::Tween | Self::Keyframes | Self::Blend | Self::Spring
        )
    }

    pub(super) fn is_driver(self) -> bool {
        matches!(self, Self::Blend | Self::Spring)
    }
}

pub(super) fn kind(heap: &Heap, action: Value) -> Result<Kind, AdapterError> {
    Ok(match payload(heap, action, KIND)?.as_int().unwrap() {
        0 => Kind::Tween,
        1 => Kind::Sequence,
        2 => Kind::Parallel,
        3 => Kind::Repeat,
        4 => Kind::Delay,
        5 => Kind::Clock,
        6 => Kind::Keyframes,
        7 => Kind::Blend,
        8 => Kind::Spring,
        _ => unreachable!("private action schema"),
    })
}

pub(super) fn duration(heap: &Heap, action: Value) -> Result<f64, AdapterError> {
    tagged(heap, action, ACTION)?;
    Ok(payload(heap, action, DURATION)?
        .as_float()
        .unwrap_or(f64::INFINITY))
}

fn description(
    heap: &mut Heap,
    kind: Kind,
    children: Value,
    seconds: f64,
    times: Value,
) -> Result<Value, AdapterError> {
    let fields = heap.alloc_dict()?;
    Ok(heap.alloc_host(
        fields,
        &[
            Value::int(ACTION),
            Value::NULL,
            if seconds.is_infinite() {
                Value::NULL
            } else {
                Value::float(seconds)
            },
            Value::NULL,
            children,
            Value::int(kind as i64),
            times,
        ],
        Some(&READONLY),
    )?)
}

#[derive(Clone, Copy)]
pub(in crate::aside) enum Constructor {
    Delay,
    Tween,
    Repeat,
    Motion(motion::Operation),
}

pub(in crate::aside) fn construct(
    call: NativeCall<'_>,
    stage: &StageBinding,
    constructor: Constructor,
    budget: NativeBudget,
) -> Result<NativeDispatch, AdapterError> {
    let (args, heap) = call.vm.host_arguments_and_heap(call.ticket)?;
    let (value, work) = match constructor {
        Constructor::Motion(operation) => {
            let plan = operation.plan(heap, args)?;
            let work = plan.work;
            if budget.with_minimum(work) < work {
                return Ok(NativeDispatch::need_work(work));
            }
            (plan.build(heap, stage)?, work)
        }
        _ if budget.with_minimum(1) == 0 => return Ok(NativeDispatch::need_work(1)),
        Constructor::Delay => (delay(heap, args[0])?, 1),
        Constructor::Tween => (tween(heap, stage, args)?, 1),
        Constructor::Repeat => (repeat(heap, args[0], args[1])?, 1),
    };
    set_host_type(heap, value, "reel::types::Action")?;
    call.respond(HostResponse::Ready(value))?;
    Ok(NativeDispatch::Ready { work })
}

/// The fresh bound rest array is private to this call. Retain it directly in
/// NativeFrame and then in the immutable description, without a second copy.
pub(in crate::aside) fn compose(
    vm: &mut Vm,
    ticket: HostTicket,
    kind: Kind,
    budget: u32,
) -> Result<u32, AdapterError> {
    let (children, mut index, mut seconds) = match ticket.input {
        NativeInput::Entry => (vm.host_arguments(ticket)?[0], 0, 0.0_f64),
        NativeInput::Continue { .. } => {
            let saved = vm.host_continuation(ticket)?;
            (
                saved[0],
                saved[1].as_int().unwrap() as u32,
                saved[2].as_float().unwrap(),
            )
        }
        _ => return Err(AdapterError::Input("unexpected action continuation")),
    };
    let count = vm.heap().sequence_len(children)?;
    let mut work = 0;
    while index < count && work < budget {
        let child = vm.heap().sequence_get(children, index)?;
        let child_seconds = duration(vm.heap(), child)?;
        let combined = if kind == Kind::Parallel {
            seconds.max(child_seconds)
        } else {
            seconds + child_seconds
        };
        if combined.is_infinite() && seconds.is_finite() && child_seconds.is_finite() {
            return Err(AdapterError::Input("combined action duration overflow"));
        }
        seconds = combined;
        index += 1;
        work += 1;
    }
    if index < count {
        vm.respond(
            ticket,
            HostResponse::Continue(native_continuation(
                0,
                &[
                    children,
                    Value::int(i64::from(index)),
                    Value::float(seconds),
                ],
            )),
        )?;
    } else {
        let value = description(vm.heap_mut(), kind, children, seconds, Value::NULL)?;
        set_host_type(vm.heap_mut(), value, "reel::types::Action")?;
        vm.respond(ticket, HostResponse::Ready(value))?;
    }
    Ok(work)
}

pub(super) fn delay(heap: &mut Heap, seconds: Value) -> Result<Value, AdapterError> {
    let seconds = stage::number(heap, seconds)?;
    if seconds < 0. {
        return Err(AdapterError::Input("delay seconds must be nonnegative"));
    }
    description(heap, Kind::Delay, Value::NULL, seconds, Value::NULL)
}

pub(super) fn clock(heap: &mut Heap, interval: Value) -> Result<Value, AdapterError> {
    let interval = stage::number(heap, interval)?;
    if interval <= 0. {
        return Err(AdapterError::Input("clock interval must be positive"));
    }
    // Clock is an endless leaf; TIMES holds its interval instead of a repeat count.
    description(
        heap,
        Kind::Clock,
        Value::NULL,
        f64::INFINITY,
        Value::float(interval),
    )
}

pub(in crate::aside) fn repeat(
    heap: &mut Heap,
    action: Value,
    times: Value,
) -> Result<Value, AdapterError> {
    let single = duration(heap, action)?;
    let count = if times.tag() == ValueTag::Null {
        None
    } else {
        Some(
            heap.as_int(times)
                .filter(|&value| value >= 0)
                .ok_or(AdapterError::Input(
                    "repeat times must be a nonnegative integer or null",
                ))?,
        )
    };
    let total = match count {
        Some(0) => 0.,
        Some(count) => {
            let total = single * count as f64;
            if total.is_infinite() && single.is_finite() {
                return Err(AdapterError::Input("repeated action duration overflow"));
            }
            total
        }
        None if single == 0. => {
            return Err(AdapterError::Input("continuous repeat must advance time"));
        }
        None => f64::INFINITY,
    };
    let children = heap.alloc_array(&[action])?;
    description(heap, Kind::Repeat, children, total, times)
}
pub(in crate::aside) fn tween(
    heap: &mut Heap,
    stage: &StageBinding,
    args: &[Value],
) -> Result<Value, AdapterError> {
    let target = args[0];
    stage.animation_target(heap, target)?;
    let duration = stage::number(heap, args[1])?;
    if duration < 0. {
        return Err(AdapterError::Input("duration must be nonnegative"));
    }
    let easing = tween_easing(heap, args[2])?;
    let goals = heap.alloc_array(&[])?;
    for ((index, property), &value) in NodeProperty::PROPERTIES
        .iter()
        .enumerate()
        .filter(|(_, p)| p.animatable)
        .zip(&args[3..])
    {
        if value.tag() == ValueTag::Null {
            continue;
        }
        let kind = super::motion::TrackKind::for_property_name(Some(property.name));
        let normalized = kind.normalize(heap, value)?;
        stage::validate_layout_property(heap, index as u32, normalized)?;
        let field = stage.animation_field(heap, target, index)?;
        heap.array_push(goals, Value::int(i64::from(field)))?;
        heap.array_push(goals, Value::NULL)?;
        heap.array_push(goals, normalized)?;
    }
    let common = NodeProperty::PROPERTIES
        .iter()
        .filter(|p| p.animatable)
        .count();
    let mut argument = 3 + common;
    for (kind_name, properties) in stage::animation_prefixes() {
        for (index, property) in properties.iter().enumerate().filter(|(_, p)| p.animatable) {
            let value = args[argument];
            argument += 1;
            if value.tag() == ValueTag::Null {
                continue;
            }
            check_prefix(stage, heap, target, kind_name)?;
            let track_kind = super::motion::TrackKind::for_property_name(Some(property.name));
            let normalized = track_kind.normalize(heap, value)?;
            property.validate(heap, normalized)?;
            heap.array_push(goals, Value::int(index as i64))?;
            heap.array_push(goals, Value::NULL)?;
            heap.array_push(goals, normalized)?;
        }
    }
    let from = *args.last().unwrap();
    if from.tag() != ValueTag::Null {
        let count = heap.dict_len(from)?;
        if count > heap.sequence_len(goals)? / GOAL_LEN as u32 {
            return Err(AdapterError::Input(
                "tween from keys require matching animation endpoints",
            ));
        }
        for i in 0..count {
            let (key, value) = heap.dict_entry(from, i)?;
            let name = super::super::text::read_string(heap, key)?;
            let (index, property) = NodeProperty::PROPERTIES
                .iter()
                .chain(
                    stage::animation_prefixes()
                        .into_iter()
                        .flat_map(|(_, fields)| fields),
                )
                .filter(|p| p.animatable)
                .enumerate()
                .find(|(_, p)| p.name == name)
                .ok_or(AdapterError::Input(
                    "tween from keys require matching animation endpoints",
                ))?;
            if args[3 + index].tag() == ValueTag::Null {
                return Err(AdapterError::Input(
                    "tween from keys require matching animation endpoints",
                ));
            }
            let track_kind = super::motion::TrackKind::for_property_name(Some(property.name));
            let start = track_kind.normalize(heap, value)?;
            property.validate(heap, start)?;
            let goal = args[3..3 + index]
                .iter()
                .filter(|v| v.tag() != ValueTag::Null)
                .count();
            heap.set_field(goals, (goal * GOAL_LEN + 1) as u32, start)?;
        }
    }
    tween_description(heap, target, duration, easing, goals)
}

fn check_prefix(
    stage: &StageBinding,
    heap: &Heap,
    target: Value,
    kind: &str,
) -> Result<(), AdapterError> {
    use reel_ui::stage::NodeKind;
    let id = stage.id(heap, target)?;
    let node = &stage.scene.node(id).unwrap().kind;
    if matches!(
        (kind, node),
        ("camera", NodeKind::Camera(_))
            | ("camera_plane", NodeKind::CameraPlane { .. })
            | ("scroll", NodeKind::Scroll { .. })
            | ("popup", NodeKind::Popup(_))
            | ("flow", NodeKind::Row(_) | NodeKind::Column(_))
            | ("grid", NodeKind::Grid(_))
            | ("particles", NodeKind::Particles(_))
            | ("image", NodeKind::Image { .. })
    ) {
        Ok(())
    } else {
        Err(AdapterError::Input(
            "animation property does not belong to this node kind",
        ))
    }
}

fn tween_easing(heap: &Heap, value: Value) -> Result<Value, AdapterError> {
    if heap
        .info(value)
        .is_ok_and(|info| info.kind == aside_vm::ObjectKind::Host)
    {
        if aside_std::sample_curve(heap, value, 0.)? != 0.
            || aside_std::sample_curve(heap, value, 1.)? != 1.
        {
            return Err(AdapterError::Input(
                "tween curve must sample to 0 at time 0 and 1 at time 1",
            ));
        }
        Ok(value)
    } else {
        Ok(Value::int(super::easing::Easing::read(heap, value)? as i64))
    }
}

pub(in crate::aside) fn scroll_tween(
    heap: &mut Heap,
    target: Value,
    duration: f64,
    easing: Value,
    goals: &[Value],
) -> Result<Value, AdapterError> {
    let easing = tween_easing(heap, easing)?;
    let goals = heap.alloc_array(goals)?;
    tween_description(heap, target, duration, easing, goals)
}

fn tween_description(
    heap: &mut Heap,
    target: Value,
    duration: f64,
    easing: Value,
    goals: Value,
) -> Result<Value, AdapterError> {
    tracked_description(
        heap,
        Kind::Tween,
        target,
        Value::float(duration),
        easing,
        goals,
    )
}

fn tracked_description(
    heap: &mut Heap,
    kind: Kind,
    target: Value,
    duration: Value,
    parameters: Value,
    goals: Value,
) -> Result<Value, AdapterError> {
    let fields = heap.alloc_dict()?;
    Ok(heap.alloc_host(
        fields,
        &[
            Value::int(ACTION),
            target,
            duration,
            parameters,
            goals,
            Value::int(kind as i64),
            Value::NULL,
        ],
        Some(&READONLY),
    )?)
}
