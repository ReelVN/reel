//! Action descriptions and occurrence progress in the shared logical graph.
use super::*;
use crate::aside::data::{LogicalReference, TypedDataError};
use aside_vm::{HeapHandle, HeapReservation};
use std::borrow::Cow;
mod descriptions;
mod progress;

// The saved kind determines the layout even when a restored activity has
// only its shell or when the current Root has already changed its state.
#[derive(Clone, Copy)]
pub(in crate::aside) enum ActivityKind {
    Running,
    Clock,
    Terminal,
    ClockTerminal,
}

impl ActivityKind {
    fn clock(self) -> bool {
        matches!(self, Self::Clock | Self::ClockTerminal)
    }

    fn terminal(self) -> bool {
        matches!(self, Self::Terminal | Self::ClockTerminal)
    }

    fn state_fields(self) -> u32 {
        if self.terminal() { 1 } else { 6 }
    }

    fn fields(self) -> u32 {
        self.state_fields() + if self.clock() { CLOCK_FIELD_COUNT } else { 0 }
    }
}

#[derive(Clone, Copy)]
pub(in crate::aside) enum Resource {
    Activity(ActivityKind),
    Action(action::Kind),
    Progress,
}

crate::aside::data::resource_names! {
    Resource {
        Activity(ActivityKind::Running) => "reel.activity.running",
        Activity(ActivityKind::Clock) => "reel.activity.clock",
        Activity(ActivityKind::Terminal) => "reel.activity.terminal",
        Activity(ActivityKind::ClockTerminal) => "reel.activity.clock_terminal",
        Progress => "reel.activity.progress",
        Action(action::Kind::Tween) => "reel.action.tween",
        Action(action::Kind::Sequence) => "reel.action.sequence",
        Action(action::Kind::Parallel) => "reel.action.parallel",
        Action(action::Kind::Repeat) => "reel.action.repeat",
        Action(action::Kind::Delay) => "reel.action.delay",
        Action(action::Kind::Clock) => "reel.action.clock",
        Action(action::Kind::Keyframes) => "reel.action.keyframes",
        Action(action::Kind::Blend) => "reel.action.blend_pose",
        Action(action::Kind::Spring) => "reel.action.spring",
    }
}

impl Resource {
    pub(in crate::aside) fn capture(
        heap: &Heap,
        value: Value,
    ) -> Result<Option<LogicalReference>, TypedDataError> {
        let kind = if progress::source(heap, value) {
            Self::Progress
        } else if is(heap, value, ACTION) {
            Self::Action(action::kind(heap, value)?)
        } else if is(heap, value, ACTIVITY) {
            let clock = heap.dict_len(heap.host_fields(value)?)? == CLOCK_FIELD_COUNT;
            Self::Activity(match (clock, terminal(state(heap, value)?)) {
                (false, false) => ActivityKind::Running,
                (true, false) => ActivityKind::Clock,
                (false, true) => ActivityKind::Terminal,
                (true, true) => ActivityKind::ClockTerminal,
            })
        } else {
            return Ok(None);
        };
        let fields = match kind {
            Self::Progress => progress::count(heap, value)?,
            Self::Action(action) => descriptions::count(heap, value, action)?,
            Self::Activity(activity) => activity.fields(),
        };
        let mut header = LogicalReference::v1(kind.saved_name(), fields);
        if let Self::Activity(activity) = kind
            && !activity.terminal()
        {
            header.payload = root_get(heap, value, RootSlot::Serial)?
                .as_int()
                .unwrap()
                .to_le_bytes()
                .to_vec();
        }
        Ok(Some(header))
    }

    pub(in crate::aside) fn field(
        self,
        source: &stage::resources::SceneCapture<'_>,
        heap: &Heap,
        value: Value,
        index: u32,
    ) -> Result<(Cow<'static, str>, Value), TypedDataError> {
        let kind = match self {
            Self::Progress => {
                return progress::field(source.activities, heap, source.stage, value, index);
            }
            Self::Action(kind) => {
                return descriptions::field(heap, source.stage, kind, value, index);
            }
            Self::Activity(kind) => kind,
        };
        let finished = kind.terminal();
        let clock_index = kind.state_fields();
        Ok(match index {
            0 => ("state".into(), root_get(heap, value, RootSlot::State)?),
            i if kind.clock() && i == clock_index => (
                "ticks".into(),
                heap.host_property(PropertyId {
                    host: value,
                    field: CLOCK_TICKS,
                })?,
            ),
            i if kind.clock() && i == clock_index + 1 => (
                "clock_elapsed".into(),
                heap.host_property(PropertyId {
                    host: value,
                    field: CLOCK_ELAPSED,
                })?,
            ),
            1 if !finished => (
                "description".into(),
                root_get(heap, value, RootSlot::Description)?,
            ),
            2 if !finished => (
                "owner".into(),
                stage::resources::logical_owner(
                    heap,
                    source.stage,
                    root_get(heap, value, RootSlot::Owner)?,
                    source.default_owner,
                )?
                .0,
            ),
            3 if !finished => ("progress".into(), root_get(heap, value, RootSlot::Graph)?),
            4 if !finished => (
                "root_scope".into(),
                Value::bool(
                    stage::resources::logical_owner(
                        heap,
                        source.stage,
                        root_get(heap, value, RootSlot::Owner)?,
                        source.default_owner,
                    )?
                    .1,
                ),
            ),
            5 if !finished => (
                "finish_in_reading".into(),
                Value::bool(
                    root_get(heap, value, RootSlot::SkipReading)?.as_int()
                        == Some(source.reading.0 as i64),
                ),
            ),
            _ => return Err(TypedDataError::Contract("invalid activity resource field")),
        })
    }
}

// Completed activities still need their await adapter. They do not compete
// for launch order with active property writers.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum LaunchOrder {
    Active(u64),
    Terminal,
}

struct Pending {
    handle: HeapHandle,
    saved: State,
    root_scope: bool,
    finish_in_reading: bool,
    progress: Value,
    node: u32,
    track: u32,
    node_started: bool,
    build: Option<graph::Build>,
    admitted: bool,
    adopt_node: u32,
}
#[derive(Default)]
pub(super) struct Restoring {
    entries: BTreeMap<u64, Pending>,
    // Reassign session-local serials in original launch order even when a
    // checkpoint reaches dependent activities through a reversed object graph.
    launch_order: BTreeMap<(LaunchOrder, u64), HeapHandle>,
    adopt_after: Option<u64>,
    charge: Option<HeapReservation>,
    default_owner: Option<Value>,
}
fn is(heap: &Heap, value: Value, tag: i64) -> bool {
    heap.host_payload(value, 0)
        .is_ok_and(|v| v.as_int() == Some(tag))
}
fn is_clock(heap: &Heap, value: Value) -> Result<bool, HeapError> {
    Ok(is(heap, value, ACTIVITY) && heap.dict_len(heap.host_fields(value)?)? == CLOCK_FIELD_COUNT)
}

impl Activities {
    fn charge_restoring(&mut self, heap: &Heap, bytes: u64) -> Result<(), TypedDataError> {
        if self.logical.charge.is_none() {
            self.logical.charge = Some(heap.budget_usage().reserve(0)?);
        }
        let charge = self.logical.charge.as_mut().unwrap();
        charge.resize(
            charge
                .bytes()
                .checked_add(bytes)
                .ok_or(HeapError::AllocationFailure)?,
        )?;
        Ok(())
    }
    /// Keep explicit current-Root control when the frozen resource is adopted.
    pub(super) fn set_restored_control_state(
        &mut self,
        heap: &Heap,
        value: Value,
        state: State,
    ) -> Result<(), AdapterError> {
        if !self.logical.entries.is_empty()
            && let Some(pending) = self.logical.entries.get_mut(&heap.handle(value)?.key)
        {
            pending.saved = state;
        }
        Ok(())
    }
    pub(in crate::aside) fn resource_property_name(
        heap: &Heap,
        property: PropertyId,
    ) -> Result<Option<&'static str>, AdapterError> {
        if is_clock(heap, property.host)? {
            return Ok(CLOCK_FIELDS
                .get(property.field as usize)
                .map(|&(name, _)| name));
        }
        Ok(None)
    }
    pub(in crate::aside) fn resource_property_index(
        heap: &Heap,
        value: Value,
        name: &str,
    ) -> Result<Option<u32>, TypedDataError> {
        if !is_clock(heap, value)? {
            return Ok(None);
        }
        let index = CLOCK_FIELDS
            .iter()
            .position(|&(field, _)| field == name)
            .ok_or(TypedDataError::Contract("unknown activity property"))?;
        Ok(Some(index as u32))
    }

    pub(in crate::aside) fn resource_allocate(
        &mut self,
        heap: &mut Heap,
        resource: Resource,
        header: &LogicalReference,
    ) -> Result<Value, TypedDataError> {
        let kind = match resource {
            Resource::Progress => {
                // The builder's branch stack and writer index are bounded by
                // the saved occurrence and track count.
                self.charge_restoring(heap, 256 + u64::from(header.fields) * 128)?;
                return progress::allocate(heap);
            }
            Resource::Action(kind) => return descriptions::allocate(heap, kind),
            Resource::Activity(kind) => kind,
        };
        if header.fields != kind.fields() {
            return Err(TypedDataError::Contract("invalid saved activity fields"));
        }
        let order = if kind.terminal() {
            if !header.payload.is_empty() {
                return Err(TypedDataError::Contract(
                    "terminal activity has a launch order",
                ));
            }
            LaunchOrder::Terminal
        } else {
            let bytes = header
                .payload
                .as_slice()
                .try_into()
                .map_err(|_| TypedDataError::Contract("invalid saved activity order"))?;
            LaunchOrder::Active(u64::from_le_bytes(bytes))
        };
        let clock = kind.clock();
        let fields = heap.alloc_dict()?;
        if clock {
            init_clock_fields(heap, fields)?;
        }
        let results = Self::alloc_terminal_results(heap)?;
        let mut slots = [Value::NULL; RootSlot::SkipReading as usize + 1];
        slots[RootSlot::Tag as usize] = Value::int(ACTIVITY);
        slots[RootSlot::State as usize] = Value::int(State::Paused as i64);
        slots[RootSlot::Graph as usize] = heap.alloc_array(&[])?;
        slots[RootSlot::Results as usize] = results;
        slots[RootSlot::PausedAt as usize] = Value::float(self.time);
        slots[RootSlot::Forcing as usize] = Value::bool(false);
        let value = alloc_activity_host(heap, fields, &slots, clock)?;
        self.charge_restoring(heap, size_of::<Pending>() as u64 + 512 + 128)?;
        let handle = heap.handle(value)?;
        self.logical
            .launch_order
            .insert((order, handle.key), handle);
        self.logical.entries.insert(
            handle.key,
            Pending {
                handle,
                saved: State::Paused,
                root_scope: false,
                finish_in_reading: false,
                progress: Value::NULL,
                node: 0,
                track: 0,
                node_started: false,
                build: None,
                admitted: false,
                adopt_node: 0,
            },
        );
        Ok(value)
    }
    pub(in crate::aside) fn resource_connect(
        &mut self,
        heap: &mut Heap,
        stage: &StageBinding,
        resource: Resource,
        value: Value,
        name: &str,
        field: Value,
    ) -> Result<(), TypedDataError> {
        match resource {
            Resource::Progress => return progress::connect(heap, value, name, field),
            Resource::Action(kind) => {
                return descriptions::connect(heap, stage, kind, value, name, field);
            }
            Resource::Activity(_) => {}
        }
        let pending = self
            .logical
            .entries
            .get_mut(&heap.handle(value)?.key)
            .ok_or(TypedDataError::Contract("activity shell is missing"))?;
        match name {
            "description" => {
                tagged(heap, field, ACTION)?;
                root_set(heap, value, RootSlot::Description, field)?;
            }
            "owner" => {
                if present(field) {
                    stage.id(heap, field)?;
                }
                root_set(heap, value, RootSlot::Owner, field)?;
            }
            "state" => {
                pending.saved = match field.as_int() {
                    Some(0) => State::Running,
                    Some(1) => State::Paused,
                    Some(3) => State::Completed,
                    Some(4) => State::Stopped,
                    Some(5) => State::Cancelled,
                    Some(6) => State::Failed,
                    _ => {
                        return Err(TypedDataError::Contract(
                            "activity is between committed execution phases",
                        ));
                    }
                }
            }
            "root_scope" => pending.root_scope = field.as_bool().ok_or(HeapError::TypeMismatch)?,
            "finish_in_reading" => {
                pending.finish_in_reading = field.as_bool().ok_or(HeapError::TypeMismatch)?;
            }
            "progress" => {
                heap.sequence_len(field)?;
                pending.progress = field;
            }
            "ticks" => {
                if !field.as_int().is_some_and(|v| v >= 0) {
                    return Err(TypedDataError::Contract("invalid clock ticks"));
                }
                observable::publish(heap, value, CLOCK_TICKS, field)?;
            }
            "clock_elapsed" => {
                stage::nonnegative(field)?;
                observable::publish(heap, value, CLOCK_ELAPSED, field)?;
            }
            _ => return Err(TypedDataError::Contract("unknown activity resource field")),
        }
        Ok(())
    }
    pub(in crate::aside) fn resource_finish(
        &mut self,
        heap: &mut Heap,
        stage: &StageBinding,
        owner: RootOwner,
        resource: Resource,
        value: Value,
        cursor: &mut u32,
    ) -> Result<bool, TypedDataError> {
        match resource {
            Resource::Progress => return Ok(true),
            Resource::Action(kind) => return descriptions::finish(heap, kind, value, cursor),
            Resource::Activity(_) => {}
        }
        let handle = heap.handle(value)?;
        let pending = self
            .logical
            .entries
            .get_mut(&handle.key)
            .ok_or(TypedDataError::Contract("activity shell is missing"))?;
        if terminal(pending.saved) {
            root_set(
                heap,
                value,
                RootSlot::State,
                Value::int(pending.saved as i64),
            )?;
            root_set(heap, value, RootSlot::Graph, Value::NULL)?;
            pending.admitted = true;
            return Ok(true);
        }
        if *cursor == 0 {
            let build = pending
                .build
                .get_or_insert_with(|| graph::Build::new(value));
            let done = build.step(heap, stage, 1)?.0;
            if heap.sequence_len(root_get(heap, value, RootSlot::Graph)?)?
                > heap.sequence_len(pending.progress)?
            {
                return Err(TypedDataError::Contract(
                    "saved progress does not match action occurrence count",
                ));
            }
            if done {
                pending.build = None;
                *cursor = 1;
            }
            return Ok(false);
        }
        if !progress::apply(heap, stage, pending, self.time, value)? {
            return Ok(false);
        }
        if !pending.admitted {
            if self.jobs.is_none() {
                self.jobs = Some(heap.add_root(owner, RootKind::Host, Value::NULL)?);
            }
            if self.head.is_none() {
                self.head = Some(heap.add_root(owner, RootKind::Host, Value::NULL)?);
            }
            let first = self.first(heap)?;
            root_set(heap, value, RootSlot::Next, first)?;
            if present(first) {
                root_set(heap, first, RootSlot::Previous, value)?;
            }
            heap.set_root(self.head.unwrap(), value)?;
            self.reconciled_hosts = None;
            self.logical.entries.get_mut(&handle.key).unwrap().admitted = true;
        }
        Ok(true)
    }
    /// Rebuild launch order before bootstrap and leave unused work for media preparation.
    pub(in crate::aside) fn assign_restored_serials(
        &mut self,
        heap: &mut Heap,
        mut work: u32,
    ) -> Result<u32, AdapterError> {
        while work != 0
            && let Some((&key, &handle)) = self.logical.launch_order.first_key_value()
        {
            if let Ok(value) = heap.import_handle(handle) {
                self.serial = self
                    .serial
                    .checked_add(1)
                    .ok_or(AdapterError::Input("activity identity exhausted"))?;
                root_set(
                    heap,
                    value,
                    RootSlot::Serial,
                    Value::int(self.serial as i64),
                )?;
            }
            self.logical.launch_order.remove(&key);
            work -= 1;
        }
        Ok(work)
    }
    /// Retain the current Root's scope identity until restored activities adopt it.
    pub(in crate::aside) fn set_restored_default_owner(&mut self, owner: Value) {
        self.logical.default_owner = Some(owner);
    }
    /// Rebase one frozen occurrence per unit and reconnect its deadline on adoption.
    pub(in crate::aside) fn adopt_restored_step(
        &mut self,
        heap: &mut Heap,
        reading: ReadingId,
        work: u32,
    ) -> Result<bool, AdapterError> {
        use std::ops::Bound::{Excluded, Unbounded};
        for _ in 0..work {
            let entry = if let Some(after) = self.logical.adopt_after {
                self.logical
                    .entries
                    .range_mut((Excluded(after), Unbounded))
                    .next()
            } else {
                self.logical.entries.iter_mut().next()
            };
            let Some((&handle, pending)) = entry else {
                self.logical = Restoring::default();
                return Ok(true);
            };
            let saved = pending.saved;
            if let Ok(value) = heap.import_handle(pending.handle)
                && !terminal(state(heap, value)?)
            {
                let nodes = root_get(heap, value, RootSlot::Graph)?;
                if pending.adopt_node < heap.sequence_len(nodes)? {
                    let index = pending.adopt_node;
                    pending.adopt_node += 1;
                    let current = heap.sequence_get(nodes, index)?;
                    let start = graph::get(heap, current, graph::Slot::StartedAt)?
                        .as_float()
                        .unwrap();
                    let frozen = root_get(heap, value, RootSlot::PausedAt)?
                        .as_float()
                        .unwrap();
                    graph::set(
                        heap,
                        current,
                        graph::Slot::StartedAt,
                        Value::float(start + self.time - frozen),
                    )?;
                    if saved == State::Running
                        && graph::kind(heap, current)?.is_leaf()
                        && graph::phase(heap, current)? == graph::Phase::Active
                    {
                        self.schedule(heap, current)?;
                    } else if saved == State::Running
                        && index == 0
                        && graph::phase(heap, current)? == graph::Phase::Inactive
                    {
                        self.queue(heap, current, graph::Job::Activate, self.time, false)?;
                    }
                    continue;
                }
                root_set(heap, value, RootSlot::PausedAt, Value::float(self.time))?;
                if pending.root_scope {
                    root_set(
                        heap,
                        value,
                        RootSlot::Owner,
                        self.logical.default_owner.ok_or(AdapterError::Input(
                            "restored Root scope owner is unavailable",
                        ))?,
                    )?;
                }
                if pending.finish_in_reading {
                    root_set(
                        heap,
                        value,
                        RootSlot::SkipReading,
                        Value::int(reading.0 as i64),
                    )?;
                }
                root_set(heap, value, RootSlot::State, Value::int(saved as i64))?;
            }
            self.logical.adopt_after = Some(handle);
        }
        Ok(false)
    }
}
