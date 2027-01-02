//! Derived computations share ordinary script semantics and native commit continuations.
use super::*;
use crate::heap::DerivedSlot;

// A read plan lives only until this instruction's admission decision. The
// observer owns these values; a rejected admission drops the whole plan.
pub(super) struct ReactiveRead {
    output: Value,
    native: NativeId,
    module: ModuleInstanceId,
    arguments: Value,
    count: u32,
    location: Location,
}

pub(super) enum ReadAdmission {
    Budget,
    Ready,
    Refresh(ReactiveRead),
}
impl Vm {
    fn observer_call(&self, output: Value) -> Result<ReactiveRead, VmError> {
        if self
            .heap
            .host_payload(output, DerivedSlot::Active as u32)?
            .as_int()
            .is_some()
        {
            return Err(HeapError::BindingCycle.into());
        }
        if self.limits.max_continuation_values < 1 {
            return Err(VmError::Limit);
        }
        let observer = self.heap.read_object(output)?;
        let slot = |field: DerivedSlot| -> Result<u32, VmError> {
            observer
                .host_payload(field as u32)?
                .as_int()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or(VmError::InvalidTicket)
        };
        let function = FunctionId(slot(DerivedSlot::Function)?);
        let entry = self
            .program
            .package()
            .functions
            .get(function.index())
            .ok_or(VmError::InvalidTicket)?;
        let FunctionKind::Native(native) = entry.kind else {
            return Err(VmError::InvalidTicket);
        };
        let origin = FunctionId(slot(DerivedSlot::Origin)?);
        let arguments = observer.host_payload(DerivedSlot::Arguments as u32)?;
        let count = self.heap.sequence_len(arguments)?;
        let location = self.loc(
            CodeRef {
                function: origin,
                version: self.program.package().content_version,
            },
            Pc(slot(DerivedSlot::CallPc)?),
        );
        Ok(ReactiveRead {
            output,
            native,
            module: ModuleInstanceId(entry.module.0),
            arguments,
            count,
            location,
        })
    }

    pub(super) fn admit_read(
        &mut self,
        property: crate::PropertyId,
        meter: &mut Meter,
        instructions: u32,
        (mut work, mut bytes): (u64, u64),
    ) -> Result<ReadAdmission, VmError> {
        if !self.heap.reactive_evaluating() {
            return Ok(if meter.take(instructions, work, bytes) {
                ReadAdmission::Ready
            } else {
                ReadAdmission::Budget
            });
        }
        if !meter.admits(instructions, work, bytes) {
            return Ok(ReadAdmission::Budget);
        }
        let before = meter.usage.work;
        let source = self.heap.reactive_read_source(property, |cost, growth| {
            if !meter.admits(instructions, work + cost, bytes + growth) {
                let remaining = meter.budget.work - meter.usage.work;
                let (requested, limit) = if work + cost > remaining {
                    (work + cost, remaining)
                } else {
                    (
                        bytes + growth,
                        meter.budget.allocation_bytes - meter.usage.allocation_bytes,
                    )
                };
                return Err(HeapError::OperationLimit { requested, limit });
            }
            meter.take(0, cost, growth);
            Ok(())
        });
        let spent = meter.usage.work - before;
        let action = match source {
            Err(HeapError::OperationLimit { .. }) => {
                meter.usage.required_work += spent;
                return Ok(ReadAdmission::Budget);
            }
            Err(e) => Err(e.into()),
            Ok(Some(output)) => self.observer_call(output).map(|read| {
                let push = self.native_push_cost(read.native, read.count);
                work += push.0 + 3 * u64::from(read.count) + self.heap.derived_claim_work() + 12;
                bytes += push.1 + self.heap.capture_growth_bytes();
                ReadAdmission::Refresh(read)
            }),
            Ok(None) => {
                bytes += self
                    .heap
                    .observation_growth(property.host, Some(property.field))?;
                Ok(ReadAdmission::Ready)
            }
        };
        if !meter.take(instructions, work, bytes) {
            meter.usage.required_work += spent;
            return Ok(ReadAdmission::Budget);
        }
        if spent + work >= 32 {
            meter.clock_steps = 0;
        }
        action
    }

    pub(super) fn push_reactive_read(
        &mut self,
        caller: &ScriptFrame,
        read: ReactiveRead,
    ) -> Result<(), VmError> {
        let site = NativeSite {
            module: caller.module,
            context: caller.context,
            effects: caller.effects,
            location: read.location,
            ret: ReturnTo::ReactiveRead {
                frame: caller.id,
                call: caller.pc,
            },
        };
        self.push_observer(read, site)
    }

    fn push_observer(&mut self, read: ReactiveRead, site: NativeSite) -> Result<(), VmError> {
        self.push_native(read.native, ArgSource::None, read.count, site)?;
        self.initialize_frame(|vm| {
            let Frame::Native(frame) = vm.active.frames.data.last().unwrap() else {
                unreachable!()
            };
            let frame = *frame;
            vm.put(frame.roots, NativeFrame::CONTINUATION_START, read.output)?;
            for index in 0..read.count {
                let value = vm.heap.sequence_get(read.arguments, index)?;
                vm.put(frame.args, index * 2, Value::int(-1))?;
                vm.put(frame.args, index * 2 + 1, value)?;
            }
            let Frame::Native(frame) = vm.active.frames.data.last_mut().unwrap() else {
                unreachable!()
            };
            vm.heap.claim_derived(read.output)?;
            frame.derived_output = Some(read.output);
            frame.continuation_len = 1;
            vm.derived_starts += 1;
            Ok(())
        })
    }

    /// Evaluate the standard read-only observer and publish the callback result.
    /// Returns consumed work units (at least 1) covering derived commit traversal.
    pub fn respond_derive(&mut self, ticket: HostTicket) -> Result<u32, VmError> {
        let native = self.select_ticket(ticket)?;
        let traversal_before = self.heap.property_traversal_work();
        match ticket.input {
            NativeInput::Entry => {
                let closure = native.bound_arguments(&self.active.stack)?[0];
                let _function = self.closure_function(closure)?;
                if self.limits.max_continuation_values < 2 {
                    return Err(VmError::Limit);
                }
                let output = if let Some(output) = native.derived_output {
                    output
                } else {
                    self.heap.alloc_derived(closure)?
                };
                self.call_reactive(
                    ticket,
                    output,
                    closure,
                    true,
                    &[output, Value::bool(native.derived_output.is_some())],
                )?;
                if native.derived_output.is_none() {
                    self.derived_outputs += 1;
                }
            }
            NativeInput::CallbackReturned => {
                let continuation = native.continuation_values(&self.active.stack)?;
                let output = continuation[0];
                let value = self.value(native.roots, 0)?;
                if let Err(error) = self.heap.commit_derived(output, value) {
                    self.heap.end_derived(output)?;
                    self.respond_language_error(ticket, heap_fault(error), Value::NULL)?;
                } else {
                    let reference = if continuation[1].as_bool() == Some(true) {
                        Value::NULL
                    } else {
                        self.heap.alloc_property_ref(
                            crate::PropertyId {
                                host: output,
                                field: 0,
                            },
                            false,
                        )?
                    };
                    self.respond(ticket, HostResponse::Ready(reference))?;
                }
            }
            NativeInput::CallbackFault => {
                let output = native.continuation_values(&self.active.stack)?[0];
                self.heap.end_derived(output)?;
                self.respond(
                    ticket,
                    HostResponse::ForwardFault(native.callback_fault.unwrap()),
                )?;
            }
            _ => return Err(VmError::InvalidTicket),
        }
        let delta = self
            .heap
            .property_traversal_work()
            .saturating_sub(traversal_before);
        Ok(u32::try_from(delta).unwrap_or(u32::MAX).max(1))
    }

    pub fn reactive_output(&self, ticket: HostTicket) -> Result<Option<Value>, VmError> {
        Ok(self.ticket(ticket)?.derived_output)
    }

    /// A scheduled observer owns its output even before its first host call.
    pub fn reactive_task_output(&self, task: TaskId) -> Result<Option<Value>, VmError> {
        Ok(match self.task(task)?.frames.data.first() {
            Some(Frame::Native(frame)) => frame.derived_output,
            _ => None,
        })
    }

    pub fn call_reactive(
        &mut self,
        ticket: HostTicket,
        output: Value,
        closure: Value,
        pure: bool,
        retained: &[Value],
    ) -> Result<(), VmError> {
        self.start_reactive(
            ticket,
            output,
            pure,
            HostResponse::CallScript {
                closure,
                arguments: &[],
                continuation: Continuation {
                    version: 1,
                    stage: 0,
                    values: retained,
                    faults: FaultRetention::Preserve,
                },
            },
        )
    }

    /// Start a host-maintained observer in the same native frame. The caller
    /// retains `output` in its continuation, and commits or ends the capture
    /// exactly as for `call_reactive`; no script callback is required.
    pub fn begin_reactive(
        &mut self,
        ticket: HostTicket,
        output: Value,
        pure: bool,
        continuation: Continuation<'_>,
    ) -> Result<(), VmError> {
        self.start_reactive(ticket, output, pure, HostResponse::Continue(continuation))
    }

    fn start_reactive(
        &mut self,
        ticket: HostTicket,
        output: Value,
        pure: bool,
        response: HostResponse<'_>,
    ) -> Result<(), VmError> {
        let native = self.select_ticket(ticket)?;
        let scheduled = ticket.input == NativeInput::Entry && native.derived_output.is_some();
        if scheduled && !native.derived_output.unwrap().same_bits(output) {
            return Err(VmError::InvalidTicket);
        }
        if self
            .heap
            .host_payload(output, DerivedSlot::Function as u32)?
            .same_bits(Value::NULL)
        {
            let arguments = self
                .heap
                .alloc_array(native.bound_arguments(&self.active.stack)?)?;
            self.heap
                .set_host_payload(output, DerivedSlot::Arguments as u32, arguments)?;
            let function = self
                .program
                .native_function(native.native)
                .ok_or(VmError::InvalidTicket)?;
            self.heap.set_host_payload(
                output,
                DerivedSlot::Function as u32,
                Value::int(i64::from(function.0)),
            )?;
            self.heap.set_host_payload(
                output,
                DerivedSlot::Origin as u32,
                Value::int(i64::from(native.location.code.function.0)),
            )?;
            self.heap.set_host_payload(
                output,
                DerivedSlot::CallPc as u32,
                Value::int(i64::from(native.location.pc.0)),
            )?;
        }

        self.heap.begin_derived(output)?;
        if let Err(error) = self.respond(ticket, response) {
            if scheduled {
                self.heap.retry_derived(output)?;
            } else {
                self.heap.end_derived(output)?;
            }
            return Err(error);
        }
        let Frame::Native(frame) = self.active.frames.data.last_mut().unwrap() else {
            unreachable!()
        };
        frame.context.derived |= pure;
        frame.context.no_wait = true;
        frame.derived_output = Some(output);
        Ok(())
    }

    /// Schedule an existing observer, retaining its output before execution begins.
    pub fn start_derived(&mut self, output: Value, owner: RootOwner) -> Result<TaskId, VmError> {
        let read = self.observer_call(output)?;
        self.heap.root_insertion_barrier(output)?;
        let site = NativeSite {
            module: read.module,
            context: Context::Ordinary.into(),
            effects: Effects::ALL,
            location: read.location,
            ret: ReturnTo::Delivery,
        };
        self.start_task(owner, |vm| vm.push_observer(read, site))
    }
}
