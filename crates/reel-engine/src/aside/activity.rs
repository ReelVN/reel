//! Reusable descriptions and traced execution graphs share the VM heap.
//! Rust keeps only scheduling indexes and bounded traversal cursors.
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
    let motion_target = TypeHint::Union(vec![TypeHint::Table, named("reel::types::Node")]);
    api.refine(
        "reel::motion",
        action.clone(),
        &[
            ("target", motion_target.clone()),
            ("to", TypeHint::Table),
            ("duration", number()),
            ("from", aside_host::source::nullable(TypeHint::Table)),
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
            ("target", TypeHint::Table),
            ("base", TypeHint::Table),
            ("layer", TypeHint::Table),
            ("additive", TypeHint::Bool),
        ],
    );
    api.refine(
        "reel::spring",
        action.clone(),
        &[
            ("target", motion_target),
            ("follow", TypeHint::Table),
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

aside_host::native_documentation! {
    pub(super) fn documentation {
        /// Describe numeric changes on a stage node. `duration` is nonnegative seconds;
        /// `from` can supply starting values. Omitted properties remain unchanged.
        /// Easing accepts a named curve or `std::math::curve` value. `run` starts the action.
        "reel::tween";
        /// Animate named numeric fields of a model table or animatable node properties.
        /// Only the fields in `to` are claimed. Omitted starts use their values at activation.
        /// Use a pose with at most 64 fields, names of at most 64 bytes and up to 16
        /// endpoints per action. Easing follows tween, including "spring_out" for
        /// damped overshoot and "step_end" for a held value. Keep overshoot within
        /// the target's accepted range. Run with the owning node to retire the motion with it.
        ///
        /// ```aside
        /// fn main() {
        ///     let pose = model({lean: 0.0, breath: 0.0});
        ///     let actor = stack(x: bind(pose.lean));
        ///     stage.replace(actor);
        ///     motion(pose, {lean: 8}, duration: 0.4, easing: "spring_out").run(owner: actor);
        /// }
        /// ```
        "reel::motion";
        /// Create a reusable timeline from (seconds, values) pairs. Start at zero,
        /// use strictly increasing times and include the same numeric fields at every key.
        /// A third tuple element overrides the easing for the segment entering that key.
        /// A clip accepts 2..64 keys and up to 256 field values. Combine independent
        /// tracks with parallel and loop clips with repeat. The starting key is reapplied
        /// on every iteration. The input array may be reused after construction.
        ///
        /// ```aside
        /// fn main() {
        ///     let pose = model({breath: 0.0});
        ///     let body = stack(y: bind(pose.breath));
        ///     stage.replace(body);
        ///     let idle = keyframes(pose, [
        ///         (0, {breath: 0}), (1.8, {breath: -2}), (4, {breath: 0})
        ///     ], easing: "sine_in_out");
        ///     repeat(idle, times: 2).run(owner: body);
        /// }
        /// ```
        "reel::keyframes";
        /// Blend live numeric fields into a separate output model. Each field of
        /// the layer selects a matching field in the base and target models.
        /// Weight is a number or a bound property, clamped to 0..1. Normally the
        /// result moves from base to layer. With additive enabled, add the weighted
        /// layer to the base. Both source actions keep their own time.
        /// Run this continuous action with an owner. Stop it to release its fields.
        ///
        /// ```aside
        /// fn main() {
        ///     let idle = model({turn: 0.1});
        ///     let glance = model({turn: -0.7});
        ///     let pose = model({turn: 0.0, amount: 0.0});
        ///     let actor = stack(rotation: bind(pose.turn));
        ///     stage.replace(actor);
        ///     blend_pose(pose, idle, glance, bind(pose.amount)).run(owner: actor);
        ///     motion(pose, {amount: 1}, duration: 0.25).run(owner: actor);
        /// }
        /// ```
        "reel::blend_pose";
        /// Follow numeric inputs with a damped spring after keyframes and pose
        /// blending. Each named destination starts at its current value at rest.
        /// Supply constants or bind properties. Frequency is in Hz (0.01..60).
        /// Damping is a ratio (0.01..1), where 1 gives critical damping.
        /// Allow room for overshoot. Avoid feedback loops between drivers.
        /// This continuous action sleeps at rest. Use stop or remove its owner.
        ///
        /// ```aside
        /// fn main() {
        ///     let pose = model({turn: 0.0, fringe: 0.0});
        ///     let actor = stack(x: bind(pose.turn)) {
        ///         image("fringe.png", x: bind(pose.fringe));
        ///     };
        ///     stage.replace(actor);
        ///     spring(pose, {fringe: bind(pose.turn)}, frequency: 3, damping: 0.6)
        ///         .run(owner: actor);
        ///     motion(pose, {turn: 6}, duration: 0.2).run(owner: actor);
        /// }
        /// ```
        "reel::spring";
        /// Describe a wait of nonnegative seconds. Compose it with `sequence` or
        /// `parallel`, then start it with `run`.
        "reel::delay";
        /// Start a timed activity. Use `await wait(seconds)` to wait for it.
        /// Owner, paused state, and fast-forward policy behave as in `Action.run`.
        /// Use `delay` when composing an action with `sequence` or `parallel`.
        "reel::wait";
        /// Describe actions played in argument order. The returned description can be
        /// started repeatedly; each run owns its execution state.
        "reel::sequence";
        /// Describe actions played together, completing when all children complete.
        "reel::parallel";
        /// Describe repeated execution of an action. `times: null` repeats indefinitely;
        /// a nonnegative integer count finishes after that many iterations.
        "reel::repeat";
        /// Start an action and return its awaitable activity. `paused` starts with its
        /// clock frozen. Default ownership follows the active scope, then the current
        /// task owner. `skip: "finish"` allows fast-forward in the current reading
        /// context to finish a running, finite activity; `"keep"` preserves its timing.
        /// Await returns Completed or Stopped; retirement cancels the activity.
        "reel::action::run";
        /// Start a periodic activity with observable integer ticks and elapsed seconds.
        /// Publish the latest complete interval when time advances. Pause freezes time;
        /// stop settles the activity. A clock has no finite endpoint for `finish`.
        "reel::clock";
        /// Wait for this clock to advance beyond its current complete interval and
        /// return its total integer ticks. Ordinary calls suspend the current task;
        /// no separate awaitable or condition is allocated per tick. Each consumer
        /// waits independently. Missed intervals are combined in the returned count.
        /// Pause retains the wait; stopping or retiring the clock cancels it.
        "reel::clock::next";
        /// Wait for the activity's terminal result. Multiple consumers share the result;
        /// cancelling a consumer removes its wait without stopping the producer.
        "reel::activity::await";
        /// Pause the activity at its current progress. Its owner and saved state remain
        /// active; `resume` continues from that progress. A pause issued by the current
        /// Root during logical restoration remains effective after resource adoption.
        "reel::activity::pause";
        /// Resume a paused activity from its saved progress. A resume issued by the
        /// current Root during logical restoration remains effective after adoption.
        "reel::activity::resume";
        /// Stop the activity at its current progress and settle its waiters as Stopped.
        "reel::activity::stop";
        /// Apply the finite activity's endpoint and settle it as Completed. Indefinite
        /// clocks, repetitions and continuous emissions have no endpoint.
        "reel::activity::finish";
    }
}
pub(super) mod easing;
mod graph;
pub(in crate::aside) mod resources;
mod runner;
mod service;
use super::{
    AdapterError, FaultKind, HostTicket, NativeCall, NativeDispatch, observable, set_host_type,
    stage::{self, NodeProperty, StageBinding},
};
use crate::reading::ReadingId;
use aside_host::PropertySchema;
use aside_vm::bytecode::NativeId;
use aside_vm::executor::{Completion, HostResponse, TaskId, Vm, WaitId};
use aside_vm::{Heap, HeapError, PropertyId, RootKind, RootOwner, RootToken, Value, ValueTag};
use std::collections::BTreeMap;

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
        heap.table_store(fields, index as u32, key, initial)?;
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
    Ok(ticks.as_int().expect("clock ticks are integers"))
}

#[derive(Clone, Copy)]
#[repr(u32)]
enum RootSlot {
    Tag,
    State,
    Description,
    Owner,
    Graph,
    Next,
    Previous,
    Results,
    Serial,
    PausedAt,
    Forcing,
    SkipReading,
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
    Paused,
    Cleaning,
    Completed,
    Stopped,
    Cancelled,
    Failed,
}

fn state(heap: &Heap, activity: Value) -> Result<State, AdapterError> {
    Ok(
        match root_get(heap, activity, RootSlot::State)?.as_int().unwrap() {
            0 => State::Running,
            1 => State::Paused,
            2 => State::Cleaning,
            3 => State::Completed,
            4 => State::Stopped,
            5 => State::Cancelled,
            6 => State::Failed,
            _ => unreachable!("private activity schema"),
        },
    )
}
fn terminal(status: State) -> bool {
    matches!(
        status,
        State::Completed | State::Stopped | State::Cancelled | State::Failed
    )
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
    aside_vm::HostPropertyValidator::new("reel.activity", 1, readonly);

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

#[derive(Clone, Copy)]
struct Scan {
    activity: Value,
    index: u32,
}
#[derive(Clone, Copy)]
enum Round {
    CheckHosts,
    Reconcile(Option<Scan>, Option<ReadingId>),
    Events,
    Sample(Option<EventKey>),
    SampleDone,
}

struct Cleanup {
    activity: Value,
    index: u32,
    result: State,
    freeze: Option<f64>,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Command {
    Pause,
    Resume,
    Stop,
    Finish,
    Await,
}
struct Control {
    activity: Value,
    command: Command,
    index: u32,
    shift: f64,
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

const MISSING_AWAIT: AdapterError = AdapterError::Input("activity await adapter missing");

pub(super) struct Launch {
    pub await_native: Option<NativeId>,
    pub start: Start,
    pub source: Value,
    pub owner: Value,
    pub paused: Value,
    pub skip: Option<(Value, ReadingId)>,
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
    index: u32,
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
    logical: resources::Restoring,
    skipping: Option<ReadingId>,
    skip_pending: Option<ReadingId>,
    head: Option<RootToken>,
    jobs: Option<RootToken>,
    job_tail: Option<Value>,
    // Every indexed leaf is also traced through the active root's graph.
    events: BTreeMap<EventKey, Value>,
    sampling: usize,
    drivers: usize,
    springs_moving: bool,
    clock_events: usize,
    deadline_cache: std::cell::Cell<Option<(u64, Option<f64>)>>,
    native: Option<NativeWork>,
    cleanup: Option<Cleanup>,
    control: Option<Control>,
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
    #[cfg(test)]
    pub wait_checks: u64,
}

impl Activities {
    pub(super) fn time(&self) -> f64 {
        self.time
    }
}
