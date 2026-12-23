//! One checked ticket or delivery for the entire scheduler.
use super::*;

// Ordinary and derived tasks share this single host boundary. Keeping progress
// inline avoids allocating a wrapper each time a native call crosses a slice.
#[expect(
    clippy::large_enum_variant,
    reason = "One reusable slot per session, never queued or cloned"
)]
#[derive(Default)]
pub(super) enum HostHandoff {
    #[default]
    Vacant,
    Call {
        ticket: HostTicket,
        reader: Option<CallReader>,
    },
    Delivery(DeliveryId),
}

pub(in crate::aside) enum CallReader {
    Choice(choice::ChoiceReader),
    RestoredChoice(checkpoint::ChoiceKeys),
    Dialogue(dialogue::DialogueReader),
    Capture(data::Capture),
}

impl Scheduler {
    pub(in crate::aside) fn ticket(&self) -> Option<HostTicket> {
        match &self.handoff {
            HostHandoff::Call { ticket, .. } => Some(*ticket),
            _ => None,
        }
    }

    pub(in crate::aside) fn delivery(&self) -> Option<DeliveryId> {
        match &self.handoff {
            HostHandoff::Delivery(delivery) => Some(*delivery),
            _ => None,
        }
    }

    pub(in crate::aside) fn reader(&mut self) -> &mut Option<CallReader> {
        let HostHandoff::Call { reader, .. } = &mut self.handoff else {
            unreachable!("only a checked host call can decode arguments");
        };
        reader
    }

    pub(super) fn publish(&mut self, outcome: RunOutcome) -> SessionStep {
        debug_assert!(matches!(self.handoff, HostHandoff::Vacant));
        match outcome {
            RunOutcome::HostCall(ticket) => {
                self.handoff = HostHandoff::Call {
                    ticket,
                    reader: None,
                }
            }
            RunOutcome::Returned(id) | RunOutcome::Fault(id) => {
                self.handoff = HostHandoff::Delivery(id)
            }
            _ => {}
        }
        SessionStep::Vm(outcome)
    }

    #[cfg(test)]
    pub(in crate::aside) fn result_root(&self) -> Option<RootToken> {
        self.result_root
    }

    pub(super) fn retain_return(
        &mut self,
        vm: &mut Vm,
        owner: RootOwner,
    ) -> Result<Value, AdapterError> {
        let delivery = self.delivery().ok_or(AdapterError::Input("no delivery"))?;
        if vm.delivery_fault(delivery)?.is_some() {
            return Err(AdapterError::Input("fault delivery"));
        }
        let root = match self.result_root {
            Some(root) => root,
            None => {
                let root = vm.heap_mut().add_root(owner, RootKind::Host, Value::NULL)?;
                self.result_root = Some(root);
                root
            }
        };
        vm.take_delivery_root(delivery, root)?;
        self.handoff = HostHandoff::Vacant;
        self.set_main(None);
        Ok(vm.heap().root_value(root)?)
    }

    // Callback owners need their stage or rooted result retired by the session.
    pub(super) fn discard_delivery(&mut self, vm: &mut Vm) -> Result<Option<usize>, AdapterError> {
        let delivery = self.delivery().ok_or(AdapterError::Input("no delivery"))?;
        vm.discard_delivery(delivery)?;
        self.handoff = HostHandoff::Vacant;
        let task = delivery.task();
        if self.task_id() == Some(task) {
            self.set_main(None);
        } else if self.derived() == Some(task) {
            self.derived = None;
        } else if let Some(index) = self
            .callbacks
            .iter()
            .position(|callback| callback.execution.slice.id == task)
        {
            return Ok(Some(index));
        }
        Ok(None)
    }

    pub(in crate::aside) fn native_call<'a>(
        &'a mut self,
        vm: &'a mut Vm,
        ticket: HostTicket,
    ) -> NativeCall<'a> {
        NativeCall {
            vm,
            ticket,
            handoff: &mut self.handoff,
        }
    }

    pub(in crate::aside) fn retire_issued(
        &mut self,
        heap: &mut aside_vm::Heap,
        task: TaskId,
    ) -> Result<(), AdapterError> {
        if self.ticket().is_some_and(|ticket| ticket.task == task) {
            self.handoff.retire_call(heap)?;
        }
        Ok(())
    }
}

impl HostHandoff {
    // Only a successful VM response or cancellation transfers ownership.
    // A rejected decoder can still own temporary roots at this boundary.
    fn retire_call(&mut self, heap: &mut aside_vm::Heap) -> Result<(), AdapterError> {
        let Self::Call { reader, .. } = std::mem::take(self) else {
            unreachable!("only an issued native call can retire")
        };
        match reader {
            Some(CallReader::Choice(reader)) => reader.release(heap),
            Some(CallReader::RestoredChoice(keys)) => keys.cancel(heap),
            Some(CallReader::Dialogue(reader)) => reader.release(heap),
            Some(CallReader::Capture(_)) | None => Ok(()),
        }
    }
}

// A domain can advance a call without answering it. Only a successful VM
// response retires the scheduler's ticket, including for delegated handlers.
pub(in crate::aside) struct NativeCall<'a> {
    pub(in crate::aside) vm: &'a mut Vm,
    pub(in crate::aside) ticket: HostTicket,
    handoff: &'a mut HostHandoff,
}

impl NativeCall<'_> {
    pub(in crate::aside) fn deliver<T, E>(
        &mut self,
        send: impl FnOnce(&mut Vm, HostTicket) -> Result<T, E>,
    ) -> Result<T, AdapterError>
    where
        AdapterError: From<E>,
    {
        let result = send(self.vm, self.ticket)?;
        self.handoff.retire_call(self.vm.heap_mut())?;
        Ok(result)
    }

    pub(in crate::aside) fn respond(
        mut self,
        response: HostResponse<'_>,
    ) -> Result<(), AdapterError> {
        self.deliver(|vm, ticket| vm.respond(ticket, response))
    }
}
