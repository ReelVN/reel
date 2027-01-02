//! Ordinary tasks keep the same turn across budget slices. Only script
//! boundaries rotate the queue. Derived work settles between ordinary turns.
use crate::media::MediaOutput;
use super::*;
use budget::TaskSlice;
use reel_ui::stage::NodeId;
use std::collections::VecDeque;
use story_wait::PendingInteraction;

mod handoff;
use handoff::HostHandoff;
pub(super) use handoff::{CallReader, NativeCall};

// The host must act before any further ordinary or derived execution.
pub(super) enum Command {
    Exit,
    Start(source::StoryFunction),
}

#[derive(Clone)]
struct MainTask {
    execution: OrdinaryTask,
    // A story interaction can only belong to this main task. Callbacks may
    // still issue independent host calls while the story waits.
    interaction: Option<PendingInteraction>,
}

#[derive(Clone, Copy)]
struct OrdinaryTask {
    slice: TaskSlice,
    wait: Option<WaitId>,
}

impl OrdinaryTask {
    fn new(id: TaskId) -> Self {
        Self {
            slice: TaskSlice::new(id),
            wait: None,
        }
    }

    fn runnable(&self, vm: &Vm) -> bool {
        self.wait.is_none_or(|wait| !vm.wait_is_pending(wait))
    }
}

// A node handler has no consumer for its return value. Spawn and page work
// instead publish into a rooted result, which supplies the script owner.
pub(super) enum CallbackTarget {
    Node(NodeId),
    PointerMove(NodeId),
    Result(Value),
}

#[derive(Clone, Copy)]
enum CallbackLifetime {
    Node(NodeId),
    Result(RootToken),
}

pub(super) struct Callback {
    execution: OrdinaryTask,
    pub(super) owner: OwnerHandle,
    target: CallbackLifetime,
    state: CallbackState,
}

enum CallbackState {
    Active,
    // The unstarted VM argument roots the event until the first slice. A
    // zero-argument handler needs the coalescing marker but no event value.
    PointerMove {
        handler: Value,
        event: Option<Value>,
    },
    Cancelling,
}

impl Callback {
    pub(super) fn node(&self) -> Option<NodeId> {
        match self.target {
            CallbackLifetime::Node(node) => Some(node),
            CallbackLifetime::Result(_) => None,
        }
    }

    pub(super) fn cancelling(&self) -> bool {
        matches!(self.state, CallbackState::Cancelling)
    }

    #[cfg(test)]
    pub(super) fn wait(&self) -> Option<WaitId> {
        self.execution.wait
    }

    fn lifetime_live(&self, heap: &aside_vm::Heap, stage: &stage::StageBinding) -> bool {
        match self.target {
            CallbackLifetime::Node(node) => stage.scene.node(node).is_some(),
            CallbackLifetime::Result(root) => {
                let result = heap.root_value(root).expect("task result root");
                scopes::owner_live(heap, results::owner(heap, result).expect("task owner"))
            }
        }
    }

    fn begin_slice(&mut self) -> &mut OrdinaryTask {
        if matches!(self.state, CallbackState::PointerMove { .. }) {
            self.state = CallbackState::Active;
        }
        &mut self.execution
    }
}

#[derive(Default)]
pub(super) struct Scheduler {
    main: Option<MainTask>,
    handoff: HostHandoff,
    command: Option<Command>,
    batch_open: bool,
    ordinary_step_executed: bool,
    derived: Option<TaskSlice>,
    callbacks: VecDeque<Callback>,
    // Slot zero always belongs to main, even while it is absent.
    cursor: usize,
    blocked_revision: Option<u64>,
    checked_lifetimes: Option<(LifetimeRevisions, u64)>,
}

pub(super) fn retire_task(vm: &mut Vm, task: TaskId) -> Result<(), AdapterError> {
    vm.cancel_task(task)?;
    let mut slice = TaskSlice::new(task);
    while !slice.cleanup(
        vm,
        SessionBudget::RetryMinimum(SliceBudget::default()),
        || 0,
        "unexpected retirement result",
    )? {}
    Ok(())
}

pub(super) struct SchedulerSnapshot {
    main: Option<MainTask>,
    batch_open: bool,
    ordinary_step_executed: bool,
    cursor: usize,
    blocked_revision: Option<u64>,
    checked_lifetimes: Option<(LifetimeRevisions, u64)>,
}

impl Scheduler {
    pub(super) fn snapshot_if_clean(&self) -> Option<SchedulerSnapshot> {
        if !self.callbacks.is_empty()
            || self.command.is_some()
            || self.derived.is_some()
            || !matches!(self.handoff, HostHandoff::Vacant)
        {
            return None;
        }
        Some(SchedulerSnapshot {
            main: self.main.clone(),
            batch_open: self.batch_open,
            ordinary_step_executed: self.ordinary_step_executed,
            cursor: self.cursor,
            blocked_revision: self.blocked_revision,
            checked_lifetimes: self.checked_lifetimes,
        })
    }

    pub(super) fn restore_snapshot(snapshot: &SchedulerSnapshot) -> Self {
        Self {
            main: snapshot.main.clone(),
            handoff: HostHandoff::Vacant,
            command: None,
            batch_open: snapshot.batch_open,
            ordinary_step_executed: snapshot.ordinary_step_executed,
            derived: None,
            callbacks: VecDeque::new(),
            cursor: snapshot.cursor,
            blocked_revision: snapshot.blocked_revision,
            checked_lifetimes: snapshot.checked_lifetimes,
        }
    }

    /// Collect all live VM task IDs owned by this scheduler without mutating it.
    pub(super) fn vm_task_ids(&self) -> Vec<TaskId> {
        let mut ids = Vec::with_capacity(self.callbacks.len() + usize::from(self.main.is_some()));
        for cb in &self.callbacks {
            ids.push(cb.execution.slice.id);
        }
        if let Some(main) = &self.main {
            ids.push(main.execution.slice.id);
        }
        ids
    }
    // A failed native response must leave this session schedulable and the
    // same ticket available to retry. Only an accepted answer stops the VM.
    pub(super) fn request_command(
        &mut self,
        vm: &mut Vm,
        ticket: HostTicket,
        command: Command,
    ) -> Result<(), AdapterError> {
        self.native_call(vm, ticket)
            .respond(HostResponse::Ready(Value::NULL))?;
        self.command = Some(command);
        Ok(())
    }

    pub(super) fn callbacks_need_lifetime_check(&self, lifetimes: LifetimeRevisions) -> bool {
        !self.callbacks.is_empty()
            && self
                .checked_lifetimes
                .is_none_or(|(checked, _)| checked != lifetimes)
    }

    pub(super) fn batch_closed(&self) -> bool {
        !self.batch_open
    }

    fn task_id(&self) -> Option<TaskId> {
        self.main.as_ref().map(|main| main.execution.slice.id)
    }

    fn can_run(&self) -> bool {
        self.command.is_none() && self.delivery().is_none()
    }

    pub(super) fn interaction(&self) -> Option<&PendingInteraction> {
        self.main.as_ref()?.interaction.as_ref()
    }

    pub(super) fn install_interaction(&mut self, task: TaskId, interaction: PendingInteraction) {
        let main = self.main.as_mut().expect("checked story task");
        debug_assert_eq!(main.execution.slice.id, task);
        debug_assert!(main.interaction.is_none());
        main.interaction = Some(interaction);
    }

    pub(super) fn take_interaction(&mut self, task: TaskId) -> Option<PendingInteraction> {
        let main = self
            .main
            .as_mut()
            .filter(|main| main.execution.slice.id == task)?;
        main.interaction.take()
    }

    fn deliver_completion(
        &mut self,
        vm: &mut Vm,
        session: &mut Reading,
        owner: OwnerHandle,
        story: &mut story::StoryForeground,
        jumping: bool,
    ) -> Result<(), AdapterError> {
        let Some(main) = &mut self.main else {
            return Ok(());
        };
        let Some(pending) = &mut main.interaction else {
            return Ok(());
        };
        // Unwinding a native callback can invalidate a nested story wait
        // before the session sees the cancellation. Never claim input for it.
        if !vm.wait_is_pending(pending.wait) {
            return main
                .interaction
                .take()
                .unwrap()
                .cancel(session, vm.heap_mut());
        }
        let Some(value) = pending.poll(session, owner)? else {
            return Ok(());
        };
        // Complete publishes into the native frame before independent roots go.
        vm.complete(pending.wait, VmCompletion::Ready(value))?;
        if let story_wait::PendingInteractionKind::Input {
            claimed: Some(completion),
            ..
        } = &pending.kind
        {
            story.completed(jumping, vm.heap(), session, completion.outcome())?;
        }
        main.interaction.take().unwrap().release(vm.heap_mut())
    }

    pub(super) fn derived(&self) -> Option<TaskId> {
        self.derived.as_ref().map(|task| task.id)
    }

    pub(super) fn main_occupied(&self) -> bool {
        self.main.is_some() || self.delivery().is_some()
    }

    pub(super) fn has_root_tasks(&self) -> bool {
        self.main.is_some() || self.derived.is_some()
    }

    pub(super) fn has_tasks(&self) -> bool {
        self.has_root_tasks() || !self.callbacks.is_empty()
    }

    pub(super) fn set_main(&mut self, task: Option<TaskId>) {
        debug_assert!(self.interaction().is_none());
        self.main = task.map(|id| MainTask {
            execution: OrdinaryTask::new(id),
            interaction: None,
        });
        self.blocked_revision = None;
    }

    // The root scan now owns all these tokens. It alone releases them.
    pub(super) fn close_publication(&mut self) {
        self.handoff = HostHandoff::Vacant;
        if let Some(main) = &mut self.main {
            main.interaction = None;
        }
    }

    // A retired task keeps its own minimum through subsequent cleanup slices,
    // but never inherits a grant from the interrupted script operation.
    pub(super) fn cancel_root_tasks(
        &mut self,
        vm: &mut Vm,
        owner: RootOwner,
    ) -> Result<(), AdapterError> {
        if let Some(main) = &mut self.main {
            main.execution.slice.reset_retries();
            main.execution.wait = None;
        }
        if let Some(derived) = &mut self.derived {
            derived.reset_retries();
        }
        match vm.cancel(owner) {
            Ok(()) | Err(VmError::Idle) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    fn main_runnable(&self, vm: &Vm) -> bool {
        self.main
            .as_ref()
            .is_some_and(|main| main.execution.runnable(vm))
    }

    pub(super) fn main_wait(&self) -> Option<WaitId> {
        self.main.as_ref().and_then(|main| main.execution.wait)
    }

    pub(super) fn start_callback(
        &mut self,
        vm: &mut Vm,
        session: &mut Reading,
        target: CallbackTarget,
        closure: Value,
        arguments: &[Value],
        context: Context,
    ) -> Result<TaskId, AdapterError> {
        self.callbacks
            .try_reserve(1)
            .map_err(|_| AdapterError::Allocation)?;
        let owner = session.create_owner()?;
        let root_owner = RootOwner(owner.owner_id().0);
        let (target, state) = match target {
            CallbackTarget::Node(node) => (CallbackLifetime::Node(node), CallbackState::Active),
            CallbackTarget::PointerMove(node) => (
                CallbackLifetime::Node(node),
                CallbackState::PointerMove {
                    handler: closure,
                    event: arguments.first().copied(),
                },
            ),
            CallbackTarget::Result(value) => {
                match vm.heap_mut().add_root(root_owner, RootKind::Host, value) {
                    Ok(root) => (CallbackLifetime::Result(root), CallbackState::Active),
                    Err(error) => {
                        session.revoke_owner(owner)?;
                        return Err(error.into());
                    }
                }
            }
        };
        let task = match vm.start_closure(closure, arguments, root_owner, context) {
            Ok(task) => task,
            Err(error) => {
                if let CallbackLifetime::Result(root) = target {
                    vm.heap_mut().release_root(root)?;
                }
                session.revoke_owner(owner)?;
                return Err(error.into());
            }
        };
        self.callbacks.push_back(Callback {
            execution: OrdinaryTask::new(task),
            owner,
            target,
            state,
        });
        self.checked_lifetimes = None;
        self.blocked_revision = None;
        Ok(task)
    }

    pub(super) fn callback(&self, task: TaskId) -> Option<&Callback> {
        self.callbacks
            .iter()
            .find(|callback| callback.execution.slice.id == task)
    }

    pub(super) fn pending_move(&self, node: NodeId) -> Option<(Value, Option<Value>)> {
        let last = self.callbacks.back()?;
        match last.state {
            CallbackState::PointerMove { handler, event } if last.node() == Some(node) => {
                Some((handler, event))
            }
            _ => None,
        }
    }

    #[cfg(test)]
    pub(super) fn callbacks(&self) -> &VecDeque<Callback> {
        &self.callbacks
    }

    #[cfg(test)]
    pub(super) fn select_slot(&mut self, slot: usize) {
        self.cursor = slot;
    }

    // A wait is rechecked only after VM completion or cancellation. Admitting
    // any new task independently invalidates the all-blocked observation.
    fn next_slot(&self, vm: &Vm) -> Option<usize> {
        if self.blocked_revision == Some(vm.wait_revision()) {
            return None;
        }
        let count = self.callbacks.len() + 1;
        (self.cursor..count)
            .chain(0..self.cursor)
            .find(|&slot| match slot {
                0 => self.main_runnable(vm),
                _ => self.callbacks[slot - 1].execution.runnable(vm),
            })
    }

    fn select(&mut self, vm: &Vm) -> Option<(&mut OrdinaryTask, Option<usize>)> {
        let Some(slot) = self.next_slot(vm) else {
            self.blocked_revision = Some(vm.wait_revision());
            return None;
        };
        self.blocked_revision = None;
        self.cursor = slot;
        self.batch_open = true;
        match slot.checked_sub(1) {
            None => Some((
                &mut self.main.as_mut().expect("runnable main").execution,
                None,
            )),
            Some(index) => Some((self.callbacks[index].begin_slice(), Some(index))),
        }
    }

    fn remove_callback(&mut self, index: usize) {
        self.callbacks.remove(index).expect("active callback");
        // A removal shifts later slots. Preserve the next task's identity,
        // including when the last callback disappears before main restarts.
        if self.cursor > index + 1 {
            self.cursor -= 1;
        }
        self.cursor %= self.callbacks.len() + 1;
    }
}

impl Session {
    /// The work requested shutdown; the embedding host owns cleanup and its window.
    pub fn exit_requested(&self) -> bool {
        matches!(self.fg.scheduler.command, Some(Command::Exit))
    }

    /// A validated entry in this program. The host replaces the session before
    /// executing any more script and reruns the module initializer first.
    pub fn start_requested(&self) -> Option<source::StoryFunction> {
        match self.fg.scheduler.command {
            Some(Command::Start(entry)) => Some(entry),
            _ => None,
        }
    }

    /// Whether the latest scheduler step executed ordinary task VM instructions.
    /// Reactive evaluation, maintenance and host-only continuation dispatch return
    /// false. Each scheduled slice resets this result before doing work.
    pub fn ordinary_step_executed(&self) -> bool {
        self.fg.scheduler.ordinary_step_executed
    }

    /// Current story task, including while waiting for its delivery to be consumed.
    pub fn task(&self) -> Option<TaskId> {
        self.fg.scheduler.task_id()
    }

    /// Start the selected entry without arguments.
    pub(super) fn start(&mut self, entry: FunctionId) -> Result<TaskId, AdapterError> {
        self.live()?;
        if self.fg.scheduler.main_occupied() {
            return Err(AdapterError::Input("main task already occupied"));
        }
        let task = self.vm.start(
            entry,
            &[],
            RootOwner(self.owner.owner_id().0),
            Context::Ordinary,
        )?;
        self.fg.scheduler.set_main(Some(task));
        Ok(task)
    }

    /// Whether the main story task can resume without an outstanding wait.
    /// Reactive work and callback tasks are reported by `has_runnable_tasks`.
    pub fn main_task_runnable(&self) -> bool {
        self.active() && self.fg.scheduler.can_run() && self.fg.scheduler.main_runnable(&self.vm)
    }

    /// Whether the scheduler has local work that can advance without an external wake.
    pub fn has_runnable_tasks(&self) -> bool {
        if !self.active() || !self.fg.scheduler.can_run() {
            return false;
        }
        // Host clock turns drive `activities.pending()` through `activities_pending()`
        // and `advance_time()`. `step()` still drains it defensively if invoked directly.
        !self.reactive_settled()
            || self.scopes_pending()
            || self.transitions_pending()
            || self.fg.transitions.pending(self.fg.activities.time())
            || self.fg.particles.needs_work(self.fg.stage.retirement_revision)
            || self
                .fg.results
                .needs_work(self.fg.stage.scene.revision(), self.fg.stage.retirement_revision)
            || self.fg.scheduler.ticket().is_some()
            || self
                .fg.scheduler
                .callbacks_need_lifetime_check(self.lifetime_revisions())
            || self.fg.scheduler.next_slot(&self.vm).is_some()
    }

    /// Whether callbacks, presentation, or host services keep the session
    /// alive after the main task ends, including while waiting for input.
    pub fn has_live_work(&self) -> bool {
        self.active()
            && (!self.reactive_settled()
                || !self.fg.scheduler.callbacks.is_empty()
                || self.fg.activities.has_active()
                || self.fg.particles.has_active()
                || self.fg.media.active()
                || self.requests.active()
                || self.fg.saves.active()
                || self.fg.transitions.active()
                || self.fg.stage.has_handlers())
    }

    pub(super) fn task_owner(&self, task: TaskId) -> Option<RootOwner> {
        if self.task() == Some(task) || self.fg.scheduler.derived() == Some(task) {
            return Some(RootOwner(self.owner.owner_id().0));
        }
        self.fg.scheduler
            .callback(task)
            .filter(|callback| {
                !callback.cancelling()
                    && self.reading.is_owner_live(callback.owner)
                    && callback.lifetime_live(self.vm.heap(), &self.fg.stage)
            })
            .map(|callback| RootOwner(callback.owner.owner_id().0))
    }

    pub(super) fn default_activity_owner(&self, task: TaskId) -> Result<Value, AdapterError> {
        if let Some(scope) = self.current_scope(task)? {
            return Ok(scope);
        }
        let Some(callback) = self.fg.scheduler.callback(task) else {
            return Ok(Value::NULL);
        };
        match callback.target {
            CallbackLifetime::Result(root) => {
                results::owner(self.vm.heap(), self.vm.heap().root_value(root)?)
            }
            CallbackLifetime::Node(node) => self.fg.stage.value(self.vm.heap(), node),
        }
    }

    pub(super) fn cancel_result_task(&mut self, object: Value) -> Result<(), AdapterError> {
        let index = self
            .fg.scheduler
            .callbacks
            .iter()
            .position(|callback| match callback.target {
                CallbackLifetime::Node(_) => false,
                CallbackLifetime::Result(root) => self
                    .vm
                    .heap()
                    .root_value(root)
                    .is_ok_and(|value| value.same_bits(object)),
            })
            .ok_or(AdapterError::Input("pending task missing from scheduler"))?;
        self.cancel_callback(index)
    }

    fn cancel_callback(&mut self, index: usize) -> Result<(), AdapterError> {
        let callback = &self.fg.scheduler.callbacks[index];
        if callback.cancelling() {
            return Ok(());
        }
        let task = callback.execution.slice.id;
        self.cancel_task_regions(task)?;
        let callback = &mut self.fg.scheduler.callbacks[index];
        callback.state = CallbackState::Active;
        callback.execution.slice.reset_retries();
        // A spawned task keeps its result root through cancellation. Readers
        // observe the final cancellation only after the task's frames retire.
        if let CallbackLifetime::Result(root) = callback.target {
            let object = self.vm.heap().root_value(root)?;
            results::cancelling(self.vm.heap_mut(), object)?;
        }
        self.reading.revoke_owner(callback.owner)?;
        self.fg.activities.cancel_native(self.vm.heap_mut(), task)?;
        self.vm.cancel_task(task)?;
        self.fg.results.changed();
        callback.state = CallbackState::Cancelling;
        callback.execution.wait = None;
        self.fg.scheduler.retire_issued(self.vm.heap_mut(), task)
    }

    fn retire_callback(&mut self, index: usize) -> Result<(), AdapterError> {
        // Keep the callback and its independent result root reachable if
        // publishing cancellation fails and shutdown needs another turn.
        let callback = &self.fg.scheduler.callbacks[index];
        match callback.target {
            CallbackLifetime::Node(node) => self
                .fg.stage
                .retire_text_operation(node, callback.execution.slice.id),
            CallbackLifetime::Result(root) => {
                if callback.cancelling() {
                    let object = self.vm.heap().root_value(root)?;
                    results::finish_task(
                        self.vm.heap_mut(),
                        object,
                        results::TaskResult::Cancelled,
                    )?;
                    self.fg.results.changed();
                }
                self.vm.heap_mut().release_root(root)?;
            }
        }
        self.reading.revoke_owner(callback.owner)?;
        self.fg.scheduler.remove_callback(index);
        Ok(())
    }

    fn maintain_callbacks(&mut self) -> Result<(), AdapterError> {
        let lifetimes = (
            self.lifetime_revisions(),
            self.reading.owner_revocation_revision(),
        );
        if self.fg.scheduler.checked_lifetimes == Some(lifetimes) {
            return Ok(());
        }
        for index in 0..self.fg.scheduler.callbacks.len() {
            let callback = &self.fg.scheduler.callbacks[index];
            if !callback.lifetime_live(self.vm.heap(), &self.fg.stage)
                || !self.reading.is_owner_live(callback.owner)
            {
                self.cancel_callback(index)?;
            }
        }
        // Cancellation may retire another owner; the next entry observes it.
        self.fg.scheduler.checked_lifetimes = Some(lifetimes);
        Ok(())
    }

    /// Preserve BudgetYield and ResourceBlocked verbatim; neither is terminal.
    /// Pending input is routed before the next slice, never to vm.task_id().
    /// The host polls media and asset reads through their explicit
    /// maintenance methods at each host turn and after external wakeups. Native
    /// and derived reentry within that turn only advances local execution work.
    pub(super) fn run_slice(
        &mut self,
        devices: &mut MediaOutput,
        budget: SessionBudget,
        mut now: impl FnMut() -> u64,
    ) -> Result<SessionStep, AdapterError> {
        self.fg.scheduler.ordinary_step_executed = false;
        self.live()?;
        if self.fg.scheduler.command.is_some() {
            return Ok(SessionStep::Idle);
        }
        self.fg.narratives
            .maintain_skip_input(&mut self.reading, &self.fg.stage.scene);
        self.sync_effect_reading();
        if self.fg.scheduler.batch_closed() && self.reactive_settled() {
            self.sync_auto_condition()?;
            self.sync_narrative()?;
        }
        self.fg.story.settle(self.vm.heap_mut())?;
        self.fg.scheduler.deliver_completion(
            &mut self.vm,
            &mut self.reading,
            self.owner,
            &mut self.fg.story,
            self.story.jump_in_progress(),
        )?;
        self.maintain_scopes()?;
        self.maintain_transitions()?;
        self.maintain_callbacks()?;
        self.fg
            .activities
            .maintain(&mut self.vm, &mut self.fg.story)?;
        self.maintain_particles(64)?;
        if self.fg.particles.needs_work(self.fg.stage.retirement_revision) {
            return Ok(SessionStep::Progress);
        }
        if self.fg.results.maintain(
            &mut self.vm,
            self.fg.stage.scene.revision(),
            self.fg.stage.retirement_revision,
            |heap, result, owner| {
                lists::virtualized::presentation_current(heap, &self.fg.stage, result, owner)
            },
        )? {
            return Ok(SessionStep::Progress);
        }
        if self.fg.activities.pending() {
            self.fg.activities.drain(&mut self.vm, 64)?;
            return Ok(SessionStep::Progress);
        }
        if self.fg.transitions.pending(self.fg.activities.time()) {
            self.advance_transitions(64)?;
            return Ok(SessionStep::Progress);
        }
        if let Some(progress) = self.poll_reactive(budget, &mut now)? {
            return Ok(progress);
        }
        self.step_ordinary(devices, budget, now)
    }

    fn step_ordinary(
        &mut self,
        devices: &mut MediaOutput,
        budget: SessionBudget,
        now: impl FnMut() -> u64,
    ) -> Result<SessionStep, AdapterError> {
        let Some((selected, callback)) = self.fg.scheduler.select(&self.vm) else {
            return Ok(self
                .fg.scheduler
                .main_wait()
                .map(|wait| SessionStep::Vm(RunOutcome::Waiting(wait)))
                .unwrap_or(SessionStep::Idle));
        };
        self.fg.stage.record_change(stage::ProjectionOrigin::Authored);
        let task = selected.slice.id;
        let before = self.vm.last_slice_usage().0;
        let outcome = selected.slice.run(&mut self.vm, budget, now);
        let (slices, usage) = self.vm.last_slice_usage();
        // Only the current suspension can block this task. Once it resumes,
        // a reading scope or caller never has to clear a stale wait.
        selected.wait = match outcome {
            Ok(RunOutcome::Waiting(wait)) => Some(wait),
            _ => None,
        };
        self.fg.scheduler.ordinary_step_executed = slices != before && usage.instructions != 0;
        let outcome = match (outcome, callback) {
            (Ok(outcome), _) => outcome,
            (Err(VmError::Idle), Some(index)) if self.fg.scheduler.callbacks[index].cancelling() => {
                self.fg.media
                    .finish_batch(devices, task, false, self.jumping());
                self.fg.scheduler.cursor += 1;
                self.retire_callback(index)?;
                self.fg.scheduler.batch_open = false;
                self.sync_narrative()?;
                self.fg.activities.after_script();
                return Ok(SessionStep::Progress);
            }
            (Err(error), _) => return Err(error.into()),
        };

        let boundary = match outcome {
            RunOutcome::HostCall(ticket) => {
                ticket.input == NativeInput::Entry && ticket.await_activation.is_some()
            }
            RunOutcome::Waiting(_) | RunOutcome::Returned(_) | RunOutcome::Fault(_) => true,
            RunOutcome::BudgetYield(_) | RunOutcome::ResourceBlocked(_) => false,
        };
        if boundary {
            self.finish_script_batch(devices, task, !matches!(outcome, RunOutcome::Fault(_)))?;
            // A budget slice yields to the host, not to another script task.
            self.fg.scheduler.cursor += 1;
        }

        if let RunOutcome::Returned(delivery) | RunOutcome::Fault(delivery) = outcome
            && let Some(index) = callback
            && self.consume_callback_delivery(
                index,
                delivery,
                matches!(outcome, RunOutcome::Fault(_)),
            )?
        {
            return Ok(SessionStep::Progress);
        }
        if callback.is_none()
            && let RunOutcome::Returned(delivery) | RunOutcome::Fault(delivery) = outcome
            && self.return_chapter(delivery)?
        {
            return Ok(SessionStep::Progress);
        }
        Ok(self.fg.scheduler.publish(outcome))
    }

    // Faults in unobserved node handlers propagate to the host. Spawn and
    // page results capture faults for their consumers, just like return values.
    fn consume_callback_delivery(
        &mut self,
        index: usize,
        delivery: DeliveryId,
        faulted: bool,
    ) -> Result<bool, AdapterError> {
        match self.fg.scheduler.callbacks[index].target {
            CallbackLifetime::Node(_) if faulted => return Ok(false),
            CallbackLifetime::Node(_) => {}
            CallbackLifetime::Result(root) => {
                let object = self.vm.heap().root_value(root)?;
                let result = match self.vm.delivery_fault(delivery)? {
                    Some(fault) => results::TaskResult::Faulted(fault.as_value()),
                    None => results::TaskResult::Returned(self.vm.delivery_value(delivery)?),
                };
                results::finish_task(self.vm.heap_mut(), object, result)?;
                self.fg.results.changed();
            }
        }
        self.vm.discard_delivery(delivery)?;
        self.retire_callback(index)?;
        Ok(true)
    }

    pub(super) fn finish_script_batch(
        &mut self,
        devices: &mut MediaOutput,
        task: TaskId,
        commit: bool,
    ) -> Result<(), AdapterError> {
        self.fg.media
            .finish_batch(devices, task, commit, self.jumping());
        self.fg.scheduler.batch_open = false;
        self.sync_narrative()?;
        self.fg.activities.after_script();
        Ok(())
    }

    /// Request a collection before retrying a capacity block reported by `step`.
    pub fn begin_collection_for_block(
        &mut self,
        blocked: ResourceBlocked,
    ) -> Result<CollectionRetry, AdapterError> {
        // Hard blocks retain the selected turn. Check the identity before
        // assigning the retry, even if a callback was removed in the meantime.
        let scheduler = &mut self.fg.scheduler;
        let slice = match (&mut scheduler.derived, scheduler.cursor) {
            (Some(derived), _) => Some(derived),
            (None, 0) => scheduler
                .main
                .as_mut()
                .map(|main| &mut main.execution.slice),
            (None, slot) => scheduler
                .callbacks
                .get_mut(slot - 1)
                .map(|callback| &mut callback.execution.slice),
        }
        .filter(|slice| slice.id == blocked.task)
        .ok_or(AdapterError::Input("capacity block from another task"))?;
        slice.collect_for_retry(&mut self.vm)
    }

    fn poll_reactive(
        &mut self,
        budget: SessionBudget,
        now: impl FnMut() -> u64,
    ) -> Result<Option<SessionStep>, AdapterError> {
        if let Some(ticket) = self.fg.scheduler.ticket() {
            return Ok(Some(SessionStep::Vm(RunOutcome::HostCall(ticket))));
        }
        if self.fg.scheduler.delivery().is_some() {
            return Err(AdapterError::Input("delivery not retired"));
        }
        if self.fg.scheduler.batch_closed()
            && self.fg.scheduler.derived.is_none()
            && let Some(output) = self.vm.heap_mut().next_derived()?
        {
            let task = self
                .vm
                .start_derived(output, RootOwner(self.owner.owner_id().0))?;
            self.fg.scheduler.derived = Some(TaskSlice::new(task));
        }
        if let Some(task) = &mut self.fg.scheduler.derived {
            let outcome = task.run(&mut self.vm, budget, now)?;
            if let RunOutcome::Returned(id) = outcome {
                self.vm.discard_delivery(id)?;
                self.fg.scheduler.derived = None;
                self.sync_stage()?;
                return Ok(Some(SessionStep::Progress));
            }
            return Ok(Some(self.fg.scheduler.publish(outcome)));
        }
        Ok(None)
    }
}

impl Session {
    /// Release the pending result or fault and retire the task that produced it.
    pub(super) fn discard_delivery(&mut self) -> Result<(), AdapterError> {
        self.live()?;
        if let Some(index) = self.fg.scheduler.discard_delivery(&mut self.vm)? {
            self.retire_callback(index)?;
        }
        Ok(())
    }

    pub(super) fn cancel_session_tasks(
        &mut self,
        devices: &mut MediaOutput,
    ) -> Result<(), AdapterError> {
        for index in 0..self.fg.scheduler.callbacks.len() {
            self.cancel_callback(index)?;
        }
        self.close_chapter(devices)?;
        if let Some(task) = self.task() {
            self.cancel_task_regions(task)?;
        }
        Ok(())
    }

    // Each callback retires a separate owner. The derived and main tasks
    // share the root owner, which is released after the last task is gone.
    pub(super) fn cleanup_task(
        &mut self,
        budget: SessionBudget,
        now: impl FnMut() -> u64,
    ) -> Result<(), AdapterError> {
        if let Some(callback) = self.fg.scheduler.callbacks.front_mut() {
            if callback.execution.slice.cleanup(
                &mut self.vm,
                budget,
                now,
                "unexpected callback cancellation outcome",
            )? {
                self.retire_callback(0)?;
            }
            return Ok(());
        }
        if let Some(derived) = &mut self.fg.scheduler.derived {
            if !derived.cleanup(
                &mut self.vm,
                budget,
                now,
                "unexpected derived cancellation outcome",
            )? {
                return Ok(());
            }
            self.fg.scheduler.derived = None;
        } else if let Some(main) = &mut self.fg.scheduler.main {
            if !main.execution.slice.cleanup(
                &mut self.vm,
                budget,
                now,
                "unexpected cancellation outcome",
            )? {
                return Ok(());
            }
            self.fg.scheduler.set_main(None);
        } else {
            return Ok(());
        }
        Ok(())
    }
}
