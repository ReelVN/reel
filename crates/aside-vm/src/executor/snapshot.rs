use super::*;
use crate::heap::snapshot as graph;
use crate::snapshot::{
    Record, RecordKind, SnapshotBudget, SnapshotError, SnapshotMap, SnapshotProgress,
    SnapshotRegistry, VmSnapshot,
};
use serde::{Deserialize, Serialize};
mod object_order;

impl Serialize for TaskId {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.serial.serialize(s)
    }
}
impl<'de> Deserialize<'de> for TaskId {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Self {
            heap: HeapId(0),
            epoch: SessionEpoch(0),
            serial: u64::deserialize(d)?,
        })
    }
}
macro_rules! scoped_serial {
    ($ty:ty) => {
        impl Serialize for $ty {
            fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                (self.task, self.serial).serialize(s)
            }
        }
        impl<'de> Deserialize<'de> for $ty {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                let (task, serial) = Deserialize::deserialize(d)?;
                Ok(Self {
                    task,
                    serial,
                    heap: HeapId(0),
                    epoch: SessionEpoch(0),
                })
            }
        }
    };
}
scoped_serial!(WaitId);
scoped_serial!(DeliveryId);
impl SnapshotMap {
    pub(crate) fn rebase_task(&self, task: TaskId) -> Result<TaskId, SnapshotError> {
        self.check(task.heap, Some(task.epoch))?;
        Ok(TaskId {
            heap: self.heap,
            epoch: self.epoch,
            serial: task.serial,
        })
    }
    pub(crate) fn rebase_wait(&self, wait: WaitId) -> Result<WaitId, SnapshotError> {
        self.check(wait.heap, Some(wait.epoch))?;
        Ok(WaitId {
            heap: self.heap,
            epoch: self.epoch,
            task: self.task(wait.task)?,
            serial: wait.serial,
        })
    }
    pub fn delivery(&self, delivery: DeliveryId) -> Result<DeliveryId, SnapshotError> {
        self.check(delivery.heap, Some(delivery.epoch))?;
        Ok(DeliveryId {
            heap: self.heap,
            epoch: self.epoch,
            task: self.task(delivery.task)?,
            serial: delivery.serial,
        })
    }
    pub fn ticket(&self, mut ticket: HostTicket) -> Result<HostTicket, SnapshotError> {
        self.check(ticket.heap, Some(ticket.epoch))?;
        ticket.task = self.task(ticket.task)?;
        ticket.heap = self.heap;
        ticket.epoch = self.epoch;
        Ok(ticket)
    }
}

#[derive(Serialize, Deserialize)]
struct Header {
    host_types: [u8; 32],
    active_slot: usize,
    tasks: usize,
    globals: RootRangeToken,
    constants: RootRangeToken,
    next_id: u64,
    native_entries: u64,
    native_resumes: u64,
    slices: u64,
    last_usage: SliceUsage,
    reactive_capture: Option<Value>,
    reactive_evaluation: u64,
}
#[derive(Serialize, Deserialize)]
struct SavedTask {
    frames: usize,
    unwinds: usize,
    caught: usize,
    equality_cursors: usize,
    equality_roots: RootRangeToken,
    delivery: RootRangeToken,
    identity: Option<TaskIdentity>,
    terminal: Option<Terminal>,
    cancellation: Cancellation,
    fault_build: Option<FaultBuild>,
    blocked: Option<ResourceBlocked>,
    abort_equality: bool,
    model_copy: bool,
}

impl SavedTask {
    fn capture(task: &TaskState) -> Self {
        Self {
            frames: task.frames.data.len(),
            unwinds: task.unwinds.data.len(),
            caught: task.caught.data.len(),
            equality_cursors: task.equality_cursors.data.len(),
            equality_roots: task.equality_roots,
            delivery: task.delivery,
            identity: task.identity,
            terminal: task.terminal,
            cancellation: task.cancellation,
            fault_build: task.fault_build,
            blocked: task.blocked,
            abort_equality: task.abort_equality,
            model_copy: task.model_copy.is_some(),
        }
    }

    fn validate(&self, vm: &Vm) -> Result<(), SnapshotError> {
        let limits = vm.limits;
        if self.frames > limits.max_frames as usize
            || self.unwinds > limits.max_unwinds as usize
            || self.caught > limits.max_unwinds as usize
            || self.equality_cursors > limits.max_unwinds as usize
        {
            return Err(SnapshotError::Limit);
        }
        let executing = self.unwinds != 0
            || self.caught != 0
            || self.equality_cursors != 0
            || self.fault_build.is_some()
            || self.blocked.is_some()
            || self.abort_equality
            || self.model_copy;
        if self.frames == 0 && executing {
            return Err(SnapshotError::Invalid(
                "execution state without frames".into(),
            ));
        }
        let Some(identity) = self.identity else {
            if self.frames != 0
                || self.terminal.is_some()
                || !matches!(self.cancellation, Cancellation::None)
            {
                return Err(SnapshotError::Invalid(
                    "occupied task without identity".into(),
                ));
            }
            return Ok(());
        };
        if identity.id.serial == 0
            || identity.id.serial >= vm.next_id
            || identity.owner == RootOwner(u64::MAX)
        {
            return Err(SnapshotError::Invalid("task identity".into()));
        }
        if let Some(terminal) = self.terminal {
            if self.frames != 0
                || !matches!(self.cancellation, Cancellation::None)
                || terminal.id.task != identity.id
            {
                return Err(SnapshotError::Invalid("terminal task".into()));
            }
        } else if self.frames == 0
            && !matches!(self.cancellation, Cancellation::Retire(Retirement::Task))
        {
            // A deadline can interrupt whole-task cleanup after its last pop.
            return Err(SnapshotError::Invalid("missing task frame".into()));
        }
        if self
            .blocked
            .is_some_and(|blocked| blocked.task != identity.id)
            || (matches!(self.cancellation, Cancellation::Retire(_))
                && (self.fault_build.is_some() || self.blocked.is_some() || self.abort_equality))
        {
            return Err(SnapshotError::Invalid("task control state".into()));
        }
        Ok(())
    }

    fn restore(mut self, vm: &mut Vm, map: &SnapshotMap) -> Result<Option<TaskId>, SnapshotError> {
        self.validate(vm)?;
        let equality_roots = map.range(self.equality_roots)?;
        let delivery = map.range(self.delivery)?;
        let work = vm.heap.range_descriptor(equality_roots)?;
        let result = vm.heap.range_descriptor(delivery)?;
        if work.owner != RootOwner(u64::MAX)
            || work.kind != RootKind::Work
            || work.len < self.equality_cursors as u32 * 2
            || result.owner != RootOwner(u64::MAX)
            || result.kind != RootKind::Delivery
            || result.len != 2
        {
            return Err(SnapshotError::Invalid("task root windows".into()));
        }
        if work.len < vm.limits.max_unwinds * 2 {
            vm.slots
                .grow(&mut vm.heap, equality_roots, vm.limits.max_unwinds * 2)?;
        }
        if let Some(identity) = &mut self.identity {
            identity.id = map.task(identity.id)?;
        }
        if let Some(terminal) = &mut self.terminal {
            terminal.id = map.delivery(terminal.id)?;
            rebase_fault_option(&mut terminal.fault, map)?;
        }
        if let Some(build) = &mut self.fault_build {
            rebase_fault(&mut build.seed, map)?;
            rebase_id(&mut build.implicit, map)?;
        }
        if let Some(blocked) = &mut self.blocked {
            blocked.task = map.task(blocked.task)?;
        }

        // The selected task reuses the stacks charged during VM admission.
        // Every other slot acquires capacity once, including idle slots.
        let selected = vm.tasks.data.len() == vm.active_slot;
        vm.tasks.data.push(None);
        let task = if selected {
            vm.active.equality_roots = equality_roots;
            vm.active.delivery = delivery;
            &mut vm.active
        } else {
            let task = TaskState::allocate(&vm.heap.budget_usage(), vm.limits, || {
                Ok((equality_roots, delivery))
            })?;
            vm.tasks.data.last_mut().unwrap().insert(task)
        };
        task.identity = self.identity;
        task.terminal = self.terminal;
        task.cancellation = self.cancellation;
        task.fault_build = self.fault_build;
        task.blocked = self.blocked;
        task.abort_equality = self.abort_equality;
        Ok(self.identity.map(|task| task.id))
    }
}

/// Exclusive read borrow enforces the capture barrier without runtime write checks.
pub struct VmCapture<'a> {
    vm: &'a Vm,
    registry: &'a SnapshotRegistry,
    image: VmSnapshot,
    graph: graph::GraphCapture,
    header: bool,
    task: usize,
    part: u8,
    item: usize,
    complete: bool,
}
impl Vm {
    pub fn snapshot_begin<'a>(
        &'a self,
        registry: &'a SnapshotRegistry,
    ) -> Result<VmCapture<'a>, SnapshotError> {
        Ok(VmCapture {
            vm: self,
            registry,
            graph: graph::GraphCapture::new(&self.heap)?,
            image: VmSnapshot::new(&self.heap, self.program.snapshot_identity(), &self.limits),
            header: false,
            task: 0,
            part: 0,
            item: 0,
            complete: false,
        })
    }
    /// Builds an unpublished candidate. The caller commits only after host adapters succeed.
    /// Use the captured `max_arguments` and `max_continuation_values` to preserve native
    /// root positions. Other limits can change if the restored state still fits.
    /// Remapped object handles preserve their numeric relative order, including
    /// recycled generations, so retained identity indices and native sort cursors stay valid.
    pub fn restore_begin<'a>(
        image: &'a VmSnapshot,
        program: VerifiedProgram,
        support: RuntimeSupport,
        limits: VmLimits,
        epoch: SessionEpoch,
        registry: &'a SnapshotRegistry,
    ) -> Result<VmRestore<'a>, SnapshotError> {
        image.validate_restore(program.snapshot_identity(), &limits, epoch)?;
        let mut vm = Self::load_initial(program, support, limits, epoch, false)?;
        // The candidate reuses the first slot's stacks. The graph pass owns
        // all restored root windows, including the selected task's two roots.
        for range in [
            vm.globals,
            vm.constants,
            vm.active.equality_roots,
            vm.active.delivery,
        ] {
            vm.slots.release(&mut vm.heap, range)?;
        }
        vm.tasks.data.clear();
        if vm.heap.stats().live_objects != 0 {
            return Err(SnapshotError::Invalid(
                "restore bootstrap heap is not empty".into(),
            ));
        }
        let map = SnapshotMap::new(&vm.heap, image);
        Ok(VmRestore {
            vm,
            map,
            image,
            registry,
            pass: 0,
            cursor: 0,
            expected_tasks: None,
            range_values: 0,
            constant_validation: None,
            callback_validation: None,
            generator_validation: None,
            task_index_insert: None,
            object_order: Some(object_order::ObjectOrder::default()),
            complete: false,
        })
    }
}
impl VmCapture<'_> {
    pub fn step(&mut self, budget: SnapshotBudget) -> Result<SnapshotProgress, SnapshotError> {
        let before = self.image.bytes;
        let mut progress = SnapshotProgress::default();
        while !self.complete && progress.units < budget.units {
            progress.units += 1;
            if !self.header {
                let vm = self.vm;
                self.image.push(Record::new(
                    RecordKind::Vm,
                    0,
                    0,
                    &Header {
                        host_types: vm.program.checks.host_types.fingerprint,
                        active_slot: vm.active_slot,
                        tasks: vm.tasks.data.len(),
                        globals: vm.globals,
                        constants: vm.constants,
                        next_id: vm.next_id,
                        native_entries: vm.native_entries,
                        native_resumes: vm.native_resumes,
                        slices: vm.slices,
                        last_usage: vm.last_usage,
                        reactive_capture: vm.heap.snapshot_reactive_state().0,
                        reactive_evaluation: vm.heap.snapshot_reactive_state().1,
                    },
                )?);
                self.header = true;
            } else if let Some(task) = self.vm.task_at(self.task) {
                let key = self.task as u64;
                let record = match self.part {
                    0 => Some(Record::new(
                        RecordKind::Task,
                        key,
                        0,
                        &SavedTask::capture(task),
                    )?),
                    1 => task
                        .frames
                        .data
                        .get(self.item)
                        .map(|v| Record::new(RecordKind::Frame, key, self.item as u32, v))
                        .transpose()?,
                    2 => task
                        .unwinds
                        .data
                        .get(self.item)
                        .map(|v| Record::new(RecordKind::Unwind, key, self.item as u32, v))
                        .transpose()?,
                    3 => task
                        .caught
                        .data
                        .get(self.item)
                        .map(|v| Record::new(RecordKind::Caught, key, self.item as u32, v))
                        .transpose()?,
                    4 => task
                        .equality_cursors
                        .data
                        .get(self.item)
                        .map(|v| Record::new(RecordKind::Equality, key, self.item as u32, v))
                        .transpose()?,
                    5 => {
                        if self.item == 0 {
                            task.model_copy
                                .as_ref()
                                .map(|v| Record::new(RecordKind::ModelCopy, key, 0, &v.snapshot()))
                                .transpose()?
                        } else {
                            None
                        }
                    }
                    6 => task
                        .model_copy
                        .as_ref()
                        .and_then(|v| v.snapshot_object(self.item))
                        .map(|v| Record::new(RecordKind::CopyObject, key, self.item as u32, v))
                        .transpose()?,
                    _ => {
                        self.task += 1;
                        self.part = 0;
                        self.item = 0;
                        continue;
                    }
                };
                if let Some(record) = record {
                    self.image.push(record);
                    self.item += 1;
                } else {
                    self.part += 1;
                    self.item = 0;
                }
                if self.part == 0 {
                    self.part = 1;
                    self.item = 0;
                }
            } else {
                self.complete = self.graph.step(
                    &self.vm.heap,
                    &self.vm.slots,
                    self.registry,
                    &mut self.image,
                )?;
            }
        }
        progress.bytes = self.image.bytes - before;
        progress.complete = self.complete;
        Ok(progress)
    }
    pub fn finish(self) -> Result<VmSnapshot, SnapshotError> {
        if !self.complete {
            return Err(SnapshotError::Busy("snapshot capture is incomplete"));
        }
        Ok(self.image)
    }
}

pub struct VmRestore<'a> {
    vm: Vm,
    map: SnapshotMap,
    image: &'a VmSnapshot,
    registry: &'a SnapshotRegistry,
    pass: u8,
    cursor: usize,
    expected_tasks: Option<usize>,
    range_values: u64,
    constant_validation: Option<ConstantValidation>,
    callback_validation: Option<CallbackValidation>,
    generator_validation: Option<generators::GeneratorValidation>,
    task_index_insert: Option<TaskIndexInsert>,
    object_order: Option<object_order::ObjectOrder>,
    complete: bool,
}

struct TaskIndexInsert {
    entry: (u64, usize),
    next: usize,
    target: usize,
}

impl VmRestore<'_> {
    pub fn step(&mut self, budget: SnapshotBudget) -> Result<SnapshotProgress, SnapshotError> {
        let mut progress = SnapshotProgress::default();
        while !self.complete && progress.units < budget.units {
            if let Some(order) = &mut self.object_order {
                match order.step(&self.vm.heap, &self.image.records)? {
                    object_order::Step::Allocate(index) => {
                        let record = &self.image.records[index];
                        graph::allocate(
                            &mut self.vm.heap,
                            &mut self.vm.slots,
                            &mut self.map,
                            record,
                            self.registry,
                        )?;
                        progress.bytes += record.data.len() as u64;
                    }
                    object_order::Step::Done => self.object_order = None,
                    object_order::Step::Work => (),
                }
                progress.units += 1;
                continue;
            }
            if let Some(insert) = &mut self.task_index_insert {
                // Restored slots need not follow serial order. Move one entry
                // per unit instead of hiding a whole pooled-task scan in a record.
                self.vm.task_index.data[insert.next] = self.vm.task_index.data[insert.next - 1];
                insert.next -= 1;
                if insert.next == insert.target {
                    self.vm.task_index.data[insert.target] = insert.entry;
                    self.task_index_insert = None;
                }
                progress.units += 1;
                continue;
            }
            if let Some(validation) = &mut self.constant_validation {
                if validation.step(&self.vm)? {
                    self.constant_validation = None;
                }
                progress.units += 1;
                continue;
            }
            if let Some(validation) = &mut self.callback_validation {
                if validation.step(&self.vm)? {
                    self.callback_validation = None;
                }
                progress.units += 1;
                continue;
            }
            if let Some(validation) = &mut self.generator_validation {
                if validation.step(&self.vm)? {
                    self.generator_validation = None;
                }
                progress.units += 1;
                continue;
            }
            let Some(record) = self.image.records.get(self.cursor) else {
                self.cursor = 0;
                self.pass += 1;
                if self.pass == 4 {
                    if self.expected_tasks != Some(self.vm.tasks.data.len()) {
                        return Err(SnapshotError::Invalid("missing VM/task records".into()));
                    }
                    self.complete = true;
                }
                continue;
            };
            match self.pass {
                0 => {
                    if record.kind == RecordKind::Range {
                        let range: crate::root_ranges::RangeDescriptor = record.read()?;
                        self.range_values += u64::from(range.len);
                        // Each captured slot has at least its initialized-state byte.
                        // Reject forged counts before allocating execution storage.
                        if self.range_values > self.image.bytes {
                            return Err(SnapshotError::Invalid(
                                "root ranges exceed encoded slots".into(),
                            ));
                        }
                    }
                    if record.kind != RecordKind::Object {
                        graph::allocate(
                            &mut self.vm.heap,
                            &mut self.vm.slots,
                            &mut self.map,
                            record,
                            self.registry,
                        )?;
                    }
                }
                1 => graph::connect(&mut self.vm.heap, &mut self.vm.slots, &mut self.map, record)?,
                2 => self.restore_control(record)?,
                3 => {
                    graph::validate(&self.vm.heap, &self.map, record)?;
                    if record.kind == RecordKind::Object {
                        let object = *self
                            .map
                            .objects
                            .get(&record.key)
                            .ok_or(HeapError::InvalidHandle)?;
                        if self.vm.heap.info(object)?.kind == ObjectKind::Generator {
                            self.generator_validation =
                                Some(generators::GeneratorValidation::new(&self.vm, object)?);
                        }
                    }
                    self.validate_task(record)?;
                }
                _ => unreachable!(),
            }
            progress.units += 1;
            progress.bytes += record.data.len() as u64;
            self.cursor += 1;
        }
        progress.complete = self.complete;
        Ok(progress)
    }
    pub fn finish(self) -> Result<(Vm, SnapshotMap), SnapshotError> {
        if !self.complete {
            return Err(SnapshotError::Busy("snapshot restoration is incomplete"));
        }
        #[cfg(feature = "execution-counts")]
        let mut vm = self.vm;
        #[cfg(not(feature = "execution-counts"))]
        let vm = self.vm;
        #[cfg(feature = "execution-counts")]
        {
            vm.execution_counts = execution_counts::State::default();
            vm.slots.reset_execution_counts();
        }
        Ok((vm, self.map))
    }
    fn task_mut(&mut self, key: u64) -> Result<&mut TaskState, SnapshotError> {
        let slot = usize::try_from(key).map_err(|_| SnapshotError::Limit)?;
        let parked = self
            .vm
            .tasks
            .data
            .get_mut(slot)
            .ok_or_else(|| SnapshotError::Invalid("task record identity".into()))?;
        Ok(parked.as_mut().unwrap_or(&mut self.vm.active))
    }
    fn restore_control(&mut self, record: &Record) -> Result<(), SnapshotError> {
        match record.kind {
            RecordKind::Vm => {
                if self.expected_tasks.is_some() {
                    return Err(SnapshotError::Invalid("duplicate VM record".into()));
                }
                let header: Header = record.read()?;
                if header.host_types != self.vm.program.checks.host_types.fingerprint {
                    return Err(SnapshotError::Invalid(
                        "trusted host type registry changed".into(),
                    ));
                }
                if header.tasks > self.vm.limits.max_tasks as usize
                    || header.tasks >= self.image.records.len()
                    || header.active_slot >= header.tasks
                    || header.next_id == 0
                {
                    return Err(SnapshotError::Invalid("task count/selection".into()));
                }
                self.vm.tasks = ChargedVec::new(&self.vm.heap.budget_usage(), header.tasks)?;
                self.vm.task_index = ChargedVec::new(&self.vm.heap.budget_usage(), header.tasks)?;
                self.vm.active_slot = header.active_slot;
                self.vm.globals = self.map.range(header.globals)?;
                self.vm.constants = self.map.range(header.constants)?;
                self.vm.next_id = header.next_id;
                self.vm.native_entries = header.native_entries;
                self.vm.native_resumes = header.native_resumes;
                self.vm.slices = header.slices;
                self.vm.last_usage = header.last_usage;
                self.vm.heap.restore_reactive_state(
                    header
                        .reactive_capture
                        .map(|value| self.map.value(value))
                        .transpose()?,
                    header.reactive_evaluation,
                )?;
                self.expected_tasks = Some(header.tasks);
            }
            RecordKind::Task => {
                let slot = self.vm.tasks.data.len();
                if record.key != slot as u64
                    || self.expected_tasks.is_none_or(|count| slot >= count)
                {
                    return Err(SnapshotError::Invalid("task header order".into()));
                }
                let saved: SavedTask = record.read()?;
                if let Some(id) = saved.restore(&mut self.vm, &self.map)? {
                    let index = self
                        .vm
                        .task_index
                        .data
                        .binary_search_by_key(&id.serial, |&(serial, _)| serial)
                        .map_or_else(Ok, |_| {
                            Err(SnapshotError::Invalid("duplicate task identity".into()))
                        })?;
                    let next = self.vm.task_index.data.len();
                    self.vm.task_index.data.push((id.serial, slot));
                    if next != index {
                        self.task_index_insert = Some(TaskIndexInsert {
                            entry: (id.serial, slot),
                            next,
                            target: index,
                        });
                    }
                }
            }
            RecordKind::Frame => {
                let mut frame: Frame = record.read()?;
                rebase_frame(&mut frame, &self.map, &self.vm.program)?;
                let task = self.task_mut(record.key)?;
                let identity = task
                    .identity
                    .ok_or_else(|| SnapshotError::Invalid("frame without task".into()))?;
                let parent = task.frames.data.last().copied();
                self.constant_validation = validate_frame(&frame, &self.vm, identity, parent)?;
                append(&mut self.task_mut(record.key)?.frames, record.offset, frame)?;
            }
            RecordKind::Unwind => {
                let mut unwind: Unwind = record.read()?;
                unwind.value = self.map.range(unwind.value)?;
                let identity = self
                    .task_mut(record.key)?
                    .identity
                    .ok_or_else(|| SnapshotError::Invalid("unwind without task".into()))?;
                if self.vm.heap.range_descriptor(unwind.value)?.owner != identity.frame_owner() {
                    return Err(SnapshotError::Invalid("unwind root owner".into()));
                }
                rebase_exit(&mut unwind.reason, &self.map)?;
                append(
                    &mut self.task_mut(record.key)?.unwinds,
                    record.offset,
                    unwind,
                )?;
            }
            RecordKind::Caught => {
                let mut caught: CaughtFault = record.read()?;
                rebase_fault(&mut caught.info, &self.map)?;
                append(
                    &mut self.task_mut(record.key)?.caught,
                    record.offset,
                    caught,
                )?;
            }
            RecordKind::Equality => {
                let value: u32 = record.read()?;
                append(
                    &mut self.task_mut(record.key)?.equality_cursors,
                    record.offset,
                    value,
                )?;
            }
            RecordKind::ModelCopy => {
                let copy = models::ModelCopy::restore(record.read()?, &self.vm.heap, &self.map)?;
                self.task_mut(record.key)?.model_copy = Some(copy);
            }
            RecordKind::CopyObject => {
                let slot = usize::try_from(record.key).map_err(|_| SnapshotError::Limit)?;
                let task = self
                    .vm
                    .tasks
                    .data
                    .get_mut(slot)
                    .ok_or_else(|| SnapshotError::Invalid("model copy task".into()))?
                    .as_mut()
                    .unwrap_or(&mut self.vm.active);
                task.model_copy
                    .as_mut()
                    .ok_or_else(|| SnapshotError::Invalid("model copy header".into()))?
                    .restore_object(record.offset, record.read()?, &self.vm.heap, &self.map)?;
            }
            _ => (),
        }
        Ok(())
    }
    fn validate_task(&mut self, record: &Record) -> Result<(), SnapshotError> {
        if record.kind == RecordKind::ModelCopy {
            self.task_mut(record.key)?
                .model_copy
                .as_ref()
                .ok_or_else(|| SnapshotError::Invalid("model copy header".into()))?
                .validate_snapshot(record.read()?)?;
        }
        if record.kind != RecordKind::Task {
            return Ok(());
        }
        let saved: SavedTask = record.read()?;
        let task = self.task_mut(record.key)?;
        if saved.frames != task.frames.data.len()
            || saved.unwinds != task.unwinds.data.len()
            || saved.caught != task.caught.data.len()
            || saved.equality_cursors != task.equality_cursors.data.len()
            || saved.model_copy != task.model_copy.is_some()
        {
            return Err(SnapshotError::Invalid("task record counts".into()));
        }
        if let Cancellation::Retire(target) = task.cancellation
            && let Some(boundary) = target.boundary()
        {
            self.callback_validation = Some(CallbackValidation {
                task: record.key,
                boundary,
                returned: matches!(target, Retirement::ReturnCallback(_)),
                next: 0,
            });
        }
        Ok(())
    }
}

/// Locate and validate a saved retirement boundary one frame per restore unit.
/// Its return value is already mapped with the native frame's ordinary roots.
struct CallbackValidation {
    task: u64,
    boundary: FrameId,
    returned: bool,
    next: usize,
}
impl CallbackValidation {
    fn step(&mut self, vm: &Vm) -> Result<bool, SnapshotError> {
        let task = vm
            .task_at(self.task as usize)
            .ok_or_else(|| SnapshotError::Invalid("callback retirement task".into()))?;
        let frame = task
            .frames
            .data
            .get(self.next)
            .ok_or_else(|| SnapshotError::Invalid("callback retirement boundary".into()))?;
        self.next += 1;
        if frame.id() != self.boundary {
            return Ok(false);
        }
        let Frame::Native(native) = frame else {
            return Err(SnapshotError::Invalid(
                "callback retirement native frame".into(),
            ));
        };
        if !native.continuation_active {
            return Err(SnapshotError::Invalid(
                "callback retirement continuation".into(),
            ));
        }
        if self.returned {
            vm.value(native.roots, 0)?;
        }
        Ok(true)
    }
}
fn append<T>(values: &mut ChargedVec<T>, index: u32, value: T) -> Result<(), SnapshotError> {
    if values.data.len() != index as usize || values.data.len() == values.data.capacity() {
        return Err(SnapshotError::Invalid("control record count/order".into()));
    }
    values.data.push(value);
    Ok(())
}
fn rebase_id(id: &mut Option<FaultId>, map: &SnapshotMap) -> Result<(), SnapshotError> {
    if let Some(id) = id {
        id.0 = map.handle(id.0)?;
    }
    Ok(())
}
fn rebase_fault(fault: &mut FaultSeed, map: &SnapshotMap) -> Result<(), SnapshotError> {
    rebase_id(&mut fault.fault, map)?;
    rebase_id(&mut fault.explicit, map)?;
    if let Some((id, _)) = &mut fault.awaited {
        id.0 = map.handle(id.0)?;
    }
    Ok(())
}
fn rebase_fault_option(
    fault: &mut Option<FaultSeed>,
    map: &SnapshotMap,
) -> Result<(), SnapshotError> {
    if let Some(fault) = fault {
        rebase_fault(fault, map)?;
    }
    Ok(())
}
fn rebase_exit(exit: &mut ExitReason, map: &SnapshotMap) -> Result<(), SnapshotError> {
    if let ExitReason::Throw(fault) = exit {
        rebase_fault(fault, map)?;
    }
    Ok(())
}
fn rebase_frame(
    frame: &mut Frame,
    map: &SnapshotMap,
    program: &VerifiedProgram,
) -> Result<(), SnapshotError> {
    match frame {
        Frame::Script(frame) => {
            let code = program
                .package()
                .functions
                .get(frame.code.function.index())
                .ok_or_else(|| SnapshotError::Invalid("frame function".into()))?;
            if frame.pc.index() < code.code.end_pc() && code.code.is_boundary(frame.pc.index()) {
                let (instruction, end) =
                    code.code.fetch(frame.pc.index()).map_err(VmError::from)?;
                frame.instruction_end = Pc(end as u32);
                frame.member_symbol=matches!(instruction.opcode,value if value==Opcode::MemberGet as u16||value==Opcode::MemberSet as u16).then_some(SymbolId(instruction.operands[2]));
                frame.instruction = Some(instruction);
                frame.instruction_pc = frame.pc;
            }
            frame.regs = map.range(frame.regs)?;
            frame.env = map.range(frame.env)?;
            frame.args = map.range(frame.args)?;
            frame.bound = map.range(frame.bound)?;
            match &mut frame.phase {
                ScriptPhase::Exit { reason, .. }
                | ScriptPhase::ExitApply { reason, .. }
                | ScriptPhase::Release { reason } => rebase_exit(reason, map)?,
                _ => (),
            }
        }
        Frame::Native(frame) => {
            frame.args = map.range(frame.args)?;
            frame.bound = map.range(frame.bound)?;
            frame.bindings = frame.bindings.map(|r| map.range(r)).transpose()?;
            frame.roots = map.range(frame.roots)?;
            rebase_id(&mut frame.callback_fault, map)?;
            frame.derived_output = frame.derived_output.map(|v| map.value(v)).transpose()?;
            rebase_fault_option(&mut frame.pending_fault, map)?;
            if let NativePhase::Waiting(wait) = &mut frame.phase {
                *wait = map.wait(*wait)?;
            }
        }
    }
    Ok(())
}
fn validate_frame(
    frame: &Frame,
    vm: &Vm,
    task: TaskIdentity,
    parent: Option<Frame>,
) -> Result<Option<ConstantValidation>, SnapshotError> {
    // Frame serials order nested callback retirements. Every window remains
    // in the private namespace of that task, including suspended waits.
    let id = frame.id().0;
    if id <= task.id.serial || id >= vm.next_id || parent.is_some_and(|f| f.id().0 >= id) {
        return Err(SnapshotError::Invalid("frame identity".into()));
    }
    let windows = match frame {
        Frame::Script(s) => [Some(s.regs), Some(s.env), Some(s.args), Some(s.bound)],
        Frame::Native(n) => {
            if matches!(n.phase, NativePhase::Waiting(wait) if wait.task != task.id) {
                return Err(SnapshotError::Invalid("wait task identity".into()));
            }
            [Some(n.args), Some(n.bound), n.bindings, Some(n.roots)]
        }
    };
    for range in windows.into_iter().flatten() {
        if vm.heap.range_descriptor(range)?.owner != task.frame_owner() {
            return Err(SnapshotError::Invalid("frame root owner".into()));
        }
    }
    match frame {
        Frame::Script(frame) => {
            let code = vm
                .program
                .package()
                .functions
                .get(frame.code.function.index())
                .ok_or_else(|| SnapshotError::Invalid("frame function".into()))?;
            if frame.code.version != vm.program.package().content_version
                || frame.pc.index() > code.code.end_pc()
                || !code.code.is_boundary(frame.pc.index())
                || frame.module.0 as usize >= vm.program.package().modules.len()
                || vm.heap.range_descriptor(frame.regs)?.len != code.register_count
            {
                return Err(SnapshotError::Invalid("script frame code/registers".into()));
            }
            if let Some((bridge, module, _)) = frame.derived_bridge {
                let output = vm.value(frame.env, 4)?;
                let closure = vm.value(frame.env, 0)?;
                if !vm.program.compact_derived(frame.code.function)
                    || vm.limits.max_continuation_values < NativeFrame::DERIVE_CONTINUATION_LEN
                    || !vm.compact_output(output)?
                    || vm.closure_function(closure)? != frame.code.function
                    || !vm.heap.derived_closure(output)?.same_bits(closure)
                    || module.0 as usize >= vm.program.package().modules.len()
                    || bridge.0 >= frame.id.0
                    || frame.argument_count != 0
                {
                    return Err(SnapshotError::Invalid("compact derived frame".into()));
                }
                let registered = vm
                    .heap
                    .host_payload(output, crate::heap::DerivedSlot::Function as u32)?
                    .as_int()
                    .and_then(|n| u32::try_from(n).ok())
                    .and_then(|id| vm.program.package().functions.get(id as usize));
                let origin = vm
                    .heap
                    .host_payload(output, crate::heap::DerivedSlot::Origin as u32)?
                    .as_int()
                    .and_then(|n| u32::try_from(n).ok())
                    .and_then(|id| vm.program.package().functions.get(id as usize));
                let pc = vm
                    .heap
                    .host_payload(output, crate::heap::DerivedSlot::CallPc as u32)?
                    .as_int()
                    .and_then(|n| u32::try_from(n).ok());
                let standard = registered.is_some_and(|function| {
                    let FunctionKind::Native(native) = function.kind else {
                        return false;
                    };
                    let signature = &vm.program.package().signatures[function.signature.index()];
                    signature.parameters.len() == 1
                        && signature.rest.is_none()
                        && !vm.native_parameters.data[native.index()].needs_cells
                });
                let arguments = vm
                    .heap
                    .host_payload(output, crate::heap::DerivedSlot::Arguments as u32)?;
                if !standard
                    || vm.heap.sequence_len(arguments)? != 1
                    || !vm.heap.sequence_get(arguments, 0)?.same_bits(closure)
                    || !origin
                        .zip(pc)
                        .is_some_and(|(f, pc)| f.code.is_boundary(pc as usize))
                    || !frame.context.derived
                    || !frame.context.no_wait
                    || vm.heap.range_descriptor(frame.env)?.len != 5
                    // A rejected callback response can have admitted one window.
                    // Until materialization completes, root 1 owns the argument.
                    || !matches!(vm.heap.range_descriptor(frame.args)?.len, 0 | 2)
                    || !matches!(vm.heap.range_descriptor(frame.bound)?.len, 0 | 1)
                {
                    return Err(SnapshotError::Invalid("compact derived bridge".into()));
                }
            } else if matches!(frame.phase, ScriptPhase::CompactBegin) {
                return Err(SnapshotError::Invalid("compact derived entry".into()));
            }
            generators::validate_generator_frame(vm, *frame)?;
            match frame.phase {
                ScriptPhase::Constant(work) => {
                    let instruction = code
                        .code
                        .instruction(frame.pc.index())
                        .map_err(VmError::from)?
                        .ok_or_else(|| SnapshotError::Invalid("constant instruction".into()))?;
                    if instruction.opcode != Opcode::LoadConst as u16
                        || work.dest != Reg(instruction.operands[0])
                    {
                        return Err(SnapshotError::Invalid("constant destination".into()));
                    }
                    return validate_constant_cursor(
                        vm,
                        ConstId(instruction.operands[1]),
                        work,
                        frame.env,
                        [1, 2],
                    );
                }
                ScriptPhase::DefaultConstant { parameter, work } => {
                    let signature = &vm.program.package().signatures[code.signature.index()];
                    return validate_default_constant(
                        vm,
                        signature,
                        parameter,
                        work,
                        frame.env,
                        [1, 2],
                    );
                }
                _ => {}
            }
        }
        Frame::Native(frame) => {
            let native = vm
                .program
                .package()
                .natives
                .get(frame.native.index())
                .ok_or_else(|| SnapshotError::Invalid("frame native".into()))?;
            if native.signature != frame.signature {
                return Err(SnapshotError::Invalid("native continuation schema".into()));
            }
            let len = vm.heap.range_descriptor(frame.roots)?.len;
            if !vm.native_roots_fit(frame, len) {
                return Err(SnapshotError::Invalid("native root window schema".into()));
            }
            if frame.inline_argument {
                let signature = &vm.program.package().signatures[frame.signature.index()];
                if frame.argument_plan.is_some()
                    || frame.argument_count != 1
                    || frame.receiver
                    || frame.bindings.is_some()
                    || signature.parameters.len() != 1
                    || signature.rest.is_some()
                    // A rejected callback response can have admitted one window.
                    // Until materialization completes, root 1 owns the argument.
                    || !matches!(vm.heap.range_descriptor(frame.args)?.len, 0 | 2)
                    || !matches!(vm.heap.range_descriptor(frame.bound)?.len, 0 | 1)
                {
                    return Err(SnapshotError::Invalid(
                        "inline native argument schema".into(),
                    ));
                }
                let output = frame
                    .derived_output
                    .ok_or_else(|| SnapshotError::Invalid("inline native observer".into()))?;
                if !vm.compact_output(output)?
                    || !vm
                        .value(frame.roots, 1)?
                        .same_bits(vm.heap.derived_closure(output)?)
                {
                    return Err(SnapshotError::Invalid(
                        "inline native argument value".into(),
                    ));
                }
            }
            if let Some(NativeArgumentPlan::Fixed(plan)) = frame.argument_plan {
                let positions = vm
                    .program
                    .native_call_slots(plan)
                    .ok_or_else(|| SnapshotError::Invalid("native argument plan".into()))?;
                let (function, descriptor, native) = vm.program.native_call_identity(plan).unwrap();
                if native != frame.native {
                    return Err(SnapshotError::Invalid("native argument plan callee".into()));
                }
                if let NativePhase::PlannedCopy { source, .. }
                | NativePhase::PlannedCheck { source } = frame.phase
                {
                    let ArgSource::Caller {
                        frame: caller,
                        descriptor: actual,
                    } = source
                    else {
                        return Err(SnapshotError::Invalid("native argument plan source".into()));
                    };
                    let Some(Frame::Script(parent)) = parent.filter(|f| f.id() == caller) else {
                        return Err(SnapshotError::Invalid("native argument plan caller".into()));
                    };
                    if parent.code.function != function || actual != descriptor {
                        return Err(SnapshotError::Invalid(
                            "native argument plan callsite".into(),
                        ));
                    }
                }
                if positions.len() != frame.argument_count as usize
                    || frame.receiver
                    || frame.bindings.is_some()
                    || vm.heap.range_descriptor(frame.args)?.len != 0
                {
                    return Err(SnapshotError::Invalid("native argument plan schema".into()));
                }
            }
            if matches!(
                frame.argument_plan,
                Some(NativeArgumentPlan::PositionalReceiver)
            ) {
                let signature = &vm.program.package().signatures[frame.signature.index()];
                if !frame.receiver
                    || frame.bindings.is_some()
                    || vm.native_parameters.data[frame.native.index()].needs_cells
                    || signature.rest.is_some()
                    || signature.parameters.len() != frame.argument_count as usize + 1
                    || vm.heap.range_descriptor(frame.args)?.len != 0
                {
                    return Err(SnapshotError::Invalid(
                        "positional receiver argument schema".into(),
                    ));
                }
                if let NativePhase::PlannedCopy { source, .. }
                | NativePhase::PlannedCheck { source } = frame.phase
                    && (!vm.positional_native_source(source, frame.argument_count)
                        || !matches!(source, ArgSource::Caller { frame, .. } if parent.is_some_and(|p| p.id() == frame)))
                {
                    return Err(SnapshotError::Invalid(
                        "positional receiver argument source".into(),
                    ));
                }
            }
            if matches!(frame.phase, NativePhase::PlannedCheck { .. })
                && frame.argument_plan.is_none()
            {
                return Err(SnapshotError::Invalid("native argument plan entry".into()));
            }
            if let NativePhase::PlannedCopy { index, .. } = frame.phase
                && (frame.argument_plan.is_none() || index > frame.argument_count)
            {
                return Err(SnapshotError::Invalid("native argument plan cursor".into()));
            }
            if let NativePhase::DefaultConstant { parameter, work } = frame.phase {
                return validate_default_constant(
                    vm,
                    &vm.program.package().signatures[frame.signature.index()],
                    parameter,
                    work,
                    frame.roots,
                    [0, 1],
                );
            }
        }
    }
    Ok(None)
}

fn validate_default_constant(
    vm: &Vm,
    signature: &Signature,
    parameter: u32,
    work: constants::ConstantWork,
    roots: RootRangeToken,
    slots: [u32; 2],
) -> Result<Option<ConstantValidation>, SnapshotError> {
    let Some(ParameterDefault::Constant(origin)) = signature
        .parameters
        .get(parameter as usize)
        .and_then(|p| p.default)
    else {
        return Err(SnapshotError::Invalid("constant default parameter".into()));
    };
    if work.dest != Reg(parameter) {
        return Err(SnapshotError::Invalid(
            "constant default destination".into(),
        ));
    }
    validate_constant_cursor(vm, origin, work, roots, slots)
}

fn validate_constant_cursor(
    vm: &Vm,
    origin: ConstId,
    work: constants::ConstantWork,
    roots: RootRangeToken,
    slots: [u32; 2],
) -> Result<Option<ConstantValidation>, SnapshotError> {
    let constants = &vm.program.package().constants;
    let Some(Const::Tuple(elements)) = constants.get(work.id.index()) else {
        return Err(SnapshotError::Invalid("constant tuple cursor".into()));
    };
    let builder = vm.value(roots, slots[0])?;
    let parent_value = vm.value(roots, slots[1])?;
    let builder = vm.heap.info(builder)?;
    let parents = vm.heap.info(parent_value)?;
    if !matches!(constants.get(origin.index()), Some(Const::Tuple(_)))
        || work.id.0 > origin.0
        || work.index as usize > elements.len()
        || builder.kind != ObjectKind::Array
        || builder.len != work.index
        || parents.kind != ObjectKind::Array
        || !parents.len.is_multiple_of(3)
    {
        return Err(SnapshotError::Invalid("constant construction state".into()));
    }
    if parents.len == 0 {
        if origin != work.id {
            return Err(SnapshotError::Invalid("constant cursor origin".into()));
        }
        Ok(None)
    } else {
        Ok(Some(ConstantValidation {
            parents: parent_value,
            next: parents.len,
            child: work.id,
            origin,
        }))
    }
}

/// Restore validates one suspended parent per budget unit; execution then uses
/// the same checked internal cursor without repeated defensive checks.
struct ConstantValidation {
    parents: Value,
    next: u32,
    child: ConstId,
    origin: ConstId,
}
impl ConstantValidation {
    fn step(&mut self, vm: &Vm) -> Result<bool, SnapshotError> {
        self.next -= 3;
        let parent = vm.heap.get_field(self.parents, self.next)?;
        let id = vm
            .heap
            .get_field(self.parents, self.next + 1)?
            .as_int()
            .and_then(|id| u32::try_from(id).ok())
            .map(ConstId)
            .ok_or_else(|| SnapshotError::Invalid("constant parent identity".into()))?;
        let index = vm
            .heap
            .get_field(self.parents, self.next + 2)?
            .as_int()
            .and_then(|index| u32::try_from(index).ok())
            .ok_or_else(|| SnapshotError::Invalid("constant parent index".into()))?;
        let Some(Const::Tuple(elements)) = vm.program.package().constants.get(id.index()) else {
            return Err(SnapshotError::Invalid("constant parent tuple".into()));
        };
        let parent = vm.heap.info(parent)?;
        if id.0 <= self.child.0
            || index == 0
            || elements.get(index as usize - 1) != Some(&self.child)
            || parent.kind != ObjectKind::Array
            || parent.len != index - 1
        {
            return Err(SnapshotError::Invalid(
                "constant parent construction".into(),
            ));
        }
        self.child = id;
        if self.next == 0 && self.child != self.origin {
            return Err(SnapshotError::Invalid("constant parent origin".into()));
        }
        Ok(self.next == 0)
    }
}

#[test]
fn exact_snapshot_checks_version_and_native_layout_before_restore() {
    let program = verify(fixtures::cell_closures(), Limits::default()).unwrap();
    let vm = Vm::load(
        program.clone(),
        RuntimeSupport::default(),
        VmLimits::default(),
        SessionEpoch(1),
    )
    .unwrap();
    let registry = SnapshotRegistry::default();
    let mut capture = vm.snapshot_begin(&registry).unwrap();
    while !capture.step(SnapshotBudget { units: 1 }).unwrap().complete {}
    let mut image = capture.finish().unwrap();
    let restore = |image: &VmSnapshot, limits| {
        Vm::restore_begin(
            image,
            program.clone(),
            RuntimeSupport::default(),
            limits,
            SessionEpoch(2),
            &registry,
        )
        .map(drop)
    };

    for version in [1, 2] {
        image.version = version;
        for error in [
            VmSnapshot::decode(&image.encode().unwrap())
                .map(drop)
                .unwrap_err(),
            restore(&image, vm.limits).unwrap_err(),
        ] {
            assert!(matches!(error, SnapshotError::Version {
                format: "VM",
                actual,
                expected: VmSnapshot::FORMAT_VERSION,
            } if actual == version));
        }
        let embedded = postcard::to_allocvec(&image).unwrap();
        assert!(postcard::from_bytes::<VmSnapshot>(&embedded).is_err());
    }
    image.version = VmSnapshot::FORMAT_VERSION;

    // Equal total capacity still shifts the callback argument window.
    let mut shifted = vm.limits;
    shifted.max_continuation_values -= 1;
    shifted.max_arguments += 1;
    assert!(matches!(
        restore(&image, shifted),
        Err(SnapshotError::Invalid(reason)) if reason == "native root layout changed"
    ));
    let mut larger = vm.limits;
    larger.max_native_faults += 1;
    restore(&image, larger).unwrap();
}
