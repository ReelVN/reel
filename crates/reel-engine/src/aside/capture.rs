//! Frame capture requests. The host supplies pixels; the language owns no GPU handles.
use super::{AdapterError, HostTicket, SessionVm, data, results, text};
use aside_vm::{HeapReservation, RootKind, RootToken, Value, ValueTag};
use std::{collections::VecDeque, sync::Arc};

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

// The script result owns cancellation and terminal status. Maintenance retires
// the request and its roots once that result is no longer pending.
enum RequestState {
    Queued,
    Claimed,
    Restoring(data::Restore),
}

struct Pending {
    request: CaptureRequest,
    root: RootToken,
    state: RequestState,
}
#[derive(Default)]
pub(super) struct Captures {
    serial: u64,
    pending: VecDeque<Pending>,
    charge: Option<HeapReservation>,
}
impl Captures {
    pub fn active(&self) -> bool {
        !self.pending.is_empty()
    }

    fn release_empty_queue(&mut self) {
        if self.pending.is_empty() {
            self.pending.shrink_to_fit();
            self.charge = None;
        }
    }
}

impl SessionVm {
    /// Whether a capture is queued for the host to claim.
    pub fn has_capture_requests(&self) -> bool {
        !self.revoked
            && self
                .captures
                .pending
                .iter()
                .any(|p| matches!(p.state, RequestState::Queued))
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
        results::reserve_queue(
            self.vm.heap(),
            &mut self.captures.pending,
            &mut self.captures.charge,
        )?;
        let value = self.results.create_capture(&mut self.vm, owner)?;
        let root = self
            .vm
            .heap_mut()
            .add_root(self.root_owner, RootKind::Host, value)?;
        self.captures.serial += 1;
        self.captures.pending.push_back(Pending {
            request: CaptureRequest {
                id: CaptureId {
                    session: self.identity,
                    serial: self.captures.serial,
                },
                width,
                height,
            },
            root,
            state: RequestState::Queued,
        });
        self.respond_ready(ticket, value)
    }

    pub(super) fn reject_bootstrap_capture(
        &mut self,
        object: Value,
    ) -> Result<Option<Value>, AdapterError> {
        // A claimed capture or a reply already being decoded has a producer.
        for (index, pending) in self.captures.pending.iter().enumerate().rev() {
            if matches!(pending.state, RequestState::Queued)
                && self.vm.heap().root_value(pending.root)?.same_bits(object)
            {
                let error = self.reject_result(
                    object,
                    "cannot await a capture before run_flow during restore",
                )?;
                let pending = self.captures.pending.remove(index).unwrap();
                self.vm.heap_mut().release_root(pending.root)?;
                self.captures.release_empty_queue();
                return Ok(Some(error));
            }
        }
        Ok(None)
    }

    /// Claim the oldest queued capture that still has a live owner.
    pub fn take_capture_request(&mut self) -> Result<Option<CaptureRequest>, AdapterError> {
        self.maintain_capture_results(0)?;
        let Some(pending) = self
            .captures
            .pending
            .iter_mut()
            .find(|p| matches!(p.state, RequestState::Queued))
        else {
            return Ok(None);
        };
        pending.state = RequestState::Claimed;
        Ok(Some(pending.request.clone()))
    }

    fn claimed_capture(&mut self, id: CaptureId) -> Result<Option<(usize, Value)>, AdapterError> {
        if self.revoked || id.session != self.identity {
            return Ok(None);
        }
        let Some((index, pending)) = self
            .captures
            .pending
            .iter()
            .enumerate()
            .find(|(_, p)| p.request.id == id && matches!(p.state, RequestState::Claimed))
        else {
            return Ok(None);
        };
        let object = self.vm.heap().root_value(pending.root)?;
        Ok(results::pending(self.vm.heap_mut(), object)?.then_some((index, object)))
    }

    /// Whether the host can still deliver this claimed capture. Once the VM
    /// accepts the response, this returns false even if the script is waiting.
    pub fn capture_pending(&mut self, id: CaptureId) -> Result<bool, AdapterError> {
        Ok(self.claimed_capture(id)?.is_some())
    }

    /// Accept one response to a claimed capture. Stale, cancelled and duplicate
    /// responses return false without replacing a result already owned by the VM.
    pub fn complete_capture_request(
        &mut self,
        id: CaptureId,
        result: Result<Vec<u8>, String>,
    ) -> Result<bool, AdapterError> {
        let Some((index, object)) = self.claimed_capture(id)? else {
            return Ok(false);
        };
        let result = result.and_then(|bytes| {
            data::Restore::new(
                self.vm.heap_mut(),
                self.root_owner,
                Arc::new(data::DataDocument::from_bytes(bytes)),
            )
            .map_err(|e| e.to_string())
        });
        match result {
            Ok(restore) => self.captures.pending[index].state = RequestState::Restoring(restore),
            Err(message) => {
                self.reject_result(object, &message)?;
            }
        }
        Ok(true)
    }

    /// Whether the VM still has accepted capture bytes to rebuild or release.
    pub fn capture_results_pending(&self) -> bool {
        self.captures
            .pending
            .iter()
            .any(|p| matches!(p.state, RequestState::Restoring(_)))
    }

    /// Advance one accepted response and retire settled or cancelled captures.
    /// A zero work budget only performs retirement.
    pub fn maintain_capture_results(&mut self, work: u32) -> Result<(), AdapterError> {
        let mut remaining = work;
        let count = self.captures.pending.len();
        for _ in 0..count {
            let mut pending = self.captures.pending.pop_front().unwrap();
            let object = self.vm.heap().root_value(pending.root)?;
            let mut keep = results::pending(self.vm.heap_mut(), object)?;
            if keep
                && remaining != 0
                && let RequestState::Restoring(restore) = &mut pending.state
            {
                let result = restore.step(self.vm.heap_mut(), remaining, self.read_limit);
                remaining = 0;
                if !matches!(result, Ok(false)) {
                    let result = match result {
                        Ok(true) => {
                            let root = restore.value_root(self.vm.heap_mut(), self.root_owner)?;
                            let value = self.vm.heap().root_value(root)?;
                            results::finish_task(
                                self.vm.heap_mut(),
                                object,
                                results::TaskResult::Returned(value),
                            )?;
                            self.vm.heap_mut().release_root(root)?;
                            Ok(())
                        }
                        Err(error) => {
                            let value = text::alloc_string(
                                self.vm.heap_mut(),
                                &error.to_string(),
                                self.read_limit,
                            )?;
                            results::finish_task(
                                self.vm.heap_mut(),
                                object,
                                results::TaskResult::Rejected(value),
                            )
                        }
                        _ => unreachable!(),
                    };
                    result?;
                    keep = false;
                    self.results.changed();
                }
            }
            if keep {
                self.captures.pending.push_back(pending);
            } else {
                if let RequestState::Restoring(restore) = pending.state {
                    restore.release(self.vm.heap_mut())?;
                }
                self.vm.heap_mut().release_root(pending.root)?;
                self.results.changed();
            }
        }
        self.captures.release_empty_queue();
        Ok(())
    }
}

aside_host::native_documentation! {
    pub(super) fn documentation {
        /// Request a PNG image of an accepted stage frame and return an awaitable result.
        /// Optional width/height are positive pixel integers; omitted dimensions follow the
        /// accepted frame's aspect ratio and physical size. Awaiting yields PNG Bytes suitable
        /// for an image source or a save thumbnail. The host waits for the requested stage
        /// presentation and resource readiness before selecting the frame.
        /// Nodes with `capture_included: false` omit their complete subtree, including
        /// retained transition content, using inclusion frozen in that accepted frame.
        /// Normal presentation is unchanged. `owner` defaults to the current scope owner;
        /// retirement cancels the result, while host capture failures reject it.
        "reel::stage::capture";
    }
}
