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
    next_id: u64,
    native_entries: u64,
    native_resumes: u64,
    slices: u64,
    last_usage: SliceUsage,
    reactive_evaluation: u64,
}
#[derive(Serialize, Deserialize)]
struct SavedTask {
    stack: usize,
    open: usize,
    frames: usize,
    unwinds: usize,
    caught: usize,
    equality_cursors: usize,
    delivery: [Value; 2],
    identity: Option<TaskIdentity>,
    execution: Execution,
    cancellation: Cancellation,
    fault_build: Option<FaultBuild>,
    blocked: Option<ResourceBlocked>,
    model_copy: bool,
}

impl SavedTask {
    fn capture(task: &TaskState) -> Self {
        Self {
            stack: task.stack.len(),
            open: task.open.len(),
            frames: task.frames.data.len(),
            unwinds: task.unwinds.data.len(),
            caught: task.caught.data.len(),
            equality_cursors: task.equality_cursors.data.len(),
            delivery: task.delivery,
            identity: task.identity,
            execution: task.execution,
            cancellation: task.cancellation,
            fault_build: task.fault_build,
            blocked: task.blocked,
            model_copy: task.model_copy.is_some(),
        }
    }

    fn validate(&self, vm: &Vm) -> Result<(), SnapshotError> {
        let limits = vm.limits;
        if self.frames > limits.max_frames as usize
            || self.stack > limits.max_stack_values as usize
            || self.open > self.stack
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
            || self.model_copy;
        if self.frames == 0 && executing {
            return Err(SnapshotError::Invalid(
                "execution state without frames".into(),
            ));
        }
        let Some(identity) = self.identity else {
            if self.frames != 0
                || !matches!(self.execution, Execution::Running)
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
        if let Some(terminal) = self.execution.terminal() {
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
                && (self.fault_build.is_some() || self.blocked.is_some()))
        {
            return Err(SnapshotError::Invalid("task control state".into()));
        }
        Ok(())
    }

    fn restore(mut self, vm: &mut Vm, map: &SnapshotMap) -> Result<Option<TaskId>, SnapshotError> {
        self.validate(vm)?;
        for value in &mut self.delivery {
            *value = map.value(*value)?;
        }
        if let Some(identity) = &mut self.identity {
            identity.id = map.task(identity.id)?;
        }
        match &mut self.execution {
            Execution::Waiting(id) => *id = map.wait(*id)?,
            Execution::Done(id) => *id = map.delivery(*id)?,
            Execution::Fault(id, seed) => {
                *id = map.delivery(*id)?;
                rebase_fault(seed, map)?;
            }
            _ => {}
        }
        if let Some(build) = &mut self.fault_build {
            rebase_fault(&mut build.seed, map)?;
            rebase_id(&mut build.implicit, map)?;
        }
        if let Some(blocked) = &mut self.blocked {
            blocked.task = map.task(blocked.task)?;
        }

        let owner = vm.tasks.data.len();
        let selected = owner == vm.heap.active_slot;
        vm.tasks.data.push(None);
        let task = if selected {
            &mut vm.active
        } else {
            let task = TaskState::allocate(&vm.heap.budget_usage(), vm.limits)?;
            vm.tasks.data.last_mut().unwrap().insert(task)
        };
        task.delivery = self.delivery;
        task.identity = self.identity;
        task.execution = self.execution;
        task.cancellation = self.cancellation;
        task.fault_build = self.fault_build;
        task.blocked = self.blocked;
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
    module_offset: usize,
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
        let graph = graph::GraphCapture::new(&self.heap)?;
        Ok(VmCapture {
            vm: self,
            registry,
            graph,
            image: VmSnapshot::new(&self.heap, self.program.snapshot_identity()),
            module_offset: 0,
            header: false,
            task: 0,
            part: 0,
            item: 0,
            complete: false,
        })
    }
    /// Builds an unpublished candidate. The caller commits only after host adapters succeed.
    /// Restored tasks, native calls and continuations must fit the supplied limits.
    /// Live native calls retain the fault capacity of their saved stack frames.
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
        image.validate_restore(program.snapshot_identity(), epoch)?;
        let mut vm = Self::load_initial(program, support, limits, epoch, false)?;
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
                        active_slot: vm.heap.active_slot,
                        tasks: vm.tasks.data.len(),
                        next_id: vm.next_id,
                        native_entries: vm.native_entries,
                        native_resumes: vm.native_resumes,
                        slices: vm.slices,
                        last_usage: vm.last_usage,
                        reactive_evaluation: vm.heap.evaluation,
                    },
                )?);
                self.header = true;
            } else if self.module_offset < self.vm.globals.len() + self.vm.constants.len() {
                let (key, roots, start) = if self.module_offset < self.vm.globals.len() {
                    (0, &self.vm.globals, self.module_offset)
                } else {
                    (
                        1,
                        &self.vm.constants,
                        self.module_offset - self.vm.globals.len(),
                    )
                };
                let values = &roots[start..roots.len().min(start + 64)];
                self.graph.trace_slice(&self.vm.heap, values)?;
                self.image.push(Record::new(
                    RecordKind::ModuleRoots,
                    key,
                    start as u32,
                    &values,
                )?);
                self.module_offset += values.len();
            } else if let Some(task) = self.vm.task_at(self.task) {
                let key = self.task as u64;
                let heap = &self.vm.heap;
                let record = match self.part {
                    0 => {
                        self.graph.trace_slice(heap, &task.delivery)?;
                        Some(Record::new(
                            RecordKind::Task,
                            key,
                            0,
                            &SavedTask::capture(task),
                        )?)
                    }
                    1 => {
                        let start = self.item * 64;
                        if start < task.stack.len() {
                            let values = &task.stack[start..task.stack.len().min(start + 64)];
                            self.graph.trace_slice(heap, values)?;
                            Some(Record::new(RecordKind::Stack, key, start as u32, &values)?)
                        } else {
                            None
                        }
                    }
                    2 => task
                        .open
                        .get(self.item)
                        .map(|&cell| {
                            self.graph.trace_slice(heap, &[cell])?;
                            let slot = heap.cell_slot(cell)?.expect("open upvalue");
                            Record::new(RecordKind::OpenCell, key, self.item as u32, &(slot, cell))
                        })
                        .transpose()?,
                    3 => task
                        .frames
                        .data
                        .get(self.item)
                        .map(|v| Record::new(RecordKind::Frame, key, self.item as u32, v))
                        .transpose()?,
                    4 => task
                        .unwinds
                        .data
                        .get(self.item)
                        .map(|u| {
                            self.graph.trace_slice(heap, &u.value)?;
                            Record::new(RecordKind::Unwind, key, self.item as u32, u)
                        })
                        .transpose()?,
                    5 => task
                        .caught
                        .data
                        .get(self.item)
                        .map(|v| Record::new(RecordKind::Caught, key, self.item as u32, v))
                        .transpose()?,
                    6 => task
                        .equality_cursors
                        .data
                        .get(self.item)
                        .map(|&cursor| {
                            let values = task.equality_roots[self.item];
                            self.graph.trace_slice(heap, &values)?;
                            Record::new(
                                RecordKind::Equality,
                                key,
                                self.item as u32,
                                &(cursor, values),
                            )
                        })
                        .transpose()?,
                    7 => {
                        if self.item == 0 {
                            task.model_copy
                                .as_ref()
                                .map(|v| Record::new(RecordKind::ModelCopy, key, 0, &v.snapshot()))
                                .transpose()?
                        } else {
                            None
                        }
                    }
                    8 => task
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
                self.complete = self
                    .graph
                    .step(&self.vm.heap, self.registry, &mut self.image)?;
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
                        graph::allocate(&mut self.vm.heap, &mut self.map, record, self.registry)?;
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
                    let p = self.vm.program.package();
                    if self.vm.globals.len()
                        != p.modules.iter().map(|m| m.globals.len()).sum::<usize>()
                        || self.vm.constants.len()
                            != p.symbols.len() + self.vm.native_values.data.len()
                    {
                        return Err(SnapshotError::Invalid("module roots".into()));
                    }
                    self.complete = true;
                }
                continue;
            };
            match self.pass {
                0 => {
                    if record.kind != RecordKind::Object {
                        graph::allocate(&mut self.vm.heap, &mut self.map, record, self.registry)?;
                    }
                }
                1 => graph::connect(&mut self.vm.heap, &mut self.map, record)?,
                2 => self.restore_control(record)?,
                3 => {
                    graph::validate(&mut self.vm.heap, &self.map, record)?;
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
        let vm = self.vm;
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
                self.vm.heap.active_slot = header.active_slot;
                self.vm.next_id = header.next_id;
                self.vm.native_entries = header.native_entries;
                self.vm.native_resumes = header.native_resumes;
                self.vm.slices = header.slices;
                self.vm.last_usage = header.last_usage;
                self.vm.heap.evaluation = header.reactive_evaluation;
                self.expected_tasks = Some(header.tasks);
            }
            RecordKind::Reactive => {
                self.vm
                    .heap
                    .restore_capture(record, self.vm.tasks.data.len(), &self.map)?
            }
            RecordKind::ModuleRoots => {
                let roots = match record.key {
                    0 => &mut self.vm.globals,
                    1 => &mut self.vm.constants,
                    _ => return Err(SnapshotError::Invalid("module root kind".into())),
                };
                if record.offset as usize != roots.len() {
                    return Err(SnapshotError::Invalid("module root order".into()));
                }
                let values: Vec<Value> = record.read()?;
                for value in values {
                    roots.push(self.map.value(value)?);
                }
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
            RecordKind::Stack => {
                let mut values: Vec<Value> = record.read()?;
                for value in &mut values {
                    *value = self.map.value(*value)?;
                }
                let limit = self.vm.limits.max_stack_values as usize;
                let stack = &mut self.task_mut(record.key)?.stack;
                if record.offset as usize != stack.len()
                    || values.len() > 64
                    || stack.len() + values.len() > limit
                {
                    return Err(SnapshotError::Invalid("stack block".into()));
                }
                stack.extend_from_slice(&values);
            }
            RecordKind::OpenCell => {
                let (slot, cell): (crate::cell::OpenSlot, Value) = record.read()?;
                let cell = self.map.value(cell)?;
                let task = self
                    .vm
                    .task_at(record.key as usize)
                    .ok_or_else(|| SnapshotError::Invalid("open upvalue task".into()))?;
                if u64::from(slot.task) != record.key
                    || slot.reg >= slot.slot
                    || slot.slot as usize >= task.stack.len()
                    || task.open.len() != record.offset as usize
                    || task.open.last().is_some_and(|&prev| {
                        self.vm
                            .heap
                            .cell_slot(prev)
                            .ok()
                            .flatten()
                            .is_none_or(|p| p.reg >= slot.reg)
                    })
                {
                    return Err(SnapshotError::Invalid("open upvalue slot".into()));
                }
                self.vm.heap.open_cell(cell, slot)?;
                self.task_mut(record.key)?.open.push(cell);
            }
            RecordKind::Frame => {
                let mut frame: Frame = record.read()?;
                rebase_frame(&mut frame, &self.map, &self.vm.program)?;
                let slot = usize::try_from(record.key).map_err(|_| SnapshotError::Limit)?;
                let task = self
                    .vm
                    .task_at(slot)
                    .ok_or_else(|| SnapshotError::Invalid("task record identity".into()))?;
                let identity = task
                    .identity
                    .ok_or_else(|| SnapshotError::Invalid("frame without task".into()))?;
                let parent = task.frames.data.last().copied();
                self.constant_validation =
                    validate_frame(&frame, &self.vm, task, identity, parent)?;
                append(&mut self.task_mut(record.key)?.frames, record.offset, frame)?;
            }
            RecordKind::Unwind => {
                let mut unwind: Unwind = record.read()?;
                for value in &mut unwind.value {
                    *value = self.map.value(*value)?;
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
                let (cursor, [left, right]): (u32, [Value; 2]) = record.read()?;
                let values = [self.map.value(left)?, self.map.value(right)?];
                let task = self.task_mut(record.key)?;
                append(&mut task.equality_cursors, record.offset, cursor)?;
                task.equality_roots.push(values);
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
        if saved.stack != task.stack.len()
            || saved.open != task.open.len()
            || saved.frames != task.frames.data.len()
            || saved.unwinds != task.unwinds.data.len()
            || saved.caught != task.caught.data.len()
            || saved.equality_cursors != task.equality_cursors.data.len()
            || saved.model_copy != task.model_copy.is_some()
        {
            return Err(SnapshotError::Invalid("task record counts".into()));
        }
        match task.execution {
            Execution::HostCall { serial } | Execution::Waiting(WaitId { serial, .. }) => {
                if !matches!(task.frames.data.last(), Some(Frame::Native(n)) if matches!(n.action, NativeAction::Invoke(_)) && n.id.0 < serial)
                    || matches!(task.execution,Execution::Waiting(wait) if Some(wait.task) != task.identity.map(|id| id.id))
                    || !matches!(task.cancellation, Cancellation::None)
                {
                    return Err(SnapshotError::Invalid("host call task".into()));
                }
            }
            _ => {}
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
            native
                .roots
                .read_from(&task.stack, 0)
                .map_err(|_| SnapshotError::Invalid("missing callback result".into()))?;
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
                frame.member_symbol=matches!(instruction.opcode,value if value==Opcode::GetFieldIC as u16||value==Opcode::SetFieldIC as u16).then_some(SymbolId(instruction.operands[2]));
                frame.instruction = Some(instruction);
                frame.instruction_pc = frame.pc;
            }
            if let Some(Pending::Exit { reason, .. }) = &mut frame.pending {
                rebase_exit(reason, map)?;
            }
        }
        Frame::Native(frame) => {
            rebase_id(&mut frame.callback_fault, map)?;
            frame.derived_output = frame.derived_output.map(|v| map.value(v)).transpose()?;
            rebase_fault_option(&mut frame.pending_fault, map)?;
        }
    }
    Ok(())
}
fn validate_frame(
    frame: &Frame,
    vm: &Vm,
    task: &TaskState,
    identity: TaskIdentity,
    parent: Option<Frame>,
) -> Result<Option<ConstantValidation>, SnapshotError> {
    // Frame serials order nested callback retirements.
    let slice_ok = |s: StackSlice| {
        (s.base as usize)
            .checked_add(s.len as usize)
            .is_some_and(|end| end <= task.stack.len())
    };
    let id = frame.id().0;
    if id <= identity.id.serial || id >= vm.next_id || parent.is_some_and(|f| f.id().0 >= id) {
        return Err(SnapshotError::Invalid("frame identity".into()));
    }
    match frame {
        Frame::Script(frame) => {
            let code = vm
                .program
                .package()
                .functions
                .get(frame.code.function.index())
                .ok_or_else(|| SnapshotError::Invalid("frame function".into()))?;
            let stack_len = task.stack.len();
            if frame.code.version != vm.program.package().content_version
                || frame.pc.index() > code.code.end_pc()
                || !code.code.is_boundary(frame.pc.index())
                || frame.module.0 as usize >= vm.program.package().modules.len()
                || frame.regs.len != code.register_count
                || frame.stack_base as usize > stack_len
                || !slice_ok(frame.regs)
                || !slice_ok(frame.env)
                || !slice_ok(frame.args)
                || !slice_ok(frame.bound)
            {
                return Err(SnapshotError::Invalid("script frame code/registers".into()));
            }
            generators::validate_generator_frame(vm, task, *frame)?;
            match frame.pending {
                Some(Pending::Sequence {
                    dest,
                    window,
                    index,
                    tuple,
                }) => {
                    let op = if tuple {
                        Opcode::MakeTuple
                    } else {
                        Opcode::MakeArray
                    };
                    let valid = frame.instruction.is_some_and(|i| {
                        i.opcode == op as u16
                            && i.operands[0] == dest.operand()
                            && matches!(&code.descriptors[i.operands[1] as usize],
                                Descriptor::Sequence(source, _) if *source == window)
                    });
                    if !valid
                        || index > window.len
                        || frame.env.len < 2
                        || vm
                            .heap
                            .sequence_len(task.stack[frame.env.base as usize + 1])
                            .ok()
                            != Some(index)
                    {
                        return Err(SnapshotError::Invalid(
                            "sequence construction cursor".into(),
                        ));
                    }
                }
                Some(Pending::Constant(work)) => {
                    let instruction = frame
                        .instruction
                        .ok_or_else(|| SnapshotError::Invalid("constant instruction".into()))?;
                    if instruction.opcode != Opcode::LoadConst as u16
                        || work.dest != Reg(instruction.operands[0] as u8)
                    {
                        return Err(SnapshotError::Invalid("constant destination".into()));
                    }
                    return validate_constant_cursor_in_stack(
                        vm,
                        &task.stack,
                        ConstId(instruction.operands[1]),
                        work,
                        frame.env,
                        [1, 2],
                    );
                }
                Some(Pending::Arguments(c)) => {
                    let signature = &vm.program.package().signatures[code.signature.index()];
                    if frame.bound.len as usize
                        != signature.parameters.len() + usize::from(signature.rest.is_some())
                        || frame.args.len as u64 != u64::from(frame.argument_count) * 2
                    {
                        return Err(SnapshotError::Invalid("script argument layout".into()));
                    }
                    return validate_arguments(
                        vm,
                        task,
                        c,
                        frame.argument_count,
                        signature,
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
            let arguments = match frame.action {
                NativeAction::Callback { count } => count,
                _ => 0,
            };
            let signature = &vm.program.package().signatures[frame.signature.index()];
            let parameters = signature.parameters.len() + usize::from(signature.rest.is_some());
            let minimum = u64::from(NativeFrame::CONTINUATION_START)
                + u64::from(frame.continuation_len)
                + u64::from(arguments);
            if ![frame.args, frame.bound, frame.faults, frame.roots]
                .into_iter()
                .all(slice_ok)
                || frame
                    .bindings
                    .is_some_and(|b| !slice_ok(b) || b.len != frame.bound.len)
                || frame.bound.len as usize != parameters
                || frame.fault_count > frame.faults.len
                || frame.fault_count > vm.limits.max_native_faults
                || frame.argument_count > vm.limits.max_arguments
                || arguments > vm.limits.max_arguments
                || frame.continuation_len > vm.limits.max_continuation_values
                || u64::from(frame.roots.len) < minimum.max(u64::from(NativeFrame::MIN_ROOTS))
            {
                return Err(SnapshotError::Invalid("native stack layout".into()));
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
                if let NativeAction::Arguments(CallArguments { source, .. }) = frame.action {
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
                    || frame.args.len != 0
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
                    || frame.args.len != 0
                {
                    return Err(SnapshotError::Invalid(
                        "positional receiver argument schema".into(),
                    ));
                }
                if let NativeAction::Arguments(CallArguments { source, .. }) = frame.action
                    && !vm.positional_native_source(parent.as_ref(), source, frame.argument_count)
                {
                    return Err(SnapshotError::Invalid(
                        "positional receiver argument source".into(),
                    ));
                }
            }
            if let NativeAction::Arguments(c) = frame.action {
                return validate_arguments(
                    vm,
                    task,
                    c,
                    frame.argument_count,
                    signature,
                    frame.roots,
                    [0, 1],
                );
            }
        }
    }
    Ok(None)
}

fn validate_arguments(
    vm: &Vm,
    task: &TaskState,
    cursor: CallArguments,
    count: u32,
    signature: &Signature,
    roots: StackSlice,
    slots: [u32; 2],
) -> Result<Option<ConstantValidation>, SnapshotError> {
    let parameter = cursor.parameter;
    if count > vm.limits.max_arguments
        || cursor.binding.index > count
        || cursor.copied > count
        || parameter as usize > signature.parameters.len() + usize::from(signature.rest.is_some())
    {
        return Err(SnapshotError::Invalid("argument cursor".into()));
    }
    let Some(work) = cursor.literal else {
        return Ok(None);
    };
    let Some(ParameterDefault::Constant(origin)) = signature
        .parameters
        .get(parameter as usize)
        .and_then(|p| p.default)
    else {
        return Err(SnapshotError::Invalid("constant default parameter".into()));
    };
    if work.dest != Reg(parameter as u8) {
        return Err(SnapshotError::Invalid(
            "constant default destination".into(),
        ));
    }
    validate_constant_cursor_in_stack(vm, &task.stack, origin, work, roots, slots)
}

fn validate_constant_cursor_in_stack(
    vm: &Vm,
    stack: &[Value],
    origin: ConstId,
    work: constants::ConstantWork,
    roots: StackSlice,
    slots: [u32; 2],
) -> Result<Option<ConstantValidation>, SnapshotError> {
    let read_slot = |idx: u32| -> Result<Value, SnapshotError> {
        if idx >= roots.len {
            return Err(SnapshotError::Invalid("constant root slot".into()));
        }
        let v = stack[(roots.base + idx) as usize];
        if v.is_uninit() {
            return Err(SnapshotError::Invalid("uninitialized constant root".into()));
        }
        Ok(v)
    };
    let builder = read_slot(slots[0])?;
    let parent_value = read_slot(slots[1])?;
    validate_constant_cursor_values(vm, origin, work, builder, parent_value)
}

fn validate_constant_cursor_values(
    vm: &Vm,
    origin: ConstId,
    work: constants::ConstantWork,
    builder: Value,
    parent_value: Value,
) -> Result<Option<ConstantValidation>, SnapshotError> {
    let constants = &vm.program.package().constants;
    let Some(Const::Tuple(elements)) = constants.get(work.id.index()) else {
        return Err(SnapshotError::Invalid("constant tuple cursor".into()));
    };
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
fn exact_snapshot_rejects_earlier_versions() {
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

    for version in 1..VmSnapshot::FORMAT_VERSION {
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
}
