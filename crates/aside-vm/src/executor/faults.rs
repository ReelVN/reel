//! Fault values, stack records, native retention and catch lifetimes.
use super::*;

impl FaultSeed {
    // The completed envelope replaces its source in the pending fault root.
    pub(super) fn pending_root(self) -> Option<FaultId> {
        self.fault
            .or(self.explicit)
            .or_else(|| self.awaited.map(|(id, _)| id))
    }
}

impl Vm {
    pub(super) fn check_new_fault(&self, new: NewFault) -> Result<(), VmError> {
        if new.code.registry_version != 1 {
            return Err(VmError::InvalidFault);
        };
        if let Some(id) = new.cause {
            self.heap.fault_info(id)?;
        }
        Ok(())
    }
    pub(super) fn native_fault_slot_holds(
        &self,
        n: &NativeFrame,
        id: FaultId,
    ) -> Result<bool, VmError> {
        for i in 0..n.fault_count {
            if self.heap.fault_id(self.value(n.faults, i)?)? == id {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub(super) fn held_native_fault(
        &self,
        native: NativeFrame,
        id: FaultId,
    ) -> Result<(FaultInfo, Value), VmError> {
        let (info, value) = self.heap.fault_info_and_value(id)?;
        if self.native_fault_slot_holds(&native, id)? {
            return Ok((info, *value));
        }
        for i in 0..native.continuation_len {
            if self
                .value(native.roots, NativeFrame::CONTINUATION_START + i)?
                .same_bits(id.as_value())
            {
                return Ok((info, *value));
            }
        }
        Err(VmError::InvalidFault)
    }
    pub(super) fn retain_native_faults(
        &mut self,
        n: &mut NativeFrame,
        policy: FaultRetention<'_>,
    ) -> Result<(), VmError> {
        let FaultRetention::Replace(ids) = policy else {
            return Ok(());
        };
        self.validate_native_faults(n, ids)?;
        self.write_native_faults(n, policy)
    }
    pub(super) fn validate_native_faults(
        &mut self,
        native: &NativeFrame,
        ids: &[FaultId],
    ) -> Result<(), VmError> {
        if ids.len() > native.faults.len.min(self.limits.max_native_faults) as usize {
            return Err(VmError::Limit);
        };
        for &id in ids {
            self.heap.fault_info(id)?;
            self.heap.root_insertion_barrier(id.as_value())?;
        }
        Ok(())
    }
    pub(super) fn write_native_faults(
        &mut self,
        n: &mut NativeFrame,
        policy: FaultRetention<'_>,
    ) -> Result<(), VmError> {
        let FaultRetention::Replace(ids) = policy else {
            return Ok(());
        };
        for (i, &id) in ids.iter().enumerate() {
            self.put(n.faults, i as u32, id.as_value())?;
        }
        for i in ids.len() as u32..n.fault_count {
            self.clear(n.faults, i)?;
        }
        n.fault_count = ids.len() as u32;
        if n.callback_fault.is_some_and(|id| !ids.contains(&id)) {
            n.callback_fault = None;
        }
        Ok(())
    }
    pub fn replace_native_faults(
        &mut self,
        task: TaskId,
        frame: FrameId,
        ids: &[FaultId],
    ) -> Result<(), VmError> {
        self.select_task(task)?;
        let index = self
            .active
            .frames
            .data
            .iter()
            .position(|f| f.id() == frame)
            .ok_or(VmError::InvalidFault)?;
        let Frame::Native(n) = &self.active.frames.data[index] else {
            return Err(VmError::InvalidFault);
        };
        let mut n = **n;
        self.retain_native_faults(&mut n, FaultRetention::Replace(ids))?;
        let Frame::Native(slot) = &mut self.active.frames.data[index] else {
            unreachable!()
        };
        **slot = n;
        Ok(())
    }
    pub fn error_info(&self, task: TaskId) -> Result<Option<FaultInfo>, VmError> {
        let t = self.task(task)?;
        let restricted = t.frames.data.last().is_some_and(|f| match f {
            Frame::Script(s) => s.context.derived,
            Frame::Native(n) => n.context.derived,
        });
        if restricted {
            return Err(VmError::Effect);
        };
        t.caught
            .data
            .iter()
            .max_by_key(|c| c.activation)
            .and_then(|c| c.info.fault)
            .map(|id| self.heap.fault_info(id).map_err(VmError::from))
            .transpose()
    }
    pub fn cancel_cooperatively(&mut self, task: TaskId) -> Result<(), VmError> {
        self.select_task(task)?;
        if self.active.execution.terminal().is_some() || self.active.is_retiring() {
            return Err(VmError::Idle);
        }
        if matches!(self.active.execution, Execution::Waiting(_)) {
            self.wait_revision = self.wait_revision.wrapping_add(1);
        }
        self.active.execution = Execution::Running;
        self.active.cancellation = Cancellation::Cooperative;
        Ok(())
    }
    pub(super) fn seed_cancellation(&mut self) -> Result<(), VmError> {
        let top = self.active.frames.data.len() - 1;
        match self.active.frames.data[top].clone() {
            Frame::Script(mut s) => {
                let preparing = matches!(
                    s.pending(),
                    Some(
                        Pending::Arguments(_)
                            | Pending::GeneratorCapture { created: true, .. }
                            | Pending::Exit { origin: None, .. }
                            | Pending::GeneratorRestore {
                                resume: GeneratorResume::First,
                                ..
                            }
                    )
                );
                self.active.clear_comparison();
                let explicit = match s.pending() {
                    Some(Pending::Exit {
                        reason: ExitReason::Throw(seed),
                        ..
                    }) => seed.fault,
                    _ => None,
                };
                s.set_dict_work(None);
                self.abort_class(&s)?;
                self.clear(s.env, 3)?;
                self.put(s.env, 1, Value::NULL)?;
                if let Some(id) = explicit {
                    self.put(s.env, 2, id.as_value())?;
                } else {
                    self.clear(s.env, 2)?;
                }
                let reason = ExitReason::Throw(FaultSeed {
                    kind: FaultKind::Cancelled,
                    location: if preparing {
                        self.binding_location(&s)
                    } else {
                        self.loc(s.code, s.pc)
                    },
                    fault: None,
                    explicit,
                    value_ready: false,
                    awaited: None,
                });
                s.set_pending(Some(Pending::Exit {
                    origin: (!preparing).then_some(s.pc),
                    reason,
                    skip: None,
                }));
                self.publish_script_frame(top, &mut s);
            }
            Frame::Native(mut n) => {
                let explicit = n.pending_fault.and_then(|s| s.fault);
                self.put(n.roots, 0, Value::NULL)?;
                if let Some(id) = explicit {
                    self.put(n.roots, self.native_pending_slot(), id.as_value())?;
                } else {
                    self.clear_native_pending(n.roots)?;
                }
                n.pending_fault = Some(FaultSeed {
                    kind: FaultKind::Cancelled,
                    location: n.location,
                    fault: None,
                    explicit,
                    value_ready: false,
                    awaited: None,
                });
                n.action = NativeAction::Return;
                let Frame::Native(slot) = &mut self.active.frames.data[top] else {
                    unreachable!()
                };
                **slot = *n;
            }
        }
        Ok(())
    }
    pub(super) fn unbuilt_fault(&self) -> Option<(FrameId, FaultSeed)> {
        match self.active.frames.data.last()? {
            Frame::Script(s) => match s.pending() {
                Some(Pending::Exit {
                    reason: ExitReason::Throw(seed),
                    ..
                }) if seed.fault.is_none() => Some((s.id, seed)),
                _ => None,
            },
            Frame::Native(n) => n
                .pending_fault
                .filter(|s| s.fault.is_none())
                .map(|seed| (n.id, seed)),
        }
    }
    pub(super) fn build_roots(&self, frame: FrameId) -> Result<(StackSlice, u32, u32), VmError> {
        match &self.active.frames.data[self.index(frame)?] {
            Frame::Script(s) => Ok((s.env, 1, 2)),
            Frame::Native(n) => Ok((n.roots, 0, self.native_pending_slot())),
        }
    }
    // A failed step may have paid its full cost, or may fail during admission.
    // Measure at the individual continuation, inside any fused dispatch loop.
    pub(super) fn track_capacity_step<T>(
        &mut self,
        meter: &mut Meter,
        step: impl FnOnce(&mut Self, &mut Meter) -> T,
    ) -> T {
        let before = meter.usage;
        let result = step(self, meter);
        if let Some(blocked) = &mut self.active.blocked {
            blocked.progressed = before.consumed_budget();
        }
        result
    }

    pub(super) fn block(&mut self, resource: BlockedResource, current: u64, required: u64) {
        self.active.blocked = Some(ResourceBlocked {
            task: self.active.identity.unwrap().id,
            resource,
            current,
            required,
            progressed: false,
        });
    }
    pub(super) fn block_heap(&mut self, error: HeapError) -> Result<(), VmError> {
        match error {
            HeapError::ObjectCapacity => {
                let s = self.heap.stats();
                let current = (s.live_objects + s.pending_objects) as u64;
                self.block(BlockedResource::HeapObjects, current, current + 1)
            }
            HeapError::ResourceLimit {
                requested, used, ..
            } => self.block(BlockedResource::HeapBytes, used, used + requested),
            HeapError::WindowCapacity => {
                let current = self.active.stack.len() as u64;
                self.block(BlockedResource::WindowValues, current, current + 1)
            }
            other => return Err(VmError::Heap(other)),
        }
        Ok(())
    }
    pub(super) fn stack_entry(&self, index: usize) -> StackEntry {
        let version = self.program.package().content_version;
        match &self.active.frames.data[index] {
            Frame::Script(s) => {
                let pc = if let Some(next) = self.active.frames.data.get(index + 1) {
                    let ret = match next {
                        Frame::Script(s) => s.ret,
                        Frame::Native(n) => n.ret,
                    };
                    match ret {
                        ReturnTo::Register { frame, call, .. }
                        | ReturnTo::ReactiveRead { frame, call }
                            if frame == s.id =>
                        {
                            call
                        }
                        _ => s.pc,
                    }
                } else {
                    s.pc
                };
                StackEntry {
                    frame: s.id,
                    location: self.loc(s.code, pc),
                    module: s.module,
                    module_version: version,
                    source_version: version,
                    kind: StackFrameKind::Script,
                }
            }
            Frame::Native(n) => StackEntry {
                frame: n.id,
                location: n.location,
                module: n.module,
                module_version: version,
                source_version: version,
                kind: StackFrameKind::Native {
                    native: n.native,
                    abi_version: self.program.package().natives[n.native.index()].abi_version,
                    continuation: ContinuationState {
                        version: n.continuation_version,
                        stage: n.continuation_stage,
                    },
                },
            },
        }
    }
    pub(super) fn fault_build_step(&mut self, m: &mut Meter) -> Result<bool, VmError> {
        let mut build = self.active.fault_build.unwrap();
        let (roots, value_slot, fault_slot) = self.build_roots(build.frame)?;
        let envelope = self.active.delivery[0];
        let cursor = build.stack_index;
        let bytes = crate::fault::FAULT_NODE_BYTES;
        if !build.seed.value_ready && build.seed.kind != FaultKind::Thrown {
            if !m.take(0, 1, bytes) {
                return Ok(false);
            }
            let code = FaultCode::core(build.seed.kind);
            let details = self.value(roots, value_slot)?;
            match self.heap.alloc_fault_node(
                ObjectKind::CoreError,
                FaultData::Error(code),
                [details, Value::NULL, Value::NULL],
                self.program.clone(),
            ) {
                Ok(value) => self.put(roots, value_slot, value)?,
                Err(e) => {
                    self.block_heap(e)?;
                    return Ok(true);
                }
            }
            build.seed.value_ready = true;
        } else if envelope.is_uninit() {
            if !m.take(0, 1, bytes) {
                return Ok(false);
            }
            let value = self.value(roots, value_slot)?;
            match self.heap.alloc_fault_node(
                ObjectKind::FaultEnvelope,
                FaultData::Envelope {
                    code: FaultCode::core(build.seed.kind),
                    origin: build.seed.location,
                    complete: false,
                },
                [value, Value::NULL, Value::NULL],
                self.program.clone(),
            ) {
                Ok(envelope) => self.active.delivery[0] = envelope,
                Err(e) => {
                    self.block_heap(e)?;
                    return Ok(true);
                }
            }
        } else if let Some(frame) = self.active.frames.data.get(cursor as usize) {
            let function = match frame {
                Frame::Script(s) => s.code.function,
                Frame::Native(n) => n.location.code.function,
            };
            let work = SourceMapSequence::lookup_work(
                &self.program.package().functions[function.index()].source_map,
            );
            if !m.take(0, work, bytes) {
                return Ok(false);
            }
            let tail = self.heap.unfinished_stack(envelope)?;
            let entry = self.stack_entry(cursor as usize);
            match self.heap.alloc_fault_node(
                ObjectKind::FaultStack,
                FaultData::Stack(entry),
                [tail, Value::NULL, Value::NULL],
                self.program.clone(),
            ) {
                Ok(block) => self.heap.fault_edge(envelope, 1, block)?,
                Err(e) => {
                    self.block_heap(e)?;
                    return Ok(true);
                }
            }
            build.stack_index += 1;
        } else {
            let cause = if let Some(id) = build.seed.explicit.take() {
                Some((id, CauseKind::ExplicitCause, build.event))
            } else if let Some(id) = build.implicit.take() {
                Some((id, CauseKind::CaughtFault, build.event))
            } else {
                build.seed.awaited.take().map(|(id, activation)| {
                    (id, CauseKind::AwaitedFault { activation }, activation)
                })
            };
            if let Some((cause, kind, event)) = cause {
                if !m.take(0, 1, bytes) {
                    return Ok(false);
                }
                let id = FaultId(self.heap.handle(envelope)?);
                if let Err(error) = self.heap.append_fault_cause(
                    id,
                    CauseInfo {
                        event,
                        kind,
                        location: build.seed.location,
                        fault: Some(cause),
                        value: Value::NULL,
                    },
                    self.program.clone(),
                ) {
                    self.block_heap(error)?;
                    return Ok(true);
                }
            } else {
                if !m.take(0, 1, 0) {
                    return Ok(false);
                }
                let id = self.heap.finish_fault(envelope)?;
                self.put(roots, fault_slot, envelope)?;
                build.seed.fault = Some(id);
                let top = self.index(build.frame)?;
                match &mut self.active.frames.data[top] {
                    Frame::Script(s) => {
                        let Some(Pending::Exit { reason, .. }) = s.pending_mut() else {
                            return Err(VmError::Contract("fault without script exit"));
                        };
                        *reason = ExitReason::Throw(build.seed);
                    }
                    Frame::Native(n) => {
                        n.pending_fault = Some(build.seed);
                    }
                }
                self.active.delivery[0] = Value::UNINIT;
                self.active.fault_build = None;
                return Ok(true);
            }
        }
        // Publish only after a successful node insertion. A denied grant or
        // failed allocation leaves the previous cursor and source cause intact.
        self.active.fault_build = Some(build);
        Ok(true)
    }
    pub(super) fn release_exited_catch(
        &mut self,
        s: &ScriptFrame,
        target: Option<Pc>,
    ) -> Result<bool, VmError> {
        if let Some(index) = self.active.caught.data.iter().position(|c| {
            c.frame == s.id
                && target.is_none_or(|pc| {
                    !self.program.package().functions[s.code.function.index()].regions
                        [c.region.index()]
                    .catch
                    .as_ref()
                    .unwrap()
                    .range
                    .contains(pc)
                })
        }) {
            let c = self.active.caught.data.remove(index);
            self.clear(s.env, 4 + c.region.0 * 2)?;
            self.clear(s.env, 5 + c.region.0 * 2)?;
            return Ok(true);
        }
        Ok(false)
    }
}
