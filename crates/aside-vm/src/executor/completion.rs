//! Equality, stack exit and native continuation execution.
use super::*;

impl Vm {
    pub(super) fn initialize_frame(
        &mut self,
        initialize: impl FnOnce(&mut Self) -> Result<(), VmError>,
    ) -> Result<(), VmError> {
        let result = initialize(self);
        if result.is_err() {
            let frame = self.active.frames.data.pop().expect("newly pushed frame");
            self.release_frame(&frame)?;
        }
        result
    }

    pub(super) fn commit_work(&self, ret: ReturnTo) -> u64 {
        match ret {
            ReturnTo::Native { frame } => {
                match self.index(frame).ok().map(|i| self.active.frames.data[i]) {
                    Some(Frame::Native(n)) => {
                        2 * (n.fault_count as u64 + n.continuation_len as u64) + 8
                    }
                    _ => 8,
                }
            }
            _ => 2,
        }
    }
    // Rollback and cancellation can retire either kind. Normal completion
    // already has the concrete frame and need not construct another Frame.
    pub(super) fn release_frame(&mut self, frame: &Frame) -> Result<(), VmError> {
        match frame {
            Frame::Script(script) => self.release_script_frame(script),
            Frame::Native(native) => self.release_native_frame(native),
        }
    }

    #[inline(always)]
    pub(super) fn release_script_frame(&mut self, s: &ScriptFrame) -> Result<(), VmError> {
        if s.generator {
            self.generator_abandon(s)?;
        }
        if !self.active.stack[(s.env.base + 3) as usize].is_uninit() {
            self.abort_class(s)?;
        }
        debug_assert!(self.active.stack.len() >= s.stack_base as usize);
        self.close_upvalues(s.stack_base)?;
        self.active.stack.truncate(s.stack_base as usize);
        Ok(())
    }

    fn release_native_frame(&mut self, n: &NativeFrame) -> Result<(), VmError> {
        if let Some(output) = n.derived_output {
            self.heap.end_derived(output)?;
        }
        if self
            .active
            .model_copy
            .as_ref()
            .is_some_and(|copy| copy.frame == n.id)
        {
            self.active.model_copy = None;
        }
        self.active.stack.truncate(n.args.base as usize);
        Ok(())
    }

    // Callers admit one comparison. A pair is rooted only across a real
    // suspension, or when descending into the next tuple element.
    pub(super) fn compare_pair(
        &mut self,
        left: Value,
        right: Value,
        offset: u32,
        meter: &mut Meter,
    ) -> Result<Option<Result<bool, FaultKind>>, VmError> {
        if left.tag() != ValueTag::Object || right.tag() != ValueTag::Object {
            return Ok(Some(Ok(scalar_eq(&self.heap, left, right))));
        }
        let a = self.heap.read_object(left)?;
        let b = self.heap.read_object(right)?;
        if a.kind() != b.kind() {
            return Ok(Some(Ok(false)));
        }
        let total = a.len();
        match a.kind() {
            ObjectKind::String | ObjectKind::Bytes | ObjectKind::Tuple if total != b.len() => {
                return Ok(Some(Ok(false)));
            }
            ObjectKind::String | ObjectKind::Bytes => {
                let first = self.heap.byte_segment(left, offset)?;
                let second = self.heap.byte_segment(right, offset)?;
                let n = meter.comparison_bytes(first.len().min(second.len()));
                if first[..n] != second[..n] {
                    return Ok(Some(Ok(false)));
                }
                let next = offset + n as u32;
                if next == total {
                    return Ok(Some(Ok(true)));
                }
                self.active.push_comparison(left, right, next);
            }
            ObjectKind::Tuple => {
                if offset == total {
                    return Ok(Some(Ok(true)));
                }
                if self.active.equality_roots.len() + 2 > self.limits.max_unwinds as usize {
                    return Ok(Some(Err(FaultKind::Resource)));
                }
                let child = (a.field(offset)?, b.field(offset)?);
                self.active.push_comparison(left, right, offset + 1);
                self.active.push_comparison(child.0, child.1, 0);
            }
            _ => return Ok(Some(Ok(left.same_bits(right)))),
        }
        Ok(None)
    }

    pub(super) fn compare_next(
        &mut self,
        meter: &mut Meter,
    ) -> Result<Option<Result<bool, FaultKind>>, VmError> {
        let [left, right] = self.active.equality_roots.pop().unwrap();
        let offset = self.active.equality_cursors.data.pop().unwrap();
        match self.compare_pair(left, right, offset, meter)? {
            Some(Ok(true)) if !self.active.equality_roots.is_empty() => Ok(None),
            Some(result) => {
                self.active.clear_comparison();
                Ok(Some(result))
            }
            None => Ok(None),
        }
    }

    pub(super) fn select_exit_handler(
        &self,
        s: &ScriptFrame,
        origin: Pc,
        reason: ExitReason,
        skip: Option<RegionId>,
    ) -> Result<Option<HandlerTarget>, VmError> {
        Ok(match reason {
            ExitReason::Throw(_) => {
                self.program
                    .exception_handler(s.code.function, origin, skip)?
            }
            ExitReason::Return | ExitReason::GeneratorClose { .. } => self
                .program
                .cleanup_handler(s.code.function, origin, CleanupDestination::Return, skip)?,
            ExitReason::Leave(target) => self.program.cleanup_handler(
                s.code.function,
                origin,
                CleanupDestination::Leave(target),
                skip,
            )?,
        })
    }
    pub(super) fn superseded_unwind(
        &self,
        s: &ScriptFrame,
        origin: Pc,
        reason: ExitReason,
        handler: Option<HandlerTarget>,
    ) -> Option<Unwind> {
        let u = self
            .active
            .unwinds
            .data
            .last()
            .copied()
            .filter(|u| u.frame == s.id)?;
        let range = self.program.package().functions[s.code.function.index()].regions
            [u.region.index()]
        .finally
        .unwrap();
        (range.contains(origin)
            && !handler.is_some_and(|h| range.contains(h.pc))
            && !matches!(reason, ExitReason::Leave(target) if range.contains(target)))
        .then_some(u)
    }
    pub(super) fn exit_step(
        &mut self,
        s: &mut ScriptFrame,
        origin: Pc,
        reason: ExitReason,
        handler: Option<HandlerTarget>,
        superseded: Option<Unwind>,
    ) -> Result<bool, VmError> {
        // A new error/return inside an active finally supersedes that exit. Nested
        // ordinary Leave stays within the outer cleanup and preserves its record.
        if let Some(u) = superseded {
            if let ExitReason::Throw(info) = reason {
                let id = info
                    .fault
                    .ok_or(VmError::Contract("incomplete unwind fault"))?;
                let (kind, old_fault, old_value) = match u.reason {
                    ExitReason::Throw(old) => (
                        CauseKind::ReplacedExit(ReplacedExit::Throw(
                            old.fault
                                .ok_or(VmError::Contract("incomplete pending fault"))?,
                        )),
                        old.fault,
                        Value::NULL,
                    ),
                    ExitReason::Return => (
                        CauseKind::ReplacedExit(ReplacedExit::Return),
                        None,
                        u.value[0],
                    ),
                    ExitReason::GeneratorClose {
                        logical_id,
                        activation,
                    } => (
                        CauseKind::ReplacedExit(ReplacedExit::Close {
                            kind: CloseKind::Generator,
                            logical_id,
                            activation,
                        }),
                        None,
                        Value::NULL,
                    ),
                    ExitReason::Leave(target) => (
                        CauseKind::ReplacedExit(ReplacedExit::Leave {
                            code: s.code,
                            target,
                        }),
                        None,
                        Value::NULL,
                    ),
                };
                let event = if let Some(e) = u.replacement_event {
                    e
                } else {
                    let e = self.serial()?;
                    self.active
                        .unwinds
                        .data
                        .last_mut()
                        .unwrap()
                        .replacement_event = Some(e);
                    e
                };
                if let Err(e) = self.heap.append_fault_cause(
                    id,
                    CauseInfo {
                        event,
                        kind,
                        location: self.loc(s.code, origin),
                        fault: old_fault,
                        value: old_value,
                    },
                    self.program.clone(),
                ) {
                    self.block_heap(e)?;
                    return Ok(true);
                }
            }
            self.active.unwinds.data.pop();
            return Ok(true);
        }
        let target = handler.map(|h| h.pc).or(match reason {
            ExitReason::Leave(target) => Some(target),
            _ => None,
        });
        if self.release_exited_catch(s, target)? {
            return Ok(true);
        }
        if let Some(handler) = handler {
            let value = self.value(s.env, 1)?;
            match handler.kind {
                HandlerKind::Catch => {
                    let ExitReason::Throw(info) = reason else {
                        return Err(VmError::Contract("catch on normal exit"));
                    };
                    let base = 4 + handler.region.0 * 2;
                    self.put(s.env, base, value)?;
                    if info.fault.is_some() {
                        let cause = self.value(s.env, 2)?;
                        self.put(s.env, base + 1, cause)?;
                    } else {
                        self.clear(s.env, base + 1)?;
                    }
                    if let Some(index) = self
                        .active
                        .caught
                        .data
                        .iter()
                        .position(|c| c.frame == s.id && c.region == handler.region)
                    {
                        self.active.caught.data[index].info = info;
                    } else {
                        if self.active.caught.data.len() == self.limits.max_unwinds as usize {
                            self.block(
                                BlockedResource::CatchRecords,
                                self.active.caught.data.len() as u64,
                                self.active.caught.data.len() as u64 + 1,
                            );
                            return Ok(true);
                        }
                        let activation = self.serial()?;
                        self.active.caught.data.push(CaughtFault {
                            frame: s.id,
                            region: handler.region,
                            info,
                            activation,
                        });
                    }
                    self.put(s.regs, handler.exception.unwrap().operand(), value)?;
                    self.clear(s.env, 1)?;
                    self.clear(s.env, 2)?;
                    s.pc = handler.pc;
                    s.pending = None;
                }
                HandlerKind::Finally => {
                    if self.active.unwinds.data.len() == self.limits.max_unwinds as usize {
                        self.block(
                            BlockedResource::UnwindRecords,
                            self.active.unwinds.data.len() as u64,
                            self.active.unwinds.data.len() as u64 + 1,
                        );
                        return Ok(true);
                    }
                    let cause = if matches!(reason, ExitReason::Throw(info) if info.fault.is_some())
                    {
                        self.value(s.env, 2)?
                    } else {
                        Value::UNINIT
                    };
                    self.active.unwinds.data.push(Unwind {
                        frame: s.id,
                        origin,
                        reason,
                        region: handler.region,
                        value: [value, cause],
                        replacement_event: None,
                    });
                    self.clear(s.env, 1)?;
                    self.clear(s.env, 2)?;
                    s.pc = handler.pc;
                    s.pending = None;
                }
            }
        } else {
            match reason {
                ExitReason::Leave(target) => {
                    s.pc = target;
                    s.pending = None;
                }
                _ => return self.finish_exit(s, reason),
            }
        }
        Ok(true)
    }
    /// Normal returns, handled exits and faults publish the result before
    /// releasing the callee. Cancellation releases the same frame without a result.
    #[inline(always)]
    pub(super) fn complete_script(
        &mut self,
        s: &ScriptFrame,
        value: Value,
        cause: Option<Value>,
        error: Option<FaultSeed>,
    ) -> Result<bool, VmError> {
        let committed = if s.generator {
            self.generator_release(s, value, cause, error)?
        } else {
            self.commit(s.ret, value, cause, error)?
        };
        if committed {
            self.release_script_frame(s)?;
            self.active.frames.data.pop();
        } else {
            self.publish_script_frame(self.active.frames.data.len() - 1, s);
        }
        Ok(true)
    }

    #[inline(always)]
    pub(super) fn commit(
        &mut self,
        ret: ReturnTo,
        value: Value,
        cause: Option<Value>,
        error: Option<FaultSeed>,
    ) -> Result<bool, VmError> {
        if let ReturnTo::Register { frame, reg, .. } = ret
            && error.is_none()
        {
            let Frame::Script(parent) = &self.active.frames.data[self.index(frame)?] else {
                return Err(VmError::Contract("return target"));
            };
            self.put(parent.regs, reg.operand(), value)?;
            return Ok(true);
        }
        self.commit_continuation(ret, value, cause, error)
    }

    fn commit_continuation(
        &mut self,
        ret: ReturnTo,
        value: Value,
        cause: Option<Value>,
        error: Option<FaultSeed>,
    ) -> Result<bool, VmError> {
        match ret {
            ReturnTo::Generator { .. } => {
                return self.generator_commit_error(ret, value, cause, error);
            }
            ReturnTo::Delivery => {
                self.active.delivery = [value, cause.unwrap_or(Value::UNINIT)];
                let serial = self.serial()?;
                let id = DeliveryId {
                    task: self.active.identity.unwrap().id,
                    heap: self.heap.id(),
                    epoch: self.heap.epoch(),
                    serial,
                };
                self.active.execution = match error {
                    Some(seed) => Execution::Fault(id, seed),
                    None => Execution::Done(id),
                };
            }
            ReturnTo::Register { frame, call, .. }
            | ReturnTo::Default { frame, call, .. }
            | ReturnTo::Class { frame, call }
            | ReturnTo::BuiltinCallback { frame, call }
            | ReturnTo::ReactiveRead { frame, call } => {
                let i = self.index(frame)?;
                let Frame::Script(parent) = &self.active.frames.data[i] else {
                    return Err(VmError::Contract("return target"));
                };
                if let Some(info) = error {
                    let mut parent = *parent;
                    self.abort_class(&parent)?;
                    if matches!(ret, ReturnTo::BuiltinCallback { .. }) {
                        self.clear(parent.env, 3)?;
                    }
                    self.put(parent.env, 1, value)?;
                    if let Some(c) = cause {
                        self.put(parent.env, 2, c)?;
                    } else {
                        self.clear(parent.env, 2)?;
                    }
                    parent.pending = Some(Pending::Exit {
                        origin: (!matches!(ret, ReturnTo::Default { .. })).then_some(call),
                        reason: ExitReason::Throw(info),
                        skip: None,
                    });
                    self.active.frames.data[i] = Frame::Script(parent);
                } else {
                    match ret {
                        ReturnTo::Class { .. } => self.put(parent.env, 2, value)?,
                        ReturnTo::BuiltinCallback { .. } => self.put(parent.env, 3, value)?,
                        ReturnTo::ReactiveRead { .. } => {}
                        ReturnTo::Default { parameter, .. } => {
                            self.put(parent.bound, parameter, value)?;
                        }
                        _ => unreachable!(),
                    }
                }
            }
            ReturnTo::Native { frame } => {
                let i = self.index(frame)?;
                let Frame::Native(mut n) = self.active.frames.data[i] else {
                    return Err(VmError::Contract("native callback return target"));
                };
                n.callback_fault = error.and_then(|s| s.fault);
                if let Some(id) = n.callback_fault
                    && !self.append_native_fault(&mut n, id)?
                {
                    return Ok(false);
                }
                self.put(n.roots, 0, value)?;
                self.clear_native_pending(n.roots)?;
                n.action = NativeAction::Invoke(if error.is_some() {
                    NativeInput::CallbackFault
                } else {
                    NativeInput::CallbackReturned
                });
                self.active.frames.data[i] = Frame::Native(n);
            }
            ReturnTo::NativeDefault { frame, parameter } => {
                let i = self.index(frame)?;
                let Frame::Native(mut n) = self.active.frames.data[i] else {
                    return Err(VmError::Contract("native default target"));
                };
                if let Some(seed) = error {
                    self.put(n.roots, 0, value)?;
                    self.put(
                        n.roots,
                        self.native_pending_slot(),
                        cause.unwrap_or(Value::NULL),
                    )?;
                    n.pending_fault = Some(seed);
                    n.action = NativeAction::Return;
                } else {
                    self.put(n.bound, parameter, value)?;
                }
                self.active.frames.data[i] = Frame::Native(n);
            }
        }
        Ok(true)
    }
    pub(super) fn run_native(
        &mut self,
        mut n: NativeFrame,
        m: &mut Meter,
    ) -> Result<bool, VmError> {
        let top = self.active.frames.data.len() - 1;
        match n.action {
            NativeAction::Arguments(_) => unreachable!(),
            NativeAction::Invoke(input) => {
                let leaf = (input == NativeInput::Entry && n.bindings.is_none())
                    .then(|| self.native_parameters.data[n.native.index()].read_only_leaf)
                    .flatten();
                let mut work = leaf.map_or(1, |leaf| u64::from(leaf.work));
                if n.bindings.is_some() {
                    work += u64::from(n.bound.len)
                        * (self.native_layout_work()
                            + 4
                            + self.type_checks.argument_extra(n.signature));
                }
                if n.pending_fault.is_some() {
                    work += u64::from(n.fault_count) + 1;
                }
                if !m.take(0, work, 0) {
                    return Ok(false);
                }
                if let Some(fault) = n.pending_fault {
                    let id = fault
                        .fault
                        .ok_or(VmError::Contract("unbuilt native fault"))?;
                    if !self.append_native_fault(&mut n, id)? {
                        return Ok(true);
                    }
                    n.callback_fault = Some(id);
                    n.pending_fault = None;
                    self.clear_native_pending(n.roots)?;
                }
                if let Some(bindings) = n.bindings {
                    for i in 0..n.bound.len {
                        let sig = &self.program.package().signatures[n.signature.index()];
                        let ty = sig
                            .parameters
                            .get(i as usize)
                            .or(sig.rest.as_ref())
                            .unwrap()
                            .ty;
                        let binding = self.value(bindings, i)?;
                        let value = match self.program.native_parameter_storage(n.native, i)? {
                            BindingStorage::Cell(_) => self.heap.cell_read(binding)?,
                            BindingStorage::Value(_) => binding,
                        };
                        if let Err(kind) = self.check_type(ty, value) {
                            self.native_fault(&mut n, kind)?;
                            self.active.frames.data[top] = Frame::Native(n);
                            return Ok(true);
                        }
                        self.put(n.bound, i, value)?;
                    }
                }
                if let Some(leaf) = leaf
                    && let Some(value) =
                        (leaf.invoke)(&self.heap, n.bound_arguments(&self.active.stack)?)
                {
                    self.put(n.roots, 0, value)?;
                    n.action = NativeAction::Return;
                    m.clock_steps = 0;
                } else {
                    self.active.execution = Execution::HostCall {
                        serial: self.serial()?,
                    };
                    if input == NativeInput::Entry {
                        self.native_entries += 1;
                    } else {
                        self.native_resumes += 1;
                    }
                }
            }
            NativeAction::Callback { count } => {
                let closure = self.value(n.roots, 1)?;
                let function = self.closure_function(closure)?;
                let (work, bytes) = self.script_push_cost(function, count);
                if !m.take(0, work, bytes) {
                    return Ok(false);
                }
                if let Err(e) = self.push_script(
                    function,
                    Some(closure),
                    ArgSource::Native { frame: n.id },
                    count,
                    n.context,
                    n.effects,
                    ReturnTo::Native { frame: n.id },
                ) {
                    self.native_fault(&mut n, language_fault(e)?)?;
                    n.action = NativeAction::Invoke(NativeInput::CallbackFault);
                }
            }
            NativeAction::Return => {
                let ty = self.program.package().signatures[n.signature.index()].return_type;
                let extra = if n.pending_fault.is_none() {
                    self.type_checks.extra(ty)
                } else {
                    0
                };
                if !m.take(0, 2 + extra + self.commit_work(n.ret), 0) {
                    return Ok(false);
                }
                let value = self.value(n.roots, 0)?;
                let error = n.pending_fault;
                if error.is_none() && self.check_type(ty, value).is_err() {
                    self.native_fault(&mut n, FaultKind::Type)?;
                } else {
                    let cause = error.and_then(|seed| seed.fault).map(FaultId::as_value);
                    if self.commit(n.ret, value, cause, error)? {
                        self.release_native_frame(&n)?;
                        self.active.frames.data.pop();
                    }
                    return Ok(true);
                }
            }
        }
        self.active.frames.data[top] = Frame::Native(n);
        Ok(true)
    }
}
