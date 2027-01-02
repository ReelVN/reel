//! Off-heap VM snapshot and deterministic in-place restore.
use super::models::ModelCopySnapshot;
use super::*;
use crate::budget::ChargedVec;
use crate::heap::HeapSnapshot;

struct TaskSnapshot {
    stack: Vec<Value>,
    open: Vec<Value>,
    frames: Vec<Frame>,
    unwinds: Vec<Unwind>,
    caught: Vec<CaughtFault>,
    equality_cursors: Vec<u32>,
    equality_roots: Vec<[Value; 2]>,
    delivery: [Value; 2],
    identity: Option<TaskIdentity>,
    execution: Execution,
    cancellation: Cancellation,
    fault_build: Option<FaultBuild>,
    blocked: Option<ResourceBlocked>,
    model_copy: Option<ModelCopySnapshot>,
    deferred_work: u64,
}

impl TaskSnapshot {
    fn capture(task: &TaskState) -> Self {
        Self {
            stack: task.stack.clone(),
            open: task.open.clone(),
            frames: task.frames.data.clone(),
            unwinds: task.unwinds.data.clone(),
            caught: task.caught.data.clone(),
            equality_cursors: task.equality_cursors.data.clone(),
            equality_roots: task.equality_roots.clone(),
            delivery: task.delivery,
            identity: task.identity,
            execution: task.execution,
            cancellation: task.cancellation,
            fault_build: task.fault_build,
            blocked: task.blocked,
            model_copy: task.model_copy.as_ref().map(models::ModelCopy::snapshot),
            deferred_work: task.deferred_work,
        }
    }

    fn retained_bytes(&self) -> u64 {
        (size_of::<Self>()
            + self.stack.len() * size_of::<Value>()
            + self.open.len() * size_of::<Value>()
            + self.frames.len() * size_of::<Frame>()
            + self.unwinds.len() * size_of::<Unwind>()
            + self.caught.len() * size_of::<CaughtFault>()
            + self.equality_cursors.len() * size_of::<u32>()
            + self.equality_roots.len() * size_of::<[Value; 2]>()) as u64
            + self
                .model_copy
                .as_ref()
                .map_or(0, ModelCopySnapshot::retained_bytes)
    }

    fn required_charged_bytes(&self) -> u64 {
        (self.frames.len() * size_of::<Frame>()
            + self.unwinds.len() * size_of::<Unwind>()
            + self.caught.len() * size_of::<CaughtFault>()
            + self.equality_cursors.len() * size_of::<u32>()) as u64
            + self
                .model_copy
                .as_ref()
                .map_or(0, ModelCopySnapshot::required_bytes)
    }

    fn restore(&self, usage: &HeapBudgetUsage) -> Result<TaskState, HeapError> {
        let frames = ChargedVec::from_vec(usage, self.frames.clone())?;
        let unwinds = ChargedVec::from_vec(usage, self.unwinds.clone())?;
        let caught = ChargedVec::from_vec(usage, self.caught.clone())?;
        let equality_cursors = ChargedVec::from_vec(usage, self.equality_cursors.clone())?;
        let model_copy = self
            .model_copy
            .as_ref()
            .map(|copy| copy.restore(usage))
            .transpose()?;
        Ok(TaskState {
            stack: self.stack.clone(),
            open: self.open.clone(),
            frames,
            unwinds,
            caught,
            equality_cursors,
            equality_roots: self.equality_roots.clone(),
            delivery: self.delivery,
            identity: self.identity,
            execution: self.execution,
            cancellation: self.cancellation,
            fault_build: self.fault_build,
            blocked: self.blocked,
            model_copy,
            deferred_work: self.deferred_work,
        })
    }
}

fn task_charged_bytes(task: &TaskState) -> u64 {
    task.frames.charged_bytes()
        + task.unwinds.charged_bytes()
        + task.caught.charged_bytes()
        + task.equality_cursors.charged_bytes()
        + task
            .model_copy
            .as_ref()
            .map_or(0, models::ModelCopy::charged_bytes)
}

fn empty_task(usage: &HeapBudgetUsage) -> Result<TaskState, HeapError> {
    Ok(TaskState {
        stack: Vec::new(),
        open: Vec::new(),
        frames: ChargedVec::new(usage, 0)?,
        unwinds: ChargedVec::new(usage, 0)?,
        caught: ChargedVec::new(usage, 0)?,
        equality_cursors: ChargedVec::new(usage, 0)?,
        equality_roots: Vec::new(),
        delivery: [Value::NULL; 2],
        identity: None,
        execution: Execution::Running,
        cancellation: Cancellation::None,
        fault_build: None,
        blocked: None,
        model_copy: None,
        deferred_work: 0,
    })
}

/// Self-contained off-heap snapshot of a [`Vm`] and its [`Heap`].
///
/// Holds no `ByteBook` reservations while off-heap so checkpoints and parked
/// jump snapshots do not double-count against the live VM's active byte limit.
pub struct VmSnapshot {
    heap: HeapSnapshot,
    active: TaskSnapshot,
    tasks: Vec<Option<TaskSnapshot>>,
    task_index: Vec<(u64, usize)>,
    wait_revision: u64,
    globals: Vec<Value>,
    constants: Vec<Value>,
    next_id: u64,
    retained_bytes: u64,
}

impl VmSnapshot {
    /// Identity of the snapshotted heap.
    pub fn heap_id(&self) -> HeapId {
        self.heap.heap_id()
    }

    /// Session epoch of the snapshotted heap.
    pub fn epoch(&self) -> SessionEpoch {
        self.heap.epoch()
    }

    /// Estimated off-heap memory footprint of this VM snapshot in bytes.
    pub fn retained_bytes(&self) -> u64 {
        self.retained_bytes
    }
}

impl Vm {
    /// Capture an off-heap snapshot of the entire VM state (heap, tasks, globals, and waits).
    ///
    /// Leaves the live VM and its `ByteBook` accounting completely unchanged.
    pub fn snapshot(&self) -> Result<VmSnapshot, HeapError> {
        let heap = self.heap.snapshot()?;
        let active = TaskSnapshot::capture(&self.active);
        let tasks: Vec<Option<TaskSnapshot>> = self
            .tasks
            .data
            .iter()
            .map(|slot| slot.as_ref().map(TaskSnapshot::capture))
            .collect();
        let task_index = self.task_index.data.clone();
        let globals = self.globals.clone();
        let constants = self.constants.clone();

        let task_bytes: u64 = active.retained_bytes()
            + tasks
                .iter()
                .map(|slot| slot.as_ref().map_or(0, TaskSnapshot::retained_bytes))
                .sum::<u64>()
            + (tasks.len() * size_of::<Option<TaskSnapshot>>()
                + task_index.len() * size_of::<(u64, usize)>()
                + globals.len() * size_of::<Value>()
                + constants.len() * size_of::<Value>()) as u64;
        let retained_bytes = heap.retained_bytes() + task_bytes;

        Ok(VmSnapshot {
            heap,
            active,
            tasks,
            task_index,
            wait_revision: self.wait_revision,
            globals,
            constants,
            next_id: self.next_id,
            retained_bytes,
        })
    }

    /// Restore this VM in-place from a previously captured [`VmSnapshot`].
    ///
    /// Preserves `(HeapId, SessionEpoch)`, all `RootToken`s, `TaskId`s, and `WaitId`s
    /// without remapping, and re-establishes exact `ByteBook` accounting.
    pub fn restore(&mut self, snapshot: &VmSnapshot) -> Result<(), HeapError> {
        if snapshot.heap.heap_id() != self.heap.id() {
            return Err(HeapError::WrongHeap);
        }
        if snapshot.heap.epoch() != self.heap.epoch() {
            return Err(HeapError::WrongEpoch);
        }

        let usage = self.heap.budget_usage();
        let old_task_bytes = task_charged_bytes(&self.active)
            + self.tasks.charged_bytes()
            + self.task_index.charged_bytes()
            + self
                .tasks
                .data
                .iter()
                .flatten()
                .map(task_charged_bytes)
                .sum::<u64>();
        let new_task_bytes = snapshot.active.required_charged_bytes()
            + (snapshot.tasks.len() * size_of::<Option<TaskState>>()) as u64
            + (snapshot.task_index.len() * size_of::<(u64, usize)>()) as u64
            + snapshot
                .tasks
                .iter()
                .flatten()
                .map(TaskSnapshot::required_charged_bytes)
                .sum::<u64>();
        let old_total = self.heap.owned_bytes() + old_task_bytes;
        let new_total = snapshot.heap.retained_bytes() + new_task_bytes;
        if new_total > old_total {
            usage.ensure(new_total - old_total)?;
        }

        // Release old task reservations before allocating restored task buffers so
        // restore never transiently double-counts against the ByteBook limit.
        self.active = empty_task(&usage)?;
        self.tasks = ChargedVec::new(&usage, 0)?;
        self.task_index = ChargedVec::new(&usage, 0)?;

        self.heap.restore(&snapshot.heap)?;

        self.active = snapshot.active.restore(&usage)?;
        let mut tasks = ChargedVec::new(&usage, snapshot.tasks.len())?;
        for slot in &snapshot.tasks {
            tasks
                .data
                .push(slot.as_ref().map(|t| t.restore(&usage)).transpose()?);
        }
        self.tasks = tasks;
        self.task_index = ChargedVec::from_vec(&usage, snapshot.task_index.clone())?;
        self.wait_revision = snapshot.wait_revision;
        self.globals = snapshot.globals.clone();
        self.constants = snapshot.constants.clone();
        self.next_id = snapshot.next_id;
        self.constant_cache.data.fill(None);
        Ok(())
    }
}
