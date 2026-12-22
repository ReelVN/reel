//! Native admission, producer controls, and independent await subscriptions.
use super::*;

impl Activities {
    pub fn next_tick(&mut self, vm: &mut Vm, ticket: HostTicket) -> Result<(), AdapterError> {
        let clock = vm.host_arguments(ticket)?[0];
        tagged(vm.heap(), clock, ACTIVITY)?;
        if action::kind(
            vm.heap(),
            root_get(vm.heap(), clock, RootSlot::Description)?,
        )? != action::Kind::Clock
        {
            return Err(AdapterError::Input("next requires a clock"));
        }
        if terminal(state(vm.heap(), clock)?) {
            vm.respond(ticket, HostResponse::Error(Self::tick_cancelled()))?;
        } else {
            let ticks = clock_ticks(vm.heap(), clock)?;
            self.waits
                .try_reserve(1)
                .map_err(|_| AdapterError::Allocation)?;
            let wait = ticket.wait_id();
            vm.respond(ticket, HostResponse::Pending(wait))?;
            self.waits.push((wait, clock, Some(ticks)));
            self.deadline_cache.set(None);
            self.waits_dirty = true;
        }
        Ok(())
    }

    fn tick_cancelled() -> aside_vm::NewFault {
        aside_vm::NewFault {
            value: Value::NULL,
            code: aside_vm::FaultCode::core(FaultKind::Cancelled),
            cause: None,
        }
    }

    pub(in crate::aside) fn native_pending(&self) -> bool {
        self.native.is_some()
    }

    pub(in crate::aside) fn begin_run(
        &mut self,
        vm: &mut Vm,
        stage: &StageBinding,
        root_owner: RootOwner,
        task: TaskId,
        launch: Launch,
    ) -> Result<(), AdapterError> {
        let Launch {
            await_native,
            start,
            source,
            owner,
            paused,
            skip,
        } = launch;
        let action = match start {
            Start::Run => source,
            Start::Clock => action::clock(vm.heap_mut(), source)?,
            Start::Wait => action::delay(vm.heap_mut(), source)?,
        };
        let paused = paused
            .as_bool()
            .ok_or(AdapterError::Input("paused must be bool"))?;
        tagged(vm.heap(), action, ACTION)?;
        super::super::scopes::validate_owner(vm.heap(), stage, owner)?;
        let skip_reading = if let Some((policy, reading)) = skip
            && skip_finishes(vm.heap(), policy)?
            && action::duration(vm.heap(), action)?.is_finite()
        {
            Value::int(reading.0 as i64)
        } else {
            Value::NULL
        };
        let native = await_native.ok_or(MISSING_AWAIT)?;
        let heap = vm.heap_mut();
        let graph = heap.alloc_array(&[])?;
        let results = Self::alloc_terminal_results(heap)?;
        let fields = heap.alloc_table()?;
        let clock = action::kind(heap, action)? == action::Kind::Clock;
        if clock {
            init_clock_fields(heap, fields)?;
        }
        let serial = self
            .serial
            .checked_add(1)
            .ok_or(AdapterError::Input("activity identity exhausted"))?;
        self.serial = serial;
        let mut slots = [Value::NULL; RootSlot::SkipReading as usize + 1];
        slots[RootSlot::Tag as usize] = Value::int(ACTIVITY);
        slots[RootSlot::State as usize] = Value::int(if paused {
            State::Paused
        } else {
            State::Running
        } as i64);
        slots[RootSlot::Description as usize] = action;
        slots[RootSlot::Owner as usize] = owner;
        slots[RootSlot::Graph as usize] = graph;
        slots[RootSlot::Results as usize] = results;
        slots[RootSlot::Serial as usize] = Value::int(serial as i64);
        slots[RootSlot::PausedAt as usize] = Value::float(self.time);
        slots[RootSlot::Forcing as usize] = Value::bool(false);
        slots[RootSlot::SkipReading as usize] = skip_reading;
        let activity = alloc_activity_host(heap, fields, &slots, clock)?;
        let root = heap.add_root(root_owner, RootKind::Host, activity)?;
        if let Err(error) = vm.bind_awaitable(activity, native) {
            vm.heap_mut().release_root(root)?;
            return Err(error.into());
        }
        self.native = Some(NativeWork {
            task,
            root,
            phase: NativePhase::Building(graph::Build::new(activity)),
        });
        Ok(())
    }

    pub(in crate::aside) fn begin_command(
        &mut self,
        vm: &mut Vm,
        root_owner: RootOwner,
        task: TaskId,
        activity: Value,
        command: Command,
    ) -> Result<(), AdapterError> {
        tagged(vm.heap(), activity, ACTIVITY)?;
        let old = state(vm.heap(), activity)?;
        // Reject before state, claims, counters or property writes change.
        if command == Command::Finish
            && !terminal(old)
            && action::duration(
                vm.heap(),
                root_get(vm.heap(), activity, RootSlot::Description)?,
            )?
            .is_infinite()
        {
            return Err(AdapterError::Input(
                "continuous activity has no final value; use stop",
            ));
        }
        let root = vm
            .heap_mut()
            .add_root(root_owner, RootKind::Host, activity)?;
        self.native = Some(NativeWork {
            task,
            root,
            phase: NativePhase::Control(command),
        });
        if !terminal(old) {
            match command {
                Command::Pause => {
                    self.set_restored_control_state(vm.heap(), activity, State::Paused)?;
                }
                Command::Resume => {
                    self.set_restored_control_state(vm.heap(), activity, State::Running)?;
                }
                _ => {}
            }
            let heap = vm.heap_mut();
            let scan = match command {
                Command::Pause if old == State::Running => {
                    root_set(
                        heap,
                        activity,
                        RootSlot::State,
                        Value::int(State::Paused as i64),
                    )?;
                    root_set(heap, activity, RootSlot::PausedAt, Value::float(self.time))?;
                    Some(0.)
                }
                Command::Resume if old == State::Paused => {
                    root_set(
                        heap,
                        activity,
                        RootSlot::State,
                        Value::int(State::Running as i64),
                    )?;
                    if let Some(reading) = self.skipping
                        && root_get(heap, activity, RootSlot::SkipReading)?.as_int()
                            == Some(reading.0 as i64)
                    {
                        self.reconciled_hosts = None;
                    }
                    Some(
                        self.time
                            - root_get(heap, activity, RootSlot::PausedAt)?
                                .as_float()
                                .unwrap(),
                    )
                }
                Command::Finish => {
                    if old == State::Paused {
                        root_set(
                            heap,
                            activity,
                            RootSlot::State,
                            Value::int(State::Running as i64),
                        )?;
                    }
                    root_set(heap, activity, RootSlot::Forcing, Value::bool(true))?;
                    Some(0.)
                }
                Command::Stop => {
                    self.begin_cleanup(heap, activity, State::Stopped, None)?;
                    None
                }
                _ => None,
            };
            if let Some(shift) = scan {
                self.control = Some(Control {
                    activity,
                    command,
                    index: 0,
                    shift,
                });
            }
        }
        self.begin_round(self.time);
        Ok(())
    }

    // The request stays rooted through partial graph construction, scheduling,
    // and any failed VM response. Only acceptance transfers its final result.
    pub(in crate::aside) fn advance_native(
        &mut self,
        call: NativeCall<'_>,
        stage: &StageBinding,
        owner: RootOwner,
        budget: u32,
    ) -> Result<NativeDispatch, AdapterError> {
        let vm = &mut *call.vm;
        let operation = self.native.as_mut().expect("admitted activity");
        debug_assert_eq!(operation.task, call.ticket.task);
        let activity = vm.heap().root_value(operation.root)?;
        let mut work = 0;
        if let NativePhase::Building(build) = &mut operation.phase {
            let (done, cost) = build.step(vm.heap_mut(), stage, budget)?;
            work += cost;
            if !done {
                return Ok(NativeDispatch::Decoding { work });
            }
            // Allocate scheduling roots before committing any property takeover.
            let heap = vm.heap_mut();
            if self.jobs.is_none() {
                self.jobs = Some(heap.add_root(owner, RootKind::Host, Value::NULL)?);
            }
            if self.head.is_none() {
                self.head = Some(heap.add_root(owner, RootKind::Host, Value::NULL)?);
            }
            let first = self.first(heap)?;
            root_set(heap, activity, RootSlot::Next, first)?;
            if present(first) {
                root_set(heap, first, RootSlot::Previous, activity)?;
            }
            heap.set_root(self.head.unwrap(), activity)?;
            self.reconciled_hosts = None;
            self.native.as_mut().unwrap().phase = NativePhase::Started;
            if state(heap, activity)? == State::Running {
                self.queue(
                    heap,
                    graph::node(heap, activity, 0)?,
                    graph::Job::Activate,
                    self.time,
                    false,
                )?;
            }
            self.begin_round(self.time);
        }
        let progress = self.drain(vm, budget - work)?;
        work += progress.work;
        if progress.pending {
            return Ok(NativeDispatch::Decoding { work });
        }
        let vm = call.deliver(|vm, ticket| {
            match &self.native.as_ref().unwrap().phase {
                NativePhase::Started if state(vm.heap(), activity)? == State::Failed => {
                    let Completion::Error(error) = Self::response(vm.heap(), activity)? else {
                        unreachable!()
                    };
                    vm.respond(ticket, HostResponse::Error(error))?;
                }
                NativePhase::Control(Command::Await) => self.subscribe(vm, ticket, activity)?,
                NativePhase::Started | NativePhase::Control(_) => {
                    vm.respond(ticket, HostResponse::Ready(activity))?
                }
                NativePhase::Building(_) => unreachable!("unbuilt activity"),
            }
            Ok::<_, AdapterError>(vm)
        })?;
        let operation = self.native.take().unwrap();
        vm.heap_mut().release_root(operation.root)?;
        if self.head.is_none()
            && !present(self.job_head(vm.heap())?)
            && let Some(root) = self.jobs.take()
        {
            vm.heap_mut().release_root(root)?;
        }
        Ok(NativeDispatch::Ready { work })
    }

    pub fn cancel_native(&mut self, heap: &mut Heap, task: TaskId) -> Result<(), AdapterError> {
        if self
            .native
            .as_ref()
            .is_some_and(|operation| operation.task == task)
        {
            let operation = self.native.take().unwrap();
            heap.release_root(operation.root)?;
        }
        // Committed producers and in-progress controls are independently owned;
        // their bounded work continues even if this native caller is cancelled.
        Ok(())
    }

    pub(super) fn alloc_terminal_results(heap: &mut Heap) -> Result<Value, HeapError> {
        let results = heap.alloc_array(&[])?;
        for message in [
            "Completed",
            "Stopped",
            "animated property requires a numeric start value",
        ] {
            let value = heap.alloc_string(message)?;
            heap.array_push(results, value)?;
        }
        Ok(results)
    }

    fn response(heap: &Heap, activity: Value) -> Result<Completion, AdapterError> {
        let status = state(heap, activity)?;
        let results = root_get(heap, activity, RootSlot::Results)?;
        Ok(match status {
            State::Completed => Completion::Ready(heap.sequence_get(results, 0)?),
            State::Stopped => Completion::Ready(heap.sequence_get(results, 1)?),
            State::Cancelled | State::Failed => Completion::Error(aside_vm::NewFault {
                value: if status == State::Failed {
                    heap.sequence_get(results, 2)?
                } else {
                    Value::NULL
                },
                code: aside_vm::FaultCode::core(if status == State::Cancelled {
                    FaultKind::Cancelled
                } else {
                    FaultKind::Type
                }),
                cause: None,
            }),
            State::Running | State::Paused | State::Cleaning => {
                unreachable!("only terminal activities deliver results")
            }
        })
    }

    fn subscribe(
        &mut self,
        vm: &mut Vm,
        ticket: HostTicket,
        activity: Value,
    ) -> Result<(), AdapterError> {
        if terminal(state(vm.heap(), activity)?) {
            match Self::response(vm.heap(), activity)? {
                Completion::Ready(value) => vm.respond(ticket, HostResponse::Ready(value))?,
                Completion::Error(error) => vm.respond(ticket, HostResponse::Error(error))?,
                _ => unreachable!(),
            }
        } else {
            let wait = ticket.wait_id();
            self.waits
                .try_reserve(1)
                .map_err(|_| AdapterError::Allocation)?;
            vm.respond(ticket, HostResponse::Pending(wait))?;
            self.waits.push((wait, activity, None));
            self.waits_dirty = true;
        }
        Ok(())
    }

    /// A native frame roots its awaited value; a cancelled consumer never stops
    /// the shared producer. Deliver only after a complete logical-clock round.
    pub fn maintain(&mut self, vm: &mut Vm) -> Result<bool, AdapterError> {
        if self.round.is_some() {
            return Ok(false);
        }
        if !self.waits_dirty && self.checked_wait_revision == vm.wait_revision() {
            return Ok(false);
        }
        let mut woke = false;
        let mut failure = None;
        #[cfg(test)]
        {
            self.wait_checks += self.waits.len() as u64;
        }
        self.waits.retain(|&(wait, activity, tick)| {
            if failure.is_some() {
                return true;
            }
            if !vm.wait_is_pending(wait) {
                return false;
            }
            match (|| -> Result<bool, AdapterError> {
                let status = state(vm.heap(), activity)?;
                if let Some(tick) = tick {
                    let ticks = clock_ticks(vm.heap(), activity)?;
                    let result = if terminal(status) {
                        Completion::Error(Self::tick_cancelled())
                    } else if ticks > tick {
                        Completion::Ready(Value::int(ticks))
                    } else {
                        return Ok(true);
                    };
                    vm.complete(wait, result)?;
                    woke = true;
                    Ok(false)
                } else if terminal(status) {
                    vm.complete(wait, Self::response(vm.heap(), activity)?)?;
                    woke = true;
                    Ok(false)
                } else {
                    Ok(true)
                }
            })() {
                Ok(keep) => keep,
                Err(error) => {
                    failure = Some(error);
                    true
                }
            }
        });
        if let Some(error) = failure {
            return Err(error);
        }
        self.waits_dirty = false;
        self.checked_wait_revision = vm.wait_revision();
        Ok(woke)
    }

    pub fn revoke(&mut self, heap: &mut Heap) -> Result<(), AdapterError> {
        if let Some(operation) = self.native.take() {
            heap.release_root(operation.root)?;
        }
        for root in [self.head.take(), self.jobs.take()].into_iter().flatten() {
            heap.release_root(root)?;
        }
        self.job_tail = None;
        self.events.clear();
        self.deadline_cache.set(None);
        self.sampling = 0;
        self.drivers = 0;
        self.springs_moving = false;
        self.clock_events = 0;
        self.cleanup = None;
        self.control = None;
        self.round = None;
        self.reconciled_hosts = None;
        self.waits.clear();
        Ok(())
    }
}
