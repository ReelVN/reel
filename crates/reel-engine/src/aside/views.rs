//! A stable stage container with dependency-driven component construction.
use super::*;

impl Session {
    pub(super) fn dispatch_view(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        match ticket.input {
            NativeInput::Entry => {
                let build = self.vm.host_arguments(ticket)?[0];
                let (output, node) = if let Some(output) = self.vm.reactive_output(ticket)? {
                    let node = self.vm.heap().derived_state(output)?;
                    if self.fg.stage.id(self.vm.heap(), node).is_err() {
                        self.vm.heap_mut().disconnect_derived(output)?;
                        return self.respond_ready(ticket, Value::NULL);
                    }
                    (output, node)
                } else {
                    let origin = self.stage_origin(ticket);
                    let (args, heap) = self.vm.host_arguments_and_heap(ticket)?;
                    let node =
                        self.fg.stage
                            .create(heap, stage::shape::Shape::Stack, &args[1..], origin)?;
                    let output = heap.alloc_derived(build)?;
                    heap.set_derived_state(output, node)?;
                    heap.set_host_payload(node, stage::node_payload::VIEW_OR_INPUT, output)?;
                    (output, node)
                };
                self.call_reactive(ticket, output, build, false, &[output, node])
            }
            NativeInput::CallbackReturned => {
                let retained = self.vm.host_continuation(ticket)?;
                let (output, node) = (retained[0], retained[1]);
                let child = self.vm.host_resume_value(ticket)?;
                // Keep the last mounted subtree until both computation and mount admission succeed.
                let result = self
                    .vm
                    .heap_mut()
                    .commit_derived(output, node)
                    .map_err(AdapterError::from)
                    .and_then(|()| self.fg.stage.replace_view(self.vm.heap_mut(), node, child));
                self.vm.heap_mut().end_derived(output)?;
                result?;
                self.respond_ready(ticket, node)
            }
            NativeInput::CallbackFault => {
                let output = self.vm.host_continuation(ticket)?[0];
                self.vm.heap_mut().end_derived(output)?;
                self.forward_host_fault(ticket)
            }
            _ => Err(AdapterError::Input("view continuation")),
        }
    }
}
