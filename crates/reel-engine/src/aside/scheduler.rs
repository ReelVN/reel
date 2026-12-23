//! Ordinary tasks keep the same turn across budget slices. Only script
//! boundaries rotate the queue. Derived work settles between ordinary turns.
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

struct MainTask {
    execution: OrdinaryTask,
    // A story interaction can only belong to this main task. Callbacks may
    // still issue independent host calls while the story waits.
    interaction: Option<PendingInteraction>,
}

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
    result_root: Option<RootToken>,
    handoff: HostHandoff,
    command: Option<Command>,
    batch_open: bool,
    ordinary_step_executed: bool,
    derived: Option<TaskSlice>,
    callbacks: VecDeque<Callback>,
    // Slot zero always belongs to main, even while it is absent.
    cursor: usize,
    blocked_revision: Option<u64>,
    checked_lifetimes: Option<(u64, u64, u64)>,
    #[cfg(test)]
    pub(super) lifetime_checks: u64,
}

impl Scheduler {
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

    pub(super) fn callbacks_need_lifetime_check(&self, host: u64, stage: u64) -> bool {
        !self.callbacks.is_empty()
            && self
                .checked_lifetimes
                .is_none_or(|(checked_host, checked_stage, _)| {
                    checked_host != host || checked_stage != stage
                })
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
        session: &mut Session,
        owner: OwnerHandle,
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
        self.result_root = None;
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

    pub(super) fn reconnect_main_wait(&mut self, vm: &Vm, ticket: HostTicket) {
        let main = self.main.as_mut().expect("restored point belongs to main");
        debug_assert_eq!(main.execution.slice.id, ticket.task);
        let wait = ticket.wait_id();
        main.execution.wait = vm.wait_is_pending(wait).then_some(wait);
    }

    pub(super) fn start_callback(
        &mut self,
        vm: &mut Vm,
        session: &mut Session,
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

enum MainEntry {
    Function(FunctionId),
    Root(Option<Value>),
}

impl SessionVm {
    /// The work requested shutdown; the embedding host owns cleanup and its window.
    pub fn exit_requested(&self) -> bool {
        matches!(self.scheduler.command, Some(Command::Exit))
    }

    /// A validated entry in this program. The host replaces the session before
    /// executing any more script and reruns the module initializer first.
    pub fn start_requested(&self) -> Option<source::StoryFunction> {
        match self.scheduler.command {
            Some(Command::Start(entry)) => Some(entry),
            _ => None,
        }
    }

    /// Whether the latest scheduler step executed ordinary task VM instructions.
    /// Reactive evaluation, maintenance and host-only continuation dispatch return
    /// false. Both [`Self::step`] and [`Self::step_reactive`] clear this transient
    /// result on entry; restoration starts false.
    pub fn ordinary_step_executed(&self) -> bool {
        self.scheduler.ordinary_step_executed
    }

    /// Current story task, including while waiting for its delivery to be consumed.
    pub fn task(&self) -> Option<TaskId> {
        self.scheduler.task_id()
    }

    /// Start the selected entry without arguments.
    pub fn start(&mut self, session: &Session, entry: FunctionId) -> Result<TaskId, AdapterError> {
        self.start_main(session, MainEntry::Function(entry))
    }

    /// Start the current declared Root. A loaded State follows the same argument
    /// binding and type checks as a normal script call.
    pub fn start_root(
        &mut self,
        session: &Session,
        saved: Option<Value>,
    ) -> Result<TaskId, AdapterError> {
        self.start_main(session, MainEntry::Root(saved))
    }

    fn start_main(&mut self, session: &Session, entry: MainEntry) -> Result<TaskId, AdapterError> {
        self.live(session)?;
        if self.scheduler.main_occupied() {
            return Err(AdapterError::Input("main task already occupied"));
        }
        let (function, state) = match entry {
            MainEntry::Function(function) => (function, None),
            MainEntry::Root(state) => {
                let root = self
                    .resume
                    .table()
                    .root
                    .as_ref()
                    .ok_or(AdapterError::Input("story has no declared Root"))?;
                (root.function, state)
            }
        };
        let task = self.vm.start(
            function,
            state.as_slice(),
            self.root_owner,
            Context::Ordinary,
        )?;
        self.scheduler.set_main(Some(task));
        Ok(task)
    }

    /// Whether the main story task can resume without an outstanding wait.
    /// Reactive work and callback tasks are reported by `has_runnable_tasks`.
    pub fn main_task_runnable(&self) -> bool {
        self.phase.active() && self.scheduler.can_run() && self.scheduler.main_runnable(&self.vm)
    }

    /// Whether the scheduler has local work that can advance without an external wake.
    pub fn has_runnable_tasks(&self) -> bool {
        if !self.phase.active() || !self.scheduler.can_run() {
            return false;
        }
        // Host clock turns drive `activities.pending()` through `activities_pending()`
        // and `advance_time()`. `step()` still drains it defensively if invoked directly.
        !self.reactive_settled()
            || self.scopes_pending()
            || self.transitions_pending()
            || self.transitions.pending(self.activities.time())
            || self.particles.needs_work(self.stage.retirement_revision)
            || self
                .results
                .needs_work(self.stage.scene.revision(), self.stage.retirement_revision)
            || self.scheduler.ticket().is_some()
            || self.scheduler.callbacks_need_lifetime_check(
                self.vm.heap().host_retirement_revision(),
                self.stage.retirement_revision,
            )
            || self.scheduler.next_slot(&self.vm).is_some()
    }

    /// Whether callbacks, presentation, or host services keep the session
    /// alive after the main task ends, including while waiting for input.
    pub fn has_live_work(&self) -> bool {
        !self.reactive_settled()
            || !self.scheduler.callbacks.is_empty()
            || self.activities.has_active()
            || self.particles.has_active()
            || self.media.active()
            || self.requests.active()
            || self.transitions.active()
            || self.stage.has_handlers()
    }

    pub(super) fn task_owner(&self, session: &Session, task: TaskId) -> Option<RootOwner> {
        if self.task() == Some(task) || self.scheduler.derived() == Some(task) {
            return Some(self.root_owner);
        }
        self.scheduler
            .callback(task)
            .filter(|callback| {
                !callback.cancelling()
                    && session.is_owner_live(callback.owner)
                    && callback.lifetime_live(self.vm.heap(), &self.stage)
            })
            .map(|callback| RootOwner(callback.owner.owner_id().0))
    }

    pub(super) fn default_activity_owner(&self, task: TaskId) -> Result<Value, AdapterError> {
        if let Some(scope) = self.current_scope(task)? {
            return Ok(scope);
        }
        let Some(callback) = self.scheduler.callback(task) else {
            return Ok(Value::NULL);
        };
        match callback.target {
            CallbackLifetime::Result(root) => {
                results::owner(self.vm.heap(), self.vm.heap().root_value(root)?)
            }
            CallbackLifetime::Node(node) => self.stage.value(self.vm.heap(), node),
        }
    }

    pub(super) fn cancel_result_task(
        &mut self,
        session: &mut Session,
        object: Value,
    ) -> Result<(), AdapterError> {
        let index = self
            .scheduler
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
        self.cancel_callback(session, index)
    }

    fn cancel_callback(&mut self, session: &mut Session, index: usize) -> Result<(), AdapterError> {
        let callback = &self.scheduler.callbacks[index];
        if callback.cancelling() {
            return Ok(());
        }
        let task = callback.execution.slice.id;
        self.cancel_task_regions(session, task)?;
        let callback = &mut self.scheduler.callbacks[index];
        callback.state = CallbackState::Active;
        callback.execution.slice.reset_retries();
        // A spawned task keeps its result root through cancellation. Readers
        // observe the final cancellation only after the task's frames retire.
        if let CallbackLifetime::Result(root) = callback.target {
            let object = self.vm.heap().root_value(root)?;
            results::cancelling(self.vm.heap_mut(), object)?;
        }
        session.revoke_owner_with_retirement(
            callback.owner,
            OwnerRetirementRequirements {
                tasks_pending: true,
                ..Default::default()
            },
        )?;
        self.activities.cancel_native(self.vm.heap_mut(), task)?;
        self.vm.cancel_task(task)?;
        self.results.changed();
        callback.state = CallbackState::Cancelling;
        callback.execution.wait = None;
        self.scheduler.retire_issued(self.vm.heap_mut(), task)
    }

    fn retire_callback(&mut self, session: &mut Session, index: usize) -> Result<(), AdapterError> {
        // Keep the callback and its independent result root reachable if
        // publishing cancellation fails and shutdown needs another turn.
        let callback = &self.scheduler.callbacks[index];
        match callback.target {
            CallbackLifetime::Node(node) => self
                .stage
                .retire_text_operation(node, callback.execution.slice.id),
            CallbackLifetime::Result(root) => {
                if callback.cancelling() {
                    let object = self.vm.heap().root_value(root)?;
                    results::finish_task(
                        self.vm.heap_mut(),
                        object,
                        results::TaskResult::Cancelled,
                    )?;
                    self.results.changed();
                }
                self.vm.heap_mut().release_root(root)?;
            }
        }
        if callback.cancelling() {
            session.confirm_owner_task_cleanup(callback.owner)?;
        } else {
            session.revoke_owner(callback.owner)?;
        }
        self.scheduler.remove_callback(index);
        Ok(())
    }

    fn maintain_callbacks(&mut self, session: &mut Session) -> Result<(), AdapterError> {
        let lifetimes = (
            self.vm.heap().host_retirement_revision(),
            self.stage.retirement_revision,
            session.owner_revocation_revision(),
        );
        if self.scheduler.checked_lifetimes == Some(lifetimes) {
            return Ok(());
        }
        for index in 0..self.scheduler.callbacks.len() {
            #[cfg(test)]
            {
                self.scheduler.lifetime_checks += 1;
            }
            let callback = &self.scheduler.callbacks[index];
            if !callback.lifetime_live(self.vm.heap(), &self.stage)
                || !session.is_owner_live(callback.owner)
            {
                self.cancel_callback(session, index)?;
            }
        }
        // Cancellation may retire another owner; the next entry observes it.
        self.scheduler.checked_lifetimes = Some(lifetimes);
        Ok(())
    }

    /// Preserve BudgetYield and ResourceBlocked verbatim; neither is terminal.
    /// Pending input is routed before the next slice, never to vm.task_id().
    /// The host polls media, localization and asset reads through their explicit
    /// maintenance methods at each host turn and after external wakeups. Native
    /// and derived reentry within that turn only advances local execution work.
    pub fn step(
        &mut self,
        session: &mut Session,
        budget: SessionBudget,
        mut now: impl FnMut() -> u64,
    ) -> Result<SessionStep, AdapterError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::SessionSchedule);
        self.scheduler.ordinary_step_executed = false;
        self.live(session)?;
        if self.scheduler.command.is_some() {
            return Ok(SessionStep::Idle);
        }
        self.narratives
            .maintain_skip_input(session, &self.stage.scene);
        self.sync_effect_reading(session);
        if self.scheduler.batch_closed() && self.reactive_settled() {
            self.sync_auto_condition(session)?;
            self.sync_narrative(session)?;
        }
        self.scheduler
            .deliver_completion(&mut self.vm, session, self.owner)?;
        self.maintain_scopes(session)?;
        self.maintain_transitions(session)?;
        self.maintain_callbacks(session)?;
        self.activities.maintain(&mut self.vm)?;
        self.maintain_particles(64)?;
        if self.particles.needs_work(self.stage.retirement_revision) {
            return Ok(SessionStep::Progress);
        }
        let evaluating = self
            .scheduler
            .derived()
            .map(|task| self.vm.reactive_task_output(task))
            .transpose()?
            .flatten();
        if self.results.maintain(
            &mut self.vm,
            self.stage.scene.revision(),
            self.stage.retirement_revision,
            |heap, result, owner| {
                lists::virtualized::presentation_current(
                    heap,
                    &self.stage,
                    result,
                    owner,
                    evaluating,
                )
            },
        )? {
            return Ok(SessionStep::Progress);
        }
        if self.activities.pending() {
            self.activities.drain(&mut self.vm, 64)?;
            return Ok(SessionStep::Progress);
        }
        if self.transitions.pending(self.activities.time()) {
            self.advance_transitions(64)?;
            return Ok(SessionStep::Progress);
        }
        if let Some(progress) = self.poll_reactive(session, budget, &mut now)? {
            return Ok(progress);
        }
        self.step_ordinary(session, budget, now)
    }

    fn step_ordinary(
        &mut self,
        session: &mut Session,
        budget: SessionBudget,
        now: impl FnMut() -> u64,
    ) -> Result<SessionStep, AdapterError> {
        let Some((selected, callback)) = self.scheduler.select(&self.vm) else {
            return Ok(self
                .scheduler
                .main_wait()
                .map(|wait| SessionStep::Vm(RunOutcome::Waiting(wait)))
                .unwrap_or(SessionStep::Idle));
        };
        self.stage.record_change(stage::ProjectionOrigin::Authored);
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
        self.scheduler.ordinary_step_executed = slices != before && usage.instructions != 0;
        let outcome = match (outcome, callback) {
            (Ok(outcome), _) => outcome,
            (Err(VmError::Idle), Some(index)) if self.scheduler.callbacks[index].cancelling() => {
                self.media.finish_batch(task, false);
                self.scheduler.cursor += 1;
                self.retire_callback(session, index)?;
                self.scheduler.batch_open = false;
                self.sync_narrative(session)?;
                self.activities.after_script();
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
            self.finish_script_batch(session, task, !matches!(outcome, RunOutcome::Fault(_)))?;
            // A budget slice yields to the host, not to another script task.
            self.scheduler.cursor += 1;
        }

        if let RunOutcome::Returned(delivery) | RunOutcome::Fault(delivery) = outcome
            && let Some(index) = callback
            && self.consume_callback_delivery(
                session,
                index,
                delivery,
                matches!(outcome, RunOutcome::Fault(_)),
            )?
        {
            return Ok(SessionStep::Progress);
        }
        Ok(self.scheduler.publish(outcome))
    }

    // Faults in unobserved node handlers propagate to the host. Spawn and
    // page results capture faults for their consumers, just like return values.
    fn consume_callback_delivery(
        &mut self,
        session: &mut Session,
        index: usize,
        delivery: DeliveryId,
        faulted: bool,
    ) -> Result<bool, AdapterError> {
        match self.scheduler.callbacks[index].target {
            CallbackLifetime::Node(_) if faulted => return Ok(false),
            CallbackLifetime::Node(_) => {}
            CallbackLifetime::Result(root) => {
                let object = self.vm.heap().root_value(root)?;
                let result = match self.vm.delivery_fault(delivery)? {
                    Some(fault) => results::TaskResult::Faulted(fault.as_value()),
                    None => results::TaskResult::Returned(self.vm.delivery_value(delivery)?),
                };
                results::finish_task(self.vm.heap_mut(), object, result)?;
                self.results.changed();
            }
        }
        self.vm.discard_delivery(delivery)?;
        self.retire_callback(session, index)?;
        Ok(true)
    }

    pub(super) fn finish_script_batch(
        &mut self,
        session: &Session,
        task: TaskId,
        commit: bool,
    ) -> Result<(), AdapterError> {
        self.media.finish_batch(task, commit);
        self.scheduler.batch_open = false;
        self.sync_narrative(session)?;
        self.activities.after_script();
        Ok(())
    }

    /// Request one GC retry for the capacity block just returned by `step` or
    /// `step_reactive`. Finish the active collection before scheduling more work.
    pub fn begin_collection_for_block(
        &mut self,
        blocked: ResourceBlocked,
    ) -> Result<CollectionRetry, AdapterError> {
        // Hard blocks retain the selected turn. Check the identity before
        // assigning the retry, even if a callback was removed in the meantime.
        let scheduler = &mut self.scheduler;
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

    /// Rebuild only derived presentation values. A pending derived ticket is
    /// returned again. An ordinary host call blocks this path with `Some(Idle)`
    /// until its caller dispatches it through the ordinary scheduler. Exit and
    /// restart requests also block work until the host replaces the session.
    pub fn step_reactive(
        &mut self,
        session: &Session,
        budget: SessionBudget,
        now: impl FnMut() -> u64,
    ) -> Result<Option<SessionStep>, AdapterError> {
        self.scheduler.ordinary_step_executed = false;
        self.live(session)?;
        if self.scheduler.command.is_some() {
            return Ok(Some(SessionStep::Idle));
        }
        if let Some(ticket) = self.scheduler.ticket()
            && self.scheduler.derived() != Some(ticket.task)
        {
            return Ok(Some(SessionStep::Idle));
        }
        self.poll_reactive(session, budget, now)
    }

    fn poll_reactive(
        &mut self,
        session: &Session,
        budget: SessionBudget,
        now: impl FnMut() -> u64,
    ) -> Result<Option<SessionStep>, AdapterError> {
        if let Some(ticket) = self.scheduler.ticket() {
            return Ok(Some(SessionStep::Vm(RunOutcome::HostCall(ticket))));
        }
        if self.scheduler.delivery().is_some() {
            return Err(AdapterError::Input("delivery not retired"));
        }
        if self.scheduler.batch_closed()
            && self.scheduler.derived.is_none()
            && let Some(output) = self.vm.heap_mut().next_derived()?
        {
            let task = self.vm.start_derived(output, self.root_owner)?;
            self.scheduler.derived = Some(TaskSlice::new(task));
        }
        if let Some(task) = &mut self.scheduler.derived {
            let outcome = task.run(&mut self.vm, budget, now)?;
            if let RunOutcome::Returned(id) = outcome {
                self.vm.discard_delivery(id)?;
                self.scheduler.derived = None;
                self.sync_stage(session)?;
                return Ok(Some(SessionStep::Progress));
            }
            return Ok(Some(self.scheduler.publish(outcome)));
        }
        Ok(None)
    }
}

impl SessionVm {
    /// Consume a successful main-task delivery and retain its value in the
    /// session's result root, replacing any previous return value.
    pub fn retain_return(&mut self, session: &Session) -> Result<Value, AdapterError> {
        self.live(session)?;
        self.scheduler.retain_return(&mut self.vm, self.root_owner)
    }

    /// Release the pending result or fault and retire the task that produced it.
    pub fn discard_delivery(&mut self, session: &mut Session) -> Result<(), AdapterError> {
        self.live(session)?;
        if let Some(index) = self.scheduler.discard_delivery(&mut self.vm)? {
            self.retire_callback(session, index)?;
        }
        Ok(())
    }

    pub(super) fn cancel_session_tasks(
        &mut self,
        session: &mut Session,
    ) -> Result<(), AdapterError> {
        for index in 0..self.scheduler.callbacks.len() {
            self.cancel_callback(session, index)?;
        }
        self.flow.clear(self.vm.heap_mut())?;
        if let Some(task) = self.task() {
            self.cancel_task_regions(session, task)?;
        }
        Ok(())
    }

    // Each callback retires a separate owner. The derived and main tasks
    // share the root owner, which is released after the last task is gone.
    pub(super) fn cleanup_task(
        &mut self,
        session: &mut Session,
        budget: SessionBudget,
        now: impl FnMut() -> u64,
    ) -> Result<(), AdapterError> {
        if let Some(callback) = self.scheduler.callbacks.front_mut() {
            if callback.execution.slice.cleanup(
                &mut self.vm,
                budget,
                now,
                "unexpected callback cancellation outcome",
            )? {
                self.retire_callback(session, 0)?;
            }
            return Ok(());
        }
        if let Some(derived) = &mut self.scheduler.derived {
            if !derived.cleanup(
                &mut self.vm,
                budget,
                now,
                "unexpected derived cancellation outcome",
            )? {
                return Ok(());
            }
            self.scheduler.derived = None;
        } else if let Some(main) = &mut self.scheduler.main {
            if !main.execution.slice.cleanup(
                &mut self.vm,
                budget,
                now,
                "unexpected cancellation outcome",
            )? {
                return Ok(());
            }
            self.scheduler.set_main(None);
        } else {
            return Ok(());
        }
        if !self.scheduler.has_root_tasks() {
            session.confirm_owner_task_cleanup(self.owner)?;
        }
        Ok(())
    }
}
