//! Dependency-driven one-shot condition results.
use super::*;

aside_host::native_documentation! {
    /// Observe a read-only boolean predicate until it first becomes true.
    ///
    /// Observable reads subscribe to dependency changes. False keeps observing;
    /// true resolves the repeatable Awaitable and disconnects its dependencies.
    /// The result exposes cancel() and observable pending. Owner retirement
    /// cancels it; cancelling a consumer removes only that consumer's wait.
    /// Non-observable captures are evaluated once. Predicate faults preserve
    /// their original script location.
    ///
    /// ```aside
    /// fn main() {
    ///     let state = model({ready: true});
    ///     await when(|| state.ready);
    /// }
    /// ```
    pub(super) const DOCUMENTATION;
}

impl Session {
    pub(super) fn dispatch_when(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        match ticket.input {
            NativeInput::Entry => {
                let args = self.vm.host_arguments(ticket)?;
                let predicate = args[0];
                let (output, result, checked) =
                    if let Some(output) = self.vm.reactive_output(ticket)? {
                        let result = self.vm.heap().derived_state(output)?;
                        if !results::pending(self.vm.heap_mut(), result)? {
                            self.vm.heap_mut().disconnect_derived(output)?;
                            return self.respond_ready(ticket, result);
                        }
                        (output, result, self.vm.heap().derived_closure(output)?)
                    } else {
                        if ticket.context.init || ticket.context.no_wait || ticket.context.derived {
                            return Err(AdapterError::Vm(VmError::Effect));
                        }
                        let requested = args[1];
                        let owner = self.activity_owner(ticket.task, requested)?;
                        let result =
                            self.fg.results
                                .create_condition(&mut self.vm, self.fg.root_owner, owner)?;
                        let evaluator = self
                            .natives
                            .evaluate_when
                            .ok_or(AdapterError::Input("condition evaluator missing"))?;
                        let checked = self.vm.bind_native(predicate, evaluator)?;
                        let output = self.vm.heap_mut().alloc_derived(checked)?;
                        self.vm.heap_mut().set_derived_state(output, result)?;
                        results::attach(self.vm.heap_mut(), result, output)?;
                        (output, result, checked)
                    };
                self.call_reactive(ticket, output, checked, true, &[output, result])
            }
            NativeInput::CallbackReturned => {
                let saved = self.vm.host_continuation(ticket)?;
                let (output, result) = (saved[0], saved[1]);
                let value = self.vm.host_resume_value(ticket)?;
                let ready = value.as_bool().expect("condition evaluator returns bool");
                self.vm.heap_mut().commit_derived(output, value)?;
                self.vm.heap_mut().end_derived(output)?;
                if ready {
                    self.fg.results.settle_condition(
                        self.vm.heap_mut(),
                        result,
                        Value::bool(true),
                        false,
                    )?;
                }
                self.respond_ready(ticket, result)
            }
            NativeInput::CallbackFault => {
                let saved = self.vm.host_continuation(ticket)?;
                let (output, result) = (saved[0], saved[1]);
                let fault = self.vm.host_callback_fault(ticket)?.unwrap();
                self.vm.heap_mut().end_derived(output)?;
                self.fg.results.settle_condition(
                    self.vm.heap_mut(),
                    result,
                    fault.as_value(),
                    true,
                )?;
                self.respond_ready(ticket, result)
            }
            _ => Err(AdapterError::Input("when continuation")),
        }
    }

    pub(super) fn evaluate_condition(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        match ticket.input {
            NativeInput::Entry => {
                let predicate = self.vm.host_arguments(ticket)?[0];
                self.call_script(ticket, predicate, &[], 0, &[])
            }
            NativeInput::CallbackReturned => {
                let value = self.vm.host_resume_value(ticket)?;
                if value.as_bool().is_none() {
                    let details = self
                        .vm
                        .heap_mut()
                        .alloc_string("when predicate must return bool")?;
                    self.respond_language_error(ticket, FaultKind::Type, details)
                } else {
                    self.respond_ready(ticket, value)
                }
            }
            NativeInput::CallbackFault => self.forward_host_fault(ticket),
            _ => Err(AdapterError::Input("condition evaluator continuation")),
        }
    }
}
