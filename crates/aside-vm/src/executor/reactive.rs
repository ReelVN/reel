//! Derived computations share ordinary script semantics and native commit continuations.
use super::*;
use crate::heap::{DerivedSlot, ObjectRead};

// A read plan lives only until this instruction's admission decision. The
// observer owns these values; a rejected admission drops the whole plan.
pub(super) enum ReactiveRead {
    Native {
        output: Value,
        native: NativeId,
        arguments: Value,
        count: u32,
        location: Location,
    },
}

fn observer_function(observer: ObjectRead<'_>) -> Result<FunctionId, HeapError> {
    Ok(FunctionId(
        observer
            .host_payload(DerivedSlot::Function as u32)?
            .as_int()
            .unwrap() as u32,
    ))
}

impl Vm {
    fn observer_location(&self, observer: ObjectRead<'_>) -> Result<Location, VmError> {
        let function = FunctionId(
            observer
                .host_payload(DerivedSlot::Origin as u32)?
                .as_int()
                .unwrap() as u32,
        );
        let pc = Pc(observer
            .host_payload(DerivedSlot::CallPc as u32)?
            .as_int()
            .unwrap() as u32);
        Ok(Location {
            code: CodeRef {
                function,
                version: self.program.package().content_version,
            },
            pc,
            source: self.program.source_at(function, pc),
        })
    }

    pub(super) fn observer_native_site(
        &self,
        observer: ObjectRead<'_>,
    ) -> Result<(NativeId, Location), VmError> {
        let function = observer_function(observer)?;
        let FunctionKind::Native(native) = self.program.package().functions[function.index()].kind
        else {
            unreachable!("observer entry is native")
        };
        Ok((native, self.observer_location(observer)?))
    }

    fn observer_uses_compact_frame(&self, _output: Value) -> Result<bool, VmError> {
        if self.limits.max_continuation_values < 1 {
            return Err(VmError::Limit);
        }
        Ok(false)
    }

    pub(super) fn reactive_read_plan(
        &mut self,
        property: crate::PropertyId,
        cost: &mut (u64, u64),
    ) -> Result<Option<ReactiveRead>, VmError> {
        let (output, work) = self.heap.reactive_read_source(property)?;
        cost.0 += work;
        let Some(output) = output else {
            return Ok(None);
        };
        let observer = self.heap.read_object(output)?;
        let arguments = observer.host_payload(DerivedSlot::Arguments as u32)?;
        let count = self.heap.sequence_len(arguments)?;
        let (native, location) = self.observer_native_site(observer)?;
        self.observer_uses_compact_frame(output)?;
        let read = ReactiveRead::Native {
            output,
            native,
            arguments,
            count,
            location,
        };
        let push = self.native_push_cost(native, count);
        cost.0 += push.0 + 3 * u64::from(count) + self.heap.derived_claim_work() + 12;
        cost.1 += push.1;
        Ok(Some(read))
    }

    // A scheduled observer and a read-triggered observer own the same root
    // before native entry, even if binding has to wait for another slice.
    fn retain_observer_output(&mut self, output: Value) -> Result<NativeFrame, VmError> {
        let Frame::Native(mut frame) = *self.active.frames.data.last().unwrap() else {
            unreachable!()
        };
        self.put(frame.roots, NativeFrame::CONTINUATION_START, output)?;
        frame.derived_output = Some(output);
        frame.continuation_len = 1;
        Ok(frame)
    }

    pub(super) fn push_reactive_read(
        &mut self,
        caller: &ScriptFrame,
        read: ReactiveRead,
    ) -> Result<(), VmError> {
        let ret = ReturnTo::ReactiveRead {
            frame: caller.id,
            call: caller.pc,
        };
        match read {
            ReactiveRead::Native {
                output,
                native,
                arguments,
                count,
                location,
            } => {
                let site = NativeSite {
                    module: caller.module,
                    context: caller.context,
                    effects: caller.effects,
                    location,
                    ret,
                };
                self.push_native(native, ArgSource::None, count, site)?;
                self.initialize_frame(|vm| {
                    let mut frame = vm.retain_observer_output(output)?;
                    // Copy the observer's arguments directly into its admitted window.
                    for index in 0..count {
                        vm.put(frame.args, index * 2, Value::int(-1))?;
                        let value = vm.heap.sequence_get(arguments, index)?;
                        vm.put(frame.args, index * 2 + 1, value)?;
                    }
                    frame.phase = NativePhase::Bind(ArgumentBinding::new(0));
                    *vm.active.frames.data.last_mut().unwrap() = Frame::Native(frame);
                    vm.heap.claim_derived(output)?;
                    vm.derived_starts += 1;
                    Ok(())
                })
            }
        }
    }

    /// Implement the standard read-only derived-value contract. Admitted parameterless
    /// expressions retain their script instructions and may defer the native bridge
    /// until this same commit continuation. `standard_derived_commit` registration
    /// permits the VM to absorb an existing compact observer's commit ticket;
    /// custom observers use `call_reactive` and retain host interception.
    pub fn respond_derive(&mut self, ticket: HostTicket) -> Result<(), VmError> {
        let native = self.select_ticket(ticket)?;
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
        Ok(())
    }

    pub fn reactive_output(&self, ticket: HostTicket) -> Result<Option<Value>, VmError> {
        Ok(self.ticket(ticket)?.derived_output)
    }

    /// A scheduled observer owns its output before its first native admission,
    /// including a budget yield between next_derived and begin_derived.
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
        if self
            .heap
            .host_payload(output, DerivedSlot::Function as u32)?
            .same_bits(Value::NULL)
        {
            let arguments = self.heap.alloc_array(&[])?;
            for &value in native.bound_arguments(&self.active.stack)? {
                self.heap.array_push(arguments, value)?;
            }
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
            self.heap.end_derived(output)?;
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
    /// Standard compact expressions enter their commit continuation after the
    /// budgeted script phase. The native registration controls host interception;
    /// both paths retain ordinary GC and snapshot ownership.
    pub fn start_derived(&mut self, output: Value, owner: RootOwner) -> Result<TaskId, VmError> {
        self.observer_uses_compact_frame(output)?;
        let observer = self.heap.read_object(output)?;
        let arguments = observer.host_payload(DerivedSlot::Arguments as u32)?;
        let count = self.heap.sequence_len(arguments)?;
        let mut args = ChargedVec::new(&self.heap.budget_usage(), count as usize)?;
        let values = self.heap.read_object(arguments)?;
        for index in 0..count {
            args.data.push(values.sequence_get(index)?);
        }
        let function = observer_function(observer)?;
        let location = self.observer_location(observer)?;
        self.heap.root_insertion_barrier(output)?;
        self.start_task(function, None, &args.data, owner, Context::Ordinary, |vm| {
            let mut frame = vm.retain_observer_output(output)?;
            frame.location = location;
            *vm.active.frames.data.last_mut().unwrap() = Frame::Native(frame);
            vm.derived_starts += 1;
            Ok(())
        })
    }
}
