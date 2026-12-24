//! Task completion, cancellation and scheduling ownership.
use super::*;

impl TaskState {
    // Charge stack capacity before opening root windows. Restore reuses the
    // captured windows instead of opening and discarding fresh ones per task.
    pub(super) fn allocate(
        usage: &HeapBudgetUsage,
        limits: VmLimits,
        roots: impl FnOnce() -> Result<(RootRangeToken, RootRangeToken), VmError>,
    ) -> Result<Self, VmError> {
        let frames = ChargedVec::new(usage, limits.max_frames as usize)?;
        let unwinds = ChargedVec::new(usage, limits.max_unwinds as usize)?;
        let caught = ChargedVec::new(usage, limits.max_unwinds as usize)?;
        let equality_cursors = ChargedVec::new(usage, limits.max_unwinds as usize)?;
        let (equality_roots, delivery) = roots()?;
        Ok(Self {
            stack: Vec::with_capacity(64),
            open: Vec::new(),
            frames,
            unwinds,
            caught,
            equality_cursors,
            equality_roots,
            delivery,
            identity: None,
            terminal: None,
            cancellation: Cancellation::None,
            fault_build: None,
            blocked: None,
            abort_equality: false,
            model_copy: None,
        })
    }

    pub(super) fn pooled(
        heap: &mut Heap,
        slots: &mut FrameSlots,
        limits: VmLimits,
    ) -> Result<Self, VmError> {
        Self::allocate(&heap.budget_usage(), limits, || {
            let owner = RootOwner(u64::MAX);
            let work = slots.open(heap, owner, RootKind::Work, limits.max_unwinds * 2)?;
            match slots.open(heap, owner, RootKind::Delivery, 2) {
                Ok(delivery) => Ok((work, delivery)),
                Err(error) => {
                    slots.release(heap, work)?;
                    Err(error.into())
                }
            }
        })
    }
}

impl Retirement {
    pub(super) fn boundary(self) -> Option<FrameId> {
        match self {
            Self::Task => None,
            Self::CancelCallback(frame) | Self::ReturnCallback(frame) => Some(frame),
        }
    }

    fn removes(self, frame: FrameId) -> bool {
        self.boundary().is_none_or(|boundary| frame.0 > boundary.0)
    }
}

impl Vm {
    // While selected the slot is empty. Replacing the selection parks its
    // previous occupant at the same logical index, keeping all task IDs stable.
    fn select_slot(&mut self, slot: usize) {
        if slot == self.active_slot {
            return;
        }
        let next = self.tasks.data[slot].take().expect("unselected task slot");
        self.tasks.data[self.active_slot] = Some(std::mem::replace(&mut self.active, next));
        self.active_slot = slot;
    }

    pub(super) fn task_at(&self, slot: usize) -> Option<&TaskState> {
        Some(self.tasks.data.get(slot)?.as_ref().unwrap_or(&self.active))
    }

    pub(super) fn task(&self, id: TaskId) -> Result<&TaskState, VmError> {
        if self.active.identity.is_some_and(|task| task.id == id) {
            return Ok(&self.active);
        }
        self.tasks.data[self.task_slot(id)?]
            .as_ref()
            .ok_or(VmError::UnknownTask)
    }

    pub(super) fn select_task(&mut self, id: TaskId) -> Result<(), VmError> {
        if self.active.identity.is_none_or(|task| task.id != id) {
            self.select_slot(self.task_slot(id)?);
        }
        Ok(())
    }
    fn task_slot(&self, id: TaskId) -> Result<usize, VmError> {
        if id.heap != self.heap.id() || id.epoch != self.heap.epoch() {
            return Err(VmError::UnknownTask);
        }
        let index = self
            .task_index
            .data
            .binary_search_by_key(&id.serial, |&(serial, _)| serial)
            .map_err(|_| VmError::UnknownTask)?;
        Ok(self.task_index.data[index].1)
    }

    /// Create a task for a function with no captures. Execution starts on its
    /// first `run_slice` under the supplied owner and calling context.
    pub fn start(
        &mut self,
        function: FunctionId,
        args: &[Value],
        owner: RootOwner,
        context: Context,
    ) -> Result<TaskId, VmError> {
        self.start_task(function, None, args, owner, context, |_| Ok(()))
    }

    /// Create a task that invokes the closure with its captured environment
    /// and the supplied arguments when first scheduled.
    pub fn start_closure(
        &mut self,
        closure: Value,
        args: &[Value],
        owner: RootOwner,
        context: Context,
    ) -> Result<TaskId, VmError> {
        let function = self.closure_function(closure)?;
        self.start_task(function, Some(closure), args, owner, context, |_| Ok(()))
    }

    // No task becomes externally addressable until its entire entry frame and
    // any observer roots have been installed. The serial still identifies the
    // private frame windows during preparation.
    pub(super) fn start_task(
        &mut self,
        function: FunctionId,
        closure: Option<Value>,
        args: &[Value],
        owner: RootOwner,
        context: Context,
        prepare: impl FnOnce(&mut Self) -> Result<(), VmError>,
    ) -> Result<TaskId, VmError> {
        if function.index() >= self.program.package().functions.len()
            || args.len() > self.limits.max_arguments as usize
            || owner == RootOwner(u64::MAX)
        {
            return Err(VmError::Limit);
        }
        let function_info = &self.program.package().functions[function.index()];
        if !function_info.captures.is_empty() && closure.is_none() {
            return Err(VmError::Contract("entry requires closure environment"));
        }
        for &value in args {
            self.heap.root_insertion_barrier(value)?;
        }
        let id = TaskId {
            heap: self.heap.id(),
            epoch: self.heap.epoch(),
            serial: self.serial()?,
        };
        let slot = if self.task_index.data.len() == self.tasks.data.len() {
            self.grow_task_pool()?
        } else {
            self.slots.reserve_task(&mut self.heap, 0)?;
            if self.active.identity.is_none() {
                self.active_slot
            } else {
                self.tasks
                    .data
                    .iter()
                    .position(|state| state.as_ref().is_some_and(|task| task.identity.is_none()))
                    .expect("unoccupied slot in task pool")
            }
        };
        self.select_slot(slot);
        debug_assert!(self.active.frames.data.is_empty());
        self.active.identity = Some(TaskIdentity { id, owner });
        if let Err(error) = self.push_entry(function, closure, args, context, prepare) {
            self.active.identity = None;
            return Err(error);
        }
        debug_assert_eq!(self.active.frames.data.len(), 1);
        self.task_index.data.push((id.serial, slot));
        Ok(id)
    }

    fn grow_task_pool(&mut self) -> Result<usize, VmError> {
        let slot = self.tasks.data.len();
        if slot >= self.limits.max_tasks as usize {
            return Err(VmError::Limit);
        }
        let usage = self.heap.budget_usage();
        let capacity = slot.saturating_mul(2).min(self.limits.max_tasks as usize);
        // Either allocation can fail independently. Keep a successfully grown
        // buffer charged for the next attempt and account for old/new overlap.
        if slot == self.tasks.data.capacity() {
            let mut next = ChargedVec::new(&usage, capacity)?;
            next.data.append(&mut self.tasks.data);
            self.tasks = next;
        }
        if slot == self.task_index.data.capacity() {
            let mut next = ChargedVec::new(&usage, capacity)?;
            next.data.append(&mut self.task_index.data);
            self.task_index = next;
        }
        let roots = (self.limits.max_unwinds * 2)
            .checked_add(2)
            .ok_or(VmError::Limit)?;
        self.slots.reserve_task(&mut self.heap, roots)?;
        let task = TaskState::pooled(&mut self.heap, &mut self.slots, self.limits)?;
        self.tasks.data.push(Some(task));
        Ok(slot)
    }

    fn recycle_task(&mut self) {
        debug_assert!(self.active.frames.data.is_empty());
        debug_assert!(self.active.unwinds.data.is_empty());
        debug_assert!(self.active.caught.data.is_empty());
        debug_assert!(self.active.equality_cursors.data.is_empty());
        debug_assert!(self.active.model_copy.is_none());
        let task = self.active.identity.take().expect("active task");
        let index = self
            .task_index
            .data
            .binary_search_by_key(&task.id.serial, |&(serial, _)| serial)
            .expect("live task identity is indexed");
        self.task_index.data.remove(index);
        self.active.cancellation = Cancellation::None;
        self.active.terminal = None;
        debug_assert!(self.active.open.is_empty());
        self.active.stack.clear();
    }

    /// Deliver a result to the task suspended on this wait. A stale or already
    /// completed wait is rejected. The task resumes on its next slice.
    pub fn complete(&mut self, wait: WaitId, result: Completion) -> Result<(), VmError> {
        self.select_task(wait.task)
            .map_err(|_| VmError::InvalidWait)?;
        let native = *self
            .active
            .waiting_frame(wait)
            .ok_or(VmError::InvalidWait)?;
        self.complete_native(native, result)?;
        self.wait_revision = self.wait_revision.wrapping_add(1);
        Ok(())
    }
    pub fn delivery_value(&self, id: DeliveryId) -> Result<Value, VmError> {
        self.delivery_check(id)?;
        self.value(self.task(id.task)?.delivery, 0)
    }
    pub fn delivery_cause(&self, id: DeliveryId) -> Result<Option<Value>, VmError> {
        let Some(info) = self.delivery_fault(id)? else {
            return Ok(None);
        };
        Ok(self
            .heap
            .fault_causes(info.id)?
            .next(&self.heap)?
            .map(|c| c.value))
    }
    pub fn delivery_fault(&self, id: DeliveryId) -> Result<Option<FaultInfo>, VmError> {
        let t = self.delivery_check(id)?;
        t.fault
            .and_then(|s| s.fault)
            .map(|f| self.heap.fault_info(f).map_err(VmError::from))
            .transpose()
    }
    pub fn take_fault_delivery(
        &mut self,
        id: DeliveryId,
        owner: RootOwner,
    ) -> Result<FaultRoot, VmError> {
        let info = self.delivery_fault(id)?.ok_or(VmError::InvalidDelivery)?;
        let root = self.heap.retain_fault(owner, info.id)?;
        self.discard_delivery(id)?;
        Ok(root)
    }
    pub fn copy_delivery_value_to_root(
        &mut self,
        id: DeliveryId,
        target: RootToken,
    ) -> Result<(), VmError> {
        let value = self.delivery_value(id)?;
        self.heap.set_root(target, value)?;
        Ok(())
    }
    pub(super) fn delivery_check(&self, id: DeliveryId) -> Result<Terminal, VmError> {
        self.task(id.task)
            .map_err(|_| VmError::InvalidDelivery)?
            .terminal
            .filter(|t| t.id == id)
            .ok_or(VmError::InvalidDelivery)
    }
    pub fn take_delivery_root(&mut self, id: DeliveryId, target: RootToken) -> Result<(), VmError> {
        if self.delivery_check(id)?.fault.is_some() {
            return Err(VmError::Contract(
                "use take_fault_delivery or copy_delivery_value_to_root",
            ));
        }
        let v = self.delivery_value(id)?;
        self.heap.set_root(target, v)?;
        self.discard_delivery(id)
    }
    pub fn discard_delivery(&mut self, id: DeliveryId) -> Result<(), VmError> {
        self.delivery_check(id)?;
        self.select_task(id.task)?;
        self.clear(self.active.delivery, 0)?;
        self.clear(self.active.delivery, 1)?;
        self.recycle_task();
        Ok(())
    }
    /// Invalidate this task's tickets immediately and schedule budgeted frame cleanup.
    /// Independently retained host roots remain the host's responsibility.
    pub fn cancel_task(&mut self, task: TaskId) -> Result<(), VmError> {
        self.select_task(task)?;
        self.retire(Retirement::Task)
    }
    /// Revoke a native callback's inner frames while retaining its continuation.
    /// Tickets and waits become invalid immediately; slices reclaim the frames
    /// before returning `CallbackCancelled` to the named native frame.
    pub fn cancel_host_callback(&mut self, task: TaskId, frame: FrameId) -> Result<bool, VmError> {
        self.retire_host_callback(task, frame, None)
    }
    /// Finish a native callback region with `value`, skipping its inner handlers.
    /// Tickets and waits become invalid immediately; slices reclaim inner frames
    /// before resuming the native continuation with `CallbackReturned`. The value
    /// stays in that frame's existing resume root through GC and snapshots.
    /// Return false when the frame has ended or an earlier retirement request
    /// already covers it. An outer request supersedes an inner request.
    pub fn finish_host_callback(
        &mut self,
        task: TaskId,
        frame: FrameId,
        value: Value,
    ) -> Result<bool, VmError> {
        self.retire_host_callback(task, frame, Some(value))
    }
    fn retire_host_callback(
        &mut self,
        task: TaskId,
        frame: FrameId,
        value: Option<Value>,
    ) -> Result<bool, VmError> {
        self.select_task(task)?;
        if let Cancellation::Retire(pending) = self.active.cancellation
            && pending.boundary().is_none_or(|outer| outer.0 <= frame.0)
        {
            return Ok(false);
        }
        let Some(native) = self
            .active
            .frames
            .data
            .iter()
            .find_map(|candidate| match candidate {
                Frame::Native(n) if n.id == frame && n.continuation_active => Some(*n),
                _ => None,
            })
        else {
            return Ok(false);
        };
        let target = match value {
            Some(value) => {
                self.put(native.roots, 0, value)?;
                Retirement::ReturnCallback(frame)
            }
            None => Retirement::CancelCallback(frame),
        };
        self.retire(target)?;
        Ok(true)
    }

    fn retire(&mut self, target: Retirement) -> Result<(), VmError> {
        let previous =
            std::mem::replace(&mut self.active.cancellation, Cancellation::Retire(target));
        if matches!(previous, Cancellation::Retire(_)) {
            // Expanding retirement to an outer frame or the entire task
            // doesn't invalidate the same host waits a second time.
            return Ok(());
        }
        self.wait_revision = self.wait_revision.wrapping_add(1);
        self.active.fault_build = None;
        self.active.blocked = None;
        self.active.abort_equality = false;
        self.active.terminal = None;
        self.clear(self.active.delivery, 0)?;
        self.clear(self.active.delivery, 1)
    }

    // One charged cleanup operation per driver iteration. A callback stops at
    // its own continuation. A full cancellation also relinquishes the slot.
    pub(super) fn retire_step(
        &mut self,
        target: Retirement,
        meter: &mut Meter,
    ) -> Result<bool, VmError> {
        if self
            .active
            .caught
            .data
            .last()
            .is_some_and(|caught| target.removes(caught.frame))
        {
            if !meter.take(0, 1, 0) {
                return Ok(false);
            }
            self.active.caught.data.pop();
            return Ok(true);
        }
        if !self.active.equality_cursors.data.is_empty() {
            if !meter.take(0, 1, 0) {
                return Ok(false);
            }
            let depth = self.active.equality_cursors.data.len() as u32 - 1;
            self.clear(self.active.equality_roots, depth * 2)?;
            self.clear(self.active.equality_roots, depth * 2 + 1)?;
            self.active.equality_cursors.data.pop();
            return Ok(true);
        }
        if let Some(unwind) = self.active.unwinds.data.last().copied()
            && target.removes(unwind.frame)
        {
            if !meter.take(0, self.release_cost(1), 0) {
                return Ok(false);
            }
            self.slots.release(&mut self.heap, unwind.value)?;
            self.active.unwinds.data.pop();
            return Ok(true);
        }
        let Some(frame) = self.active.frames.data.last().copied() else {
            debug_assert!(matches!(target, Retirement::Task));
            self.recycle_task();
            return Err(VmError::Idle);
        };
        if target.boundary() == Some(frame.id()) {
            if !meter.take(0, 4, 0) {
                return Ok(false);
            }
            let Frame::Native(mut native) = frame else {
                unreachable!("callback boundary is a native frame")
            };
            let input = match target {
                Retirement::ReturnCallback(_) => NativeInput::CallbackReturned,
                Retirement::CancelCallback(_) => {
                    self.put(native.roots, 0, Value::NULL)?;
                    NativeInput::CallbackCancelled
                }
                Retirement::Task => unreachable!("whole-task retirement has no boundary"),
            };
            self.clear_native_pending(native.roots)?;
            native.callback_fault = None;
            native.pending_fault = None;
            native.phase = NativePhase::Resume(input);
            *self.active.frames.data.last_mut().unwrap() = Frame::Native(native);
            self.active.cancellation = Cancellation::None;
            return Ok(true);
        }
        let work = match frame {
            Frame::Script(s) => self.release_cost(4) + self.upvalue_work(&s),
            Frame::Native(native) => self.release_cost(native.root_count()),
        };
        if !meter.take(0, work, 0) {
            return Ok(false);
        }
        self.release_frame(&frame)?;
        self.active.frames.data.pop();
        Ok(true)
    }

    /// Hard-cancel every matching task; subsequent slices reclaim task-owned state.
    /// Idle means no matching task, not that the owner's resources are retired.
    /// The host must reject new work for a revoked owner and separately release
    /// its host roots (individually or with Heap::release_owner_step) and resources.
    pub fn cancel(&mut self, owner: RootOwner) -> Result<(), VmError> {
        let mut found = false;
        for slot in 0..self.tasks.data.len() {
            let task = self.task_at(slot).expect("pooled task");
            if task.identity.is_some_and(|task| task.owner == owner) {
                self.select_slot(slot);
                self.retire(Retirement::Task)?;
                found = true;
            }
        }
        if found { Ok(()) } else { Err(VmError::Idle) }
    }
    pub fn pooled_root_ranges(&self) -> u32 {
        2 + 2 * self.tasks.data.len() as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vm(limits: VmLimits) -> Vm {
        Vm::load(
            verify(fixtures::helper_native(), Limits::default()).unwrap(),
            super::super::review_tests::echo_registry(),
            limits,
            SessionEpoch(17),
        )
        .unwrap()
    }

    #[test]
    fn identity_index_tracks_selection_cancellation_and_reused_slots() {
        let mut vm = vm(VmLimits::default());
        let mut tasks = Vec::new();
        for _ in 0..32 {
            tasks.push(
                vm.start(FunctionId(0), &[], RootOwner(1), Context::Ordinary)
                    .unwrap(),
            );
        }
        let slots = vm.tasks.data.len();
        let capacity = vm.task_index.data.capacity();
        assert_eq!(vm.task_index.data.len(), 32);
        assert_eq!(
            vm.task_index.bytes(),
            (capacity * std::mem::size_of::<(u64, usize)>()) as u64
        );
        for &task in tasks.iter().rev() {
            vm.select_task(task).unwrap();
            assert_eq!(vm.task(task).unwrap().identity.unwrap().id, task);
        }
        for &task in tasks.iter().step_by(2) {
            vm.cancel_task(task).unwrap();
            assert!(matches!(
                vm.run_slice(task, SliceBudget::default(), || 0),
                Err(VmError::Idle)
            ));
            assert!(matches!(vm.task(task), Err(VmError::UnknownTask)));
            let replacement = vm
                .start(FunctionId(0), &[], RootOwner(1), Context::Ordinary)
                .unwrap();
            assert_eq!(
                vm.task(replacement).unwrap().identity.unwrap().id,
                replacement
            );
            assert!(matches!(vm.select_task(task), Err(VmError::UnknownTask)));
        }
        assert_eq!(vm.tasks.data.len(), slots);
        assert_eq!(vm.task_index.data.capacity(), capacity);
        assert_eq!(vm.task_index.data.len(), 32);
    }

    #[test]
    fn failed_start_releases_its_index_entry() {
        let mut vm = vm(VmLimits::default());
        vm.limits.max_frames = 0;
        assert!(
            vm.start(FunctionId(0), &[], RootOwner(1), Context::Ordinary)
                .is_err()
        );
        assert!(vm.task_index.data.is_empty());
        assert!(vm.is_idle());
    }

    #[test]
    fn receiver_failure_after_opening_all_windows_leaves_the_slot_reusable() {
        let mut vm = vm(VmLimits {
            max_tasks: 1,
            ..Default::default()
        });
        // The entry has no parameter window space for a prebound receiver.
        let entry = vm
            .heap
            .alloc_record(
                ObjectKind::Closure,
                &[Value::int(0), Value::int(1), Value::int(0)],
            )
            .unwrap();
        let receiver = vm
            .heap
            .alloc_record(
                ObjectKind::Instance,
                &[
                    Value::NULL,
                    Value::int(crate::class::State::Ready as i64),
                    Value::NULL,
                ],
            )
            .unwrap();
        let bound = vm
            .heap
            .alloc_record(ObjectKind::BoundScript, &[entry, receiver, Value::NULL])
            .unwrap();
        assert!(matches!(
            vm.start_closure(bound, &[], RootOwner(1), Context::Ordinary),
            Err(VmError::Heap(HeapError::OutOfBounds))
        ));
        assert!(vm.is_idle());
        assert_eq!(vm.slots.stats().active_ranges, vm.pooled_root_ranges());
        vm.start_closure(entry, &[], RootOwner(2), Context::Ordinary)
            .unwrap();
    }
}
