//! Frame capture requests. The host supplies pixels; the language owns no GPU handles.
use super::queue::ChargedQueue;
use super::{AdapterError, HostTicket, Session, results};
use aside_vm::{Heap, RootKind, RootToken, Value, ValueTag};

pub(super) fn describe(api: &mut aside_host::source::Api) {
    use aside_compiler::semantic::TypeHint;
    use aside_host::source::{named, nullable};
    api.refine(
        "reel::stage::capture",
        named("reel::types::Capture"),
        &[
            ("width", nullable(TypeHint::Int)),
            ("height", nullable(TypeHint::Int)),
            ("owner", super::scopes::owner_type()),
        ],
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureId {
    pub session: crate::SessionIdentity,
    pub serial: u64,
}
#[derive(Clone, Debug)]
pub struct CaptureRequest {
    pub id: CaptureId,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

struct Pending {
    request: CaptureRequest,
    root: RootToken,
    claimed: bool,
}
#[derive(Default)]
pub(super) struct Captures {
    serial: u64,
    pending: ChargedQueue<Pending>,
}

impl Captures {
    pub(super) fn discard_pending(&mut self) {
        self.pending = Default::default();
    }
}

impl Session {
    /// Whether a capture is queued for the host to claim.
    pub fn has_capture_requests(&self) -> bool {
        self.active() && self.requests.captures.pending.iter().any(|p| !p.claimed)
    }
    pub(super) fn dispatch_capture(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        if ticket.context.no_wait || ticket.context.init || ticket.context.derived {
            return Err(AdapterError::Vm(aside_vm::executor::VmError::Effect));
        }
        let args = self.vm.host_arguments(ticket)?;
        let dimension = |value: Value| -> Result<Option<u32>, AdapterError> {
            if value.tag() == ValueTag::Null {
                return Ok(None);
            }
            value
                .as_int()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| *n > 0)
                .map(Some)
                .ok_or(AdapterError::Input(
                    "capture dimensions must be positive integers",
                ))
        };
        let width = dimension(args[0])?;
        let height = dimension(args[1])?;
        let owner = self.activity_owner(ticket.task, args[2])?;
        let captures = &mut self.requests.captures;
        captures.pending.reserve_one(self.vm.heap())?;
        let value = self.fg.results.create_capture(&mut self.vm, owner)?;
        let root = self
            .vm
            .heap_mut()
            .add_root(self.fg.root_owner, RootKind::Host, value)?;
        captures.serial += 1;
        captures.pending.push_reserved(Pending {
            request: CaptureRequest {
                id: CaptureId {
                    session: self.owner.identity,
                    serial: captures.serial,
                },
                width,
                height,
            },
            root,
            claimed: false,
        });
        self.respond_ready(ticket, value)
    }

    /// Claim the oldest queued capture that still has a live owner.
    pub fn take_capture_request(&mut self) -> Result<Option<CaptureRequest>, AdapterError> {
        if !self.active() {
            return Ok(None);
        }
        self.requests
            .captures
            .retire_cancelled(self.vm.heap_mut())?;
        let Some(pending) = self
            .requests
            .captures
            .pending
            .iter_mut()
            .find(|p| !p.claimed)
        else {
            return Ok(None);
        };
        pending.claimed = true;
        Ok(Some(pending.request.clone()))
    }

    fn claimed_capture(&mut self, id: CaptureId) -> Result<Option<(usize, Value)>, AdapterError> {
        if !self.accepts(id.session) {
            return Ok(None);
        }
        self.requests.captures.claimed(self.vm.heap_mut(), id)
    }

    /// Whether the host can still deliver this claimed capture. Once the VM
    /// accepts the response, this returns false even if the script is waiting.
    pub fn capture_pending(&mut self, id: CaptureId) -> Result<bool, AdapterError> {
        Ok(self.claimed_capture(id)?.is_some())
    }

    /// Accept one response to a claimed capture. Stale, cancelled and duplicate
    /// responses return false without replacing a result already owned by the VM.
    pub(super) fn complete_capture_request(
        &mut self,
        id: CaptureId,
        result: Result<reel_core::budget::OwnedBytes, String>,
    ) -> Result<bool, AdapterError> {
        let Some((index, object)) = self.claimed_capture(id)? else {
            return Ok(false);
        };
        let heap = self.vm.heap_mut();
        results::finish_bytes(heap, object, result)?;
        self.fg.results.changed();
        self.requests.captures.release(heap, index)?;
        Ok(true)
    }
}

impl Captures {
    pub fn active(&self) -> bool {
        !self.pending.is_empty()
    }

    fn claimed(
        &mut self,
        heap: &mut Heap,
        id: CaptureId,
    ) -> Result<Option<(usize, Value)>, AdapterError> {
        let Some((index, pending)) = self
            .pending
            .iter()
            .enumerate()
            .find(|(_, p)| p.request.id == id && p.claimed)
        else {
            return Ok(None);
        };
        let object = heap.root_value(pending.root)?;
        if results::pending(heap, object)? {
            return Ok(Some((index, object)));
        }
        self.release(heap, index)?;
        Ok(None)
    }

    fn retire_cancelled(&mut self, heap: &mut Heap) -> Result<(), AdapterError> {
        for i in (0..self.pending.len()).rev() {
            let object = heap.root_value(self.pending[i].root)?;
            if !results::pending(heap, object)? {
                self.release(heap, i)?;
            }
        }
        Ok(())
    }

    fn release(&mut self, heap: &mut Heap, index: usize) -> Result<(), AdapterError> {
        let pending = self.pending.remove(index).unwrap();
        self.pending.release_if_empty();
        heap.release_root(pending.root)?;
        Ok(())
    }
}
