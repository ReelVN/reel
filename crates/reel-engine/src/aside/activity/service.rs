//! Native admission, producer controls, and independent await subscriptions.
use super::*;

impl Activities {
    pub fn next_tick(
        &mut self,
        vm: &Vm,
        ticket: HostTicket,
    ) -> Result<HostResponse<'static>, AdapterError> {
        let clock = vm.host_arguments(ticket)?[0];
        tagged(vm.heap(), clock, ACTIVITY)?;
        if vm.heap().dict_len(vm.heap().host_fields(clock)?)? != CLOCK_FIELD_COUNT {
            return Err(AdapterError::Input("next requires a clock"));
        }
        if terminal(state(vm.heap(), clock)?) {
            return Ok(HostResponse::Error(Self::tick_cancelled()));
        }
        let ticks = clock_ticks(vm.heap(), clock)?;
        self.waits
            .try_reserve(1)
            .map_err(|_| AdapterError::Allocation)?;
        let wait = ticket.wait_id();
        self.waits.push((wait, clock, Some(ticks)));
        self.deadline_cache.set(None);
        self.waits_dirty = true;
        Ok(HostResponse::Pending(wait))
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
        heap: &mut Heap,
        stage: &StageBinding,
        root_owner: RootOwner,
        task: TaskId,
        launch: Launch,
    ) -> Result<(), AdapterError> {
        let Launch {
            start,
            source,
            owner,
            paused,
            skip,
            force_finish,
        } = launch;
        let action = match start {
            Start::Run => source,
            Start::Clock => action::clock(heap, source)?,
            Start::Wait => action::delay(heap, source)?,
        };
        let paused = paused
            .as_bool()
            .ok_or(AdapterError::Input("paused must be bool"))?;
        tagged(heap, action, ACTION)?;
        super::super::scopes::validate_owner(heap, stage, owner)?;
        let skip_reading = if let Some((policy, reading)) = skip
            && skip_finishes(heap, policy)?
            && action::duration(heap, action)?.is_finite()
        {
            Some(reading)
        } else {
            None
        };
        let results = self.terminal_results(heap, root_owner)?;
        let fields = heap.alloc_dict()?;
        let clock = action::kind(heap, action)? == action::Kind::Clock;
        if clock {
            init_clock_fields(heap, fields)?;
        }
        let serial = self
            .serial
            .checked_add(1)
            .ok_or(AdapterError::Input("activity identity exhausted"))?;
        self.serial = serial;
        let mut slots = [Value::NULL; RootSlot::Serial as usize + 1];
        slots[RootSlot::Tag as usize] = Value::int(ACTIVITY);
        slots[RootSlot::State as usize] = Value::int(State::Running as i64);
        slots[RootSlot::Description as usize] = action;
        slots[RootSlot::Owner as usize] = owner;
        slots[RootSlot::Results as usize] = results;
        slots[RootSlot::Serial as usize] = heap.int(serial as i64)?;
        let activity = alloc_activity_host(heap, fields, &slots, clock)?;
        let root = heap.add_root(root_owner, RootKind::Host, activity)?;
        self.native = Some(NativeWork {
            task,
            root,
            phase: NativePhase::Building(graph::Build::new(
                paused.then_some(self.time),
                skip_reading,
                force_finish,
            )),
        });
        Ok(())
    }

    pub(in crate::aside) fn begin_command(
        &mut self,
        heap: &mut Heap,
        root_owner: RootOwner,
        task: TaskId,
        activity: Value,
        requested: Command,
        replay: ReplayMode,
    ) -> Result<(), AdapterError> {
        tagged(heap, activity, ACTIVITY)?;
        let old = state(heap, activity)?;
        let seeking = replay != ReplayMode::Live;
        let command = if seeking && requested == Command::Await {
            Command::Finish
        } else {
            requested
        };
        if command == Command::Finish
            && !terminal(old)
            && action::duration(heap, root_get(heap, activity, RootSlot::Description)?)?
                .is_infinite()
        {
            return Err(AdapterError::Input(
                "continuous activity has no final value; use stop",
            ));
        }
        let serial = serial(heap, activity)?;
        if !terminal(old)
            && !self
                .live
                .get(&serial)
                .is_some_and(|run| run.activity.same_bits(activity))
        {
            return Err(AdapterError::Input(
                "activity belongs to a different session",
            ));
        }
        let root = heap.add_root(root_owner, RootKind::Host, activity)?;
        self.native = Some(NativeWork {
            task,
            root,
            phase: NativePhase::Control(requested),
        });
        if !terminal(old) {
            let command = if replay == ReplayMode::ReplayingPast
                && command == Command::Resume
                && self.live.get(&serial).is_some_and(|run| run.skip.is_some())
            {
                Command::Finish
            } else {
                command
            };
            self.command(heap, serial, command)?;
        }
        self.begin_round(self.time);
        Ok(())
    }

    // The request stays rooted through partial graph construction, scheduling,
    // and any failed VM response. Only acceptance transfers its final result.
    pub(in crate::aside) fn advance_native(
        &mut self,
        mut call: NativeCall<'_>,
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
            let (done, cost) = build.step(vm.heap(), stage, activity, budget)?;
            work += cost;
            if !done {
                return Ok(NativeDispatch::Decoding { work });
            }
            let serial = serial(vm.heap(), activity)?;
            let root = vm.heap_mut().add_root(owner, RootKind::Host, activity)?;
            let paused = build.paused;
            let skip = build.skip;
            let force_finish = build.force_finish;
            self.live.insert(
                serial,
                Run {
                    root,
                    activity,
                    parts: std::mem::take(&mut build.parts),
                    active: smallvec::SmallVec::new(),
                    paused,
                    skip,
                    started: false,
                    forcing: paused.is_none()
                        && skip.is_some()
                        && (self.skipping == skip || force_finish),
                },
            );
            operation.phase = NativePhase::Started;
            if paused.is_none() {
                self.queue(serial, 0, self.time, Job::Activate);
            }
            self.begin_round(self.time);
        }
        let progress = self.drain(vm, budget - work)?;
        work += progress.work;
        if progress.pending {
            return Ok(NativeDispatch::Decoding { work });
        }
        call.deliver(|vm, ticket| {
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
            Ok::<_, AdapterError>(())
        })?;
        let vm = call.vm;
        let operation = self.native.take().unwrap();
        vm.heap_mut().release_root(operation.root)?;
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

    // Activity handles only read these strings. Keep one table per foreground.
    fn terminal_results(&mut self, heap: &mut Heap, owner: RootOwner) -> Result<Value, HeapError> {
        if let Some(root) = self.terminal_results {
            return heap.root_value(root);
        }
        let results = heap.alloc_array(&[])?;
        for message in [
            "Completed",
            "Stopped",
            "animated property requires a numeric start value",
        ] {
            let value = heap.alloc_string(message)?;
            heap.array_push(results, value)?;
        }
        self.terminal_results = Some(heap.add_root(owner, RootKind::Host, results)?);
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
            State::Running => {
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
    pub fn maintain(
        &mut self,
        vm: &mut Vm,
        story: &mut crate::aside::story::StoryForeground,
    ) -> Result<bool, AdapterError> {
        if self.round.is_some() {
            return Ok(false);
        }
        if !self.waits_dirty && self.checked_wait_revision == vm.wait_revision() {
            return Ok(false);
        }
        let mut woke = false;
        let mut failure = None;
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
                        Completion::Ready(vm.heap_mut().int(ticks)?)
                    } else {
                        return Ok(true);
                    };
                    story.record_completion(vm.heap(), wait, &result)?;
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
        if let Some(operation) = &self.native {
            heap.release_root(operation.root)?;
            self.native = None;
        }
        while let Some((&serial, _)) = self.live.first_key_value() {
            self.retire(heap, serial, State::Cancelled, None)?;
        }
        if let Some(root) = self.terminal_results.take() {
            heap.release_root(root)?;
        }
        // The media service still samples logical time while draining.
        *self = Self {
            time: self.time,
            ..Self::default()
        };
        Ok(())
    }
}
