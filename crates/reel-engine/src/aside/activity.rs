//! The VM owns immutable action descriptions and terminal handles.
//! Live runs, their tracks, and scheduling are native Session state.
pub(super) mod action;

pub(super) fn describe(api: &mut aside_host::source::Api) {
    use aside_compiler::semantic::TypeHint;
    use aside_host::source::{Member, NamedType, named, number};
    let action = named("reel::types::Action");
    let activity = named("reel::types::Activity");
    for symbol in ["tween", "delay", "sequence", "parallel", "repeat"] {
        api.refine(&format!("reel::{symbol}"), action.clone(), &[]);
    }
    api.refine(
        "reel::tween",
        action.clone(),
        &[
            (
                "target",
                TypeHint::Union(vec![
                    named("reel::types::Node"),
                    named("reel::types::Override"),
                ]),
            ),
            ("duration", number()),
        ],
    );
    api.refine("reel::delay", action.clone(), &[("seconds", number())]);
    let motion_target = TypeHint::Union(vec![TypeHint::Dict, named("reel::types::Node")]);
    api.refine(
        "reel::motion",
        action.clone(),
        &[
            ("target", motion_target.clone()),
            ("to", TypeHint::Dict),
            ("duration", number()),
            ("from", aside_host::source::nullable(TypeHint::Dict)),
        ],
    );
    api.refine(
        "reel::keyframes",
        action.clone(),
        &[
            ("target", motion_target.clone()),
            ("frames", TypeHint::Array),
        ],
    );
    api.refine(
        "reel::blend_pose",
        action.clone(),
        &[
            ("target", TypeHint::Dict),
            ("base", TypeHint::Dict),
            ("layer", TypeHint::Dict),
            ("additive", TypeHint::Bool),
        ],
    );
    api.refine(
        "reel::spring",
        action.clone(),
        &[
            ("target", motion_target),
            ("follow", TypeHint::Dict),
            ("frequency", number()),
            ("damping", number()),
        ],
    );
    let launch = [
        ("owner", super::scopes::owner_type()),
        ("paused", TypeHint::Bool),
        ("skip", skip_type()),
    ];
    let mut wait_parameters = vec![("seconds", number())];
    wait_parameters.extend_from_slice(&launch);
    api.refine("reel::wait", activity.clone(), &wait_parameters);
    {
        use aside_host::PropertySchema;
        let fields = super::stage::NodeProperty::PROPERTIES
            .iter()
            .chain(
                super::stage::animation_prefixes()
                    .into_iter()
                    .flat_map(|(_, fields)| fields),
            )
            .filter(|p| p.animatable)
            .map(|p| (p.name, aside_host::source::nullable(p.source_type())))
            .collect::<Vec<_>>();
        api.refine("reel::tween", action.clone(), &fields);
    }
    api.refine(
        "reel::repeat",
        action.clone(),
        &[
            ("action", action.clone()),
            ("times", aside_host::source::nullable(TypeHint::Int)),
        ],
    );
    let mut run_parameters = vec![("action", action.clone())];
    run_parameters.extend(launch);
    api.refine("reel::action::run", activity.clone(), &run_parameters);
    api.refine(
        "reel::clock",
        named("reel::types::Clock"),
        &[
            ("interval", number()),
            ("owner", super::scopes::owner_type()),
        ],
    );
    api.refine(
        "reel::clock::next",
        TypeHint::Int,
        &[("clock", named("reel::types::Clock"))],
    );
    api.types.push(NamedType::new(
        "reel::types::Action",
        "An immutable action description. Sequence, parallel and repeat compose actions; run starts an independent activity.",
        vec![Member::method(
            api.native("reel::action::run").clone().bound("run"),
        )],
    ));
    let mut base = NamedType::new(
        "reel::types::Activity",
        "An awaitable execution of an action. Its controls preserve the activity's identity.",
        Vec::new(),
    );
    base.await_result = Some(TypeHint::String);
    base.await_adapter = Some(api.native("reel::activity::await").clone());
    api.types.push(base.clone());
    api.types.push(
        NamedType::new(
            "reel::types::Clock",
            "A periodic activity with observable accepted ticks and elapsed seconds.",
            vec![
                Member::method(api.native("reel::clock::next").clone().bound("next")),
                Member::field(
                    "reel::types::Clock",
                    "ticks",
                    TypeHint::Int,
                    None,
                    "Complete intervals elapsed while running.",
                    Some(aside_vm::bytecode::Const::Int(0)),
                ),
                Member::field(
                    "reel::types::Clock",
                    "elapsed",
                    TypeHint::Float,
                    None,
                    "Elapsed activity time in seconds.",
                    Some(aside_vm::bytecode::Const::FloatBits(0f64.to_bits())),
                ),
            ],
        )
        .extends(&base),
    );
}

/// Publish the same controls for every producer that implements the activity protocol.
pub(super) fn describe_controls(api: &mut aside_host::source::Api) {
    use aside_host::source::{Member, named};
    for type_name in [
        "Activity",
        "Clock",
        "Playback",
        "AudioPlayback",
        "ParticleActivity",
    ] {
        let owner = format!("reel::types::{type_name}");
        let members = ["pause", "resume", "stop", "finish"]
            .into_iter()
            .filter(|&name| type_name != "AudioPlayback" || name != "stop")
            .map(|name| {
                Member::method(
                    api.native(&format!("reel::activity::{name}"))
                        .clone()
                        .bound(name)
                        .types(named(&owner), &[]),
                )
            })
            .collect::<Vec<_>>();
        api.types
            .iter_mut()
            .find(|ty| ty.name == owner)
            .expect("registered activity producer")
            .members
            .extend(members);
    }
}

pub(super) mod easing;
mod graph;
mod motion;
mod runner;
mod service;
use super::{
    AdapterError, FaultKind, HostTicket, NativeCall, NativeDispatch, observable, set_host_type,
    stage::{self, NodeProperty, StageBinding},
};
use crate::reading::ReadingId;
use aside_host::PropertySchema;
use aside_vm::executor::{Completion, HostResponse, TaskId, Vm, WaitId};
use aside_vm::{Heap, HeapError, PropertyId, RootKind, RootOwner, RootToken, Value, ValueTag};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

const ACTION: i64 = super::host_tag::HostTag::Action as i64;
const ACTIVITY: i64 = super::host_tag::HostTag::Activity as i64;
// Immutable description and stage-node schemas.
const TARGET: u32 = 1;
const DURATION: u32 = 2;
// A tween easing, a packed clip, or a driver's immutable input tuple.
const PARAMETERS: u32 = 3;
const GOALS: u32 = 4;

const CLOCK_TICKS: u32 = 0;
const CLOCK_ELAPSED: u32 = 1;
const CLOCK_FIELDS: [(&str, Value); 2] = [("ticks", Value::int(0)), ("elapsed", Value::float(0.))];
const CLOCK_FIELD_COUNT: u32 = CLOCK_FIELDS.len() as u32;

fn init_clock_fields(heap: &mut Heap, fields: Value) -> Result<(), HeapError> {
    for (index, (name, initial)) in CLOCK_FIELDS.into_iter().enumerate() {
        let key = heap.alloc_string(name)?;
        heap.dict_store(fields, index as u32, key, initial)?;
    }
    Ok(())
}

fn alloc_activity_host(
    heap: &mut Heap,
    fields: Value,
    slots: &[Value],
    clock: bool,
) -> Result<Value, HeapError> {
    let (validator, type_name) = if clock {
        (None, "reel::types::Clock")
    } else {
        (Some(&READONLY), "reel::types::Activity")
    };
    let activity = heap.alloc_host(fields, slots, validator)?;
    set_host_type(heap, activity, type_name)?;
    if clock {
        heap.observe_host_properties(activity, 0, CLOCK_FIELD_COUNT)?;
    }
    Ok(activity)
}

fn clock_ticks(heap: &Heap, clock: Value) -> Result<i64, HeapError> {
    let ticks = heap.host_property(PropertyId {
        host: clock,
        field: CLOCK_TICKS,
    })?;
    heap.as_int(ticks).ok_or(HeapError::TypeMismatch)
}

#[derive(Clone, Copy)]
#[repr(u32)]
enum RootSlot {
    Tag,
    State,
    Description,
    Owner,
    Results,
    Serial,
}

pub(super) fn skip_type() -> aside_compiler::semantic::TypeHint {
    use aside_compiler::semantic::TypeHint;
    TypeHint::Union(vec![
        TypeHint::StringLiteral("keep".into()),
        TypeHint::StringLiteral("finish".into()),
    ])
}

pub(super) fn skip_finishes(heap: &Heap, policy: Value) -> Result<bool, AdapterError> {
    let info = heap.info(policy)?;
    if info.kind == aside_vm::ObjectKind::String {
        match info.len {
            4 => {
                let mut bytes = [0; 4];
                super::text::read_fixed_bytes(heap, policy, &mut bytes)?;
                if &bytes == b"keep" {
                    return Ok(false);
                }
            }
            6 => {
                let mut bytes = [0; 6];
                super::text::read_fixed_bytes(heap, policy, &mut bytes)?;
                if &bytes == b"finish" {
                    return Ok(true);
                }
            }
            _ => {}
        }
    }
    Err(AdapterError::Input("skip requires \"keep\" or \"finish\""))
}
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(i64)]
enum State {
    Running,
    Completed,
    Stopped,
    Cancelled,
    Failed,
}

fn state(heap: &Heap, activity: Value) -> Result<State, AdapterError> {
    Ok(
        match root_get(heap, activity, RootSlot::State)?.as_int().unwrap() {
            0 => State::Running,
            1 => State::Completed,
            2 => State::Stopped,
            3 => State::Cancelled,
            4 => State::Failed,
            _ => unreachable!("private activity schema"),
        },
    )
}
fn terminal(status: State) -> bool {
    status != State::Running
}
fn root_get(heap: &Heap, activity: Value, slot: RootSlot) -> Result<Value, AdapterError> {
    payload(heap, activity, slot as u32)
}
fn root_set(
    heap: &mut Heap,
    activity: Value,
    slot: RootSlot,
    value: Value,
) -> Result<(), AdapterError> {
    Ok(heap.set_host_payload(activity, slot as u32, value)?)
}
fn payload(heap: &Heap, value: Value, slot: u32) -> Result<Value, AdapterError> {
    Ok(heap.host_payload(value, slot)?)
}
fn tagged(heap: &Heap, value: Value, tag: i64) -> Result<(), AdapterError> {
    heap.host_fields(value)?;
    if heap.host_payload(value, 0)?.as_int() != Some(tag) {
        return Err(AdapterError::Input("expected action or activity"));
    }
    Ok(())
}
pub(super) static READONLY: aside_vm::HostPropertyValidator =
    aside_vm::HostPropertyValidator::new(readonly);

pub(super) fn readonly(
    _: &aside_vm::PropertyRead<'_>,
    _: Value,
    _: u32,
    _: Value,
) -> Result<(), HeapError> {
    Err(HeapError::TypeMismatch)
}
fn present(value: Value) -> bool {
    value.tag() != ValueTag::Null
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActivityProgress {
    pub work: u32,
    pub pending: bool,
    pub woke: bool,
}

fn serial(heap: &Heap, activity: Value) -> Result<u64, AdapterError> {
    Ok(heap
        .as_int(root_get(heap, activity, RootSlot::Serial)?)
        .unwrap() as u64)
}

struct Run {
    root: RootToken,
    activity: Value,
    parts: Vec<graph::Part>,
    active: smallvec::SmallVec<[usize; 2]>,
    skip: Option<ReadingId>,
    paused: Option<f64>,
    started: bool,
    forcing: bool,
}

#[derive(Clone, Copy)]
enum Round {
    CheckHosts,
    Reconcile {
        serial: u64,
        index: usize,
        skipping: Option<ReadingId>,
    },
    Events,
    Sample(Option<EventKey>),
}

#[derive(Clone, Copy)]
enum Job {
    Activate,
    Complete,
    Pause,
    Resume(f64),
    Finish,
}

#[derive(Clone, Copy)]
struct Work {
    serial: u64,
    index: usize,
    time: f64,
    job: Job,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Command {
    Pause,
    Resume,
    Stop,
    Finish,
    Await,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum ReplayMode {
    Live,
    Seeking,
    ReplayingPast,
}
#[derive(Clone, Copy)]
pub(super) enum Start {
    Run,
    Wait,
    Clock,
}

#[derive(Clone, Copy)]
pub(super) enum Request {
    Start(Start),
    Control(Command),
}

struct NativeWork {
    task: TaskId,
    root: RootToken,
    phase: NativePhase,
}

enum NativePhase {
    Building(graph::Build),
    Started,
    Control(Command),
}

pub(super) struct Launch {
    pub start: Start,
    pub source: Value,
    pub owner: Value,
    pub paused: Value,
    pub skip: Option<(Value, ReadingId)>,
    pub force_finish: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Timing {
    Timer,
    Clock,
    Animation,
    Loop,
    Driver,
}

// The launch serial and occurrence index uniquely identify a leaf at a
// given time and phase. Its wake policy does not change evaluation order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct EventKey {
    deadline: u64,
    phase: u8,
    serial: u64,
    index: usize,
    timing: Timing,
}

impl EventKey {
    fn time(self) -> f64 {
        f64::from_bits(self.deadline)
    }

    fn needs_wake(self) -> bool {
        !matches!(self.timing, Timing::Loop | Timing::Driver)
    }
}

#[derive(Default)]
pub(super) struct Activities {
    skipping: Option<ReadingId>,
    skip_pending: Option<ReadingId>,
    live: BTreeMap<u64, Run>,
    jobs: VecDeque<Work>,
    events: BTreeSet<EventKey>,
    sampling: usize,
    drivers: usize,
    springs_moving: bool,
    clock_events: usize,
    deadline_cache: std::cell::Cell<Option<(u64, Option<f64>)>>,
    native: Option<NativeWork>,
    terminal_results: Option<RootToken>,
    round: Option<Round>,
    reconciled_hosts: Option<(u64, u64, u64, Option<ReadingId>)>,
    clock_round: bool,
    time: f64,
    observed_time: f64,
    target_time: f64,
    serial: u64,
    waits: Vec<(WaitId, Value, Option<i64>)>,
    waits_dirty: bool,
    checked_wait_revision: u64,
}

pub(super) struct ActivitiesSnapshot {
    skipping: Option<ReadingId>,
    skip_pending: Option<ReadingId>,
    terminal_results: Option<RootToken>,
    time: f64,
    observed_time: f64,
    target_time: f64,
    serial: u64,
    checked_wait_revision: u64,
}

impl Activities {
    pub(super) fn snapshot_if_clean(&self) -> Option<ActivitiesSnapshot> {
        if !self.live.is_empty()
            || !self.jobs.is_empty()
            || !self.events.is_empty()
            || !self.waits.is_empty()
            || self.native.is_some()
            || self.round.is_some()
        {
            return None;
        }
        Some(ActivitiesSnapshot {
            skipping: self.skipping,
            skip_pending: self.skip_pending,
            terminal_results: self.terminal_results,
            time: self.time,
            observed_time: self.observed_time,
            target_time: self.target_time,
            serial: self.serial,
            checked_wait_revision: self.checked_wait_revision,
        })
    }

    pub(super) fn restore_snapshot(snapshot: &ActivitiesSnapshot) -> Self {
        Self {
            skipping: snapshot.skipping,
            skip_pending: snapshot.skip_pending,
            terminal_results: snapshot.terminal_results,
            time: snapshot.time,
            observed_time: snapshot.observed_time,
            target_time: snapshot.target_time,
            serial: snapshot.serial,
            checked_wait_revision: snapshot.checked_wait_revision,
            ..Self::default()
        }
    }

    pub(super) fn time(&self) -> f64 {
        self.time
    }
}
