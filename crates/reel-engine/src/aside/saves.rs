//! Session requests; the host owns storage and commits restored candidates.
mod history;
use super::budget::transfer_bytes;
use super::queue::ChargedQueue;
use super::{AdapterError, CallReader, HostTicket, SessionVm, observable, results, text};
use super::{NativeBudget, NativeDispatch, data};
use aside_vm::{
    Heap, HeapReservation, RootKind, RootOwner, RootToken, Value, ValueTag, executor::Vm,
};
pub use history::HistoryJump;
pub(super) use history::HistoryWindow;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub(super) fn describe(api: &mut aside_host::source::Api) {
    use aside_compiler::semantic::TypeHint;
    use aside_host::source::{Member, named, nullable};
    let operation = named("reel::types::Operation");
    api.refine(
        "reel::saves::save",
        operation.clone(),
        &[
            ("slot", TypeHint::String),
            ("title", nullable(TypeHint::String)),
            ("thumbnail", nullable(named("Bytes"))),
        ],
    );
    for method in ["load", "delete", "thumbnail"] {
        api.refine(
            &format!("reel::saves::{method}"),
            operation.clone(),
            &[("slot", TypeHint::String)],
        );
    }
    api.refine("reel::saves::list", operation.clone(), &[]);
    api.refine(
        "reel::saves::jump",
        operation.clone(),
        &[("group", TypeHint::Int)],
    );
    api.refine(
        "reel::saves::can_jump",
        TypeHint::Bool,
        &[("group", TypeHint::Int)],
    );
    api.refine(
        "reel::saves::track_history",
        TypeHint::Null,
        &[("enabled", TypeHint::Bool)],
    );
    api.refine(
        "reel::saves::copy",
        operation.clone(),
        &[
            ("source", TypeHint::String),
            ("destination", TypeHint::String),
        ],
    );
    for method in ["read", "write", "delete"] {
        api.refine(
            &format!("reel::persistent::{method}"),
            operation.clone(),
            &[("key", TypeHint::String)],
        );
    }
    let descriptor = api
        .types
        .iter_mut()
        .find(|ty| ty.name == "reel::types::Operation")
        .expect("registered save operation type");
    for (name, ty, documentation) in [
        (
            "status",
            TypeHint::String,
            "The storage request's current status: pending, succeeded or failed.",
        ),
        (
            "error",
            nullable(TypeHint::String),
            "The storage failure message, or null before failure.",
        ),
    ] {
        descriptor.members.push(Member::field(
            &descriptor.name,
            name,
            ty,
            None,
            documentation,
            None,
        ));
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveRequestId {
    pub session: crate::SessionIdentity,
    pub serial: u64,
}

#[derive(Clone, Debug)]
pub enum SaveOperation {
    Save {
        slot: String,
        title: String,
        thumbnail: Option<Arc<data::DataDocument>>,
    },
    Load {
        slot: String,
    },
    /// Restore an in-memory dialogue checkpoint.
    Jump {
        group: u64,
    },
    /// Copy a committed slot without capturing the running session.
    Copy {
        source: String,
        destination: String,
    },
    Delete {
        slot: String,
    },
    List,
    Thumbnail {
        slot: String,
    },
    ReadData {
        key: String,
    },
    WriteData {
        key: String,
        data: Arc<data::DataDocument>,
    },
    DeleteData {
        key: String,
    },
}
#[derive(Clone, Debug)]
pub struct SaveRequest {
    pub id: SaveRequestId,
    pub operation: SaveOperation,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SaveSlot {
    pub id: String,
    pub title: String,
    /// UTC Unix seconds, assigned by storage when committing the slot.
    pub saved_at: u64,
    pub has_thumbnail: bool,
}
pub enum SaveResult {
    Done,
    Slots(Vec<SaveSlot>),
    Failed(String),
    Data(Option<Arc<data::DataDocument>>),
    Value(Value),
}

// Claiming transfers the operation to the host. Accepting a data response
// transfers its roots and reservation from the claim into the restore FIFO.
struct Pending {
    serial: u64,
    operation: Option<SaveOperation>,
    reply: Reply,
}

struct Reply {
    root: RootToken,
    fallback: Option<RootToken>,
    _charge: Option<HeapReservation>,
}

struct Restoring {
    reply: Reply,
    graph: data::Restore,
}

#[derive(Default)]
pub(super) struct Saves {
    serial: u64,
    pending: ChargedQueue<Pending>,
    restores: ChargedQueue<Restoring>,
}

impl Saves {
    pub(super) fn active(&self) -> bool {
        !self.pending.is_empty() || !self.restores.is_empty()
    }

    fn claim(&mut self, session: crate::SessionIdentity) -> Option<SaveRequest> {
        self.pending.iter_mut().find_map(|pending| {
            Some(SaveRequest {
                id: SaveRequestId {
                    session,
                    serial: pending.serial,
                },
                operation: pending.operation.take()?,
            })
        })
    }

    fn accept(
        &mut self,
        heap: &mut Heap,
        owner: RootOwner,
        results: &mut results::Results,
        serial: u64,
        result: SaveResult,
    ) -> Result<bool, AdapterError> {
        let Some(index) = self
            .pending
            .iter()
            .position(|p| p.serial == serial && p.operation.is_none())
        else {
            return Ok(false);
        };
        let result = if let SaveResult::Data(Some(data)) = result {
            let prepared = self
                .restores
                .reserve_one(heap)
                .and_then(|()| data::Restore::new(heap, owner, data));
            match prepared {
                Ok(graph) => {
                    let reply = self.pending.remove(index).unwrap().reply;
                    self.pending.release_if_empty();
                    self.restores.push_reserved(Restoring { reply, graph });
                    return Ok(true);
                }
                Err(error) => SaveResult::Failed(error.to_string()),
            }
        } else {
            result
        };
        self.pending[index].reply.complete(heap, result)?;
        self.pending.remove(index);
        self.pending.release_if_empty();
        results.changed();
        Ok(true)
    }

    fn advance(
        &mut self,
        vm: &mut Vm,
        results: &mut results::Results,
        work: u32,
    ) -> Result<(), AdapterError> {
        let Some(current) = self.restores.iter_mut().next() else {
            return Ok(());
        };
        let chunk = transfer_bytes(vm);
        let heap = vm.heap_mut();
        let result = match current.graph.step(heap, work, chunk) {
            Ok(None) => return Ok(()),
            Ok(Some(value)) => SaveResult::Value(value),
            Err(error) => SaveResult::Failed(error.to_string()),
        };
        current.reply.complete(heap, result)?;
        let finished = self.restores.pop_front().unwrap();
        finished.graph.release(heap)?;
        self.restores.release_if_empty();
        results.changed();
        Ok(())
    }
}

struct Captured {
    data: Arc<data::DataDocument>,
    charge: HeapReservation,
}

fn capture_argument(
    reader: &mut Option<CallReader>,
    vm: &aside_vm::executor::Vm,
    source: Value,
    work: u32,
) -> Result<(Option<Captured>, u32), AdapterError> {
    let mut capture = match reader.take() {
        Some(CallReader::Capture(capture)) => capture,
        Some(_) => unreachable!("the issued ticket cannot change routes"),
        None => data::Capture::new(vm.heap(), source)?,
    };
    let (complete, spent) = capture.step(vm.heap(), work, transfer_bytes(vm))?;
    if !complete {
        *reader = Some(CallReader::Capture(capture));
        return Ok((None, spent));
    }
    let (data, charge) = capture.finish()?;
    Ok((Some(Captured { data, charge }), spent))
}

impl Reply {
    fn complete(&self, heap: &mut Heap, result: SaveResult) -> Result<(), AdapterError> {
        let object = heap.root_value(self.root)?;
        let (status, error, result) = match result {
            SaveResult::Done => (
                "succeeded",
                Value::NULL,
                results::TaskResult::Returned(Value::NULL),
            ),
            SaveResult::Value(value) => (
                "succeeded",
                Value::NULL,
                results::TaskResult::Returned(value),
            ),
            SaveResult::Data(None) => (
                "succeeded",
                Value::NULL,
                results::TaskResult::Returned(
                    self.fallback
                        .map(|root| heap.root_value(root))
                        .transpose()?
                        .unwrap_or(Value::NULL),
                ),
            ),
            SaveResult::Data(Some(_)) => unreachable!("data graph is restored before settlement"),
            SaveResult::Failed(error) => {
                let error = heap.alloc_string(&error)?;
                ("failed", error, results::TaskResult::Rejected(error))
            }
            SaveResult::Slots(slots) => {
                let array = observable::array(heap)?;
                for slot in slots {
                    let id = heap.alloc_string(&slot.id)?;
                    let title = heap.alloc_string(&slot.title)?;
                    let record = observable::record(
                        heap,
                        &[
                            ("id", id),
                            ("title", title),
                            ("saved_at", Value::int(slot.saved_at as i64)),
                            ("has_thumbnail", Value::bool(slot.has_thumbnail)),
                        ],
                        &[],
                    )?;
                    heap.array_push(array, record)?;
                }
                (
                    "succeeded",
                    Value::NULL,
                    results::TaskResult::Returned(array),
                )
            }
        };
        let status = heap.alloc_string(status)?;
        observable::publish(heap, object, 0, status)?;
        observable::publish(heap, object, 1, error)?;
        results::finish_task(heap, object, result)?;
        heap.release_root(self.root)?;
        if let Some(root) = self.fallback {
            heap.release_root(root)?;
        }
        Ok(())
    }
}

impl SessionVm {
    pub fn has_save_requests(&self) -> bool {
        self.phase.active()
            && self
                .requests
                .saves
                .pending
                .iter()
                .any(|p| p.operation.is_some())
    }

    pub(super) fn dispatch_history_save(
        &mut self,
        session: &crate::Session,
        ticket: HostTicket,
        symbol: &str,
    ) -> Result<NativeDispatch, AdapterError> {
        let arg = self.vm.host_arguments(ticket)?[0];
        let result = if symbol == "reel::saves::track_history" {
            let enabled = arg
                .as_bool()
                .ok_or(AdapterError::Input("history tracking requires a bool"))?;
            if enabled {
                self.history.get_or_insert_default();
            } else {
                self.history = None;
            }
            Value::NULL
        } else {
            let group = arg
                .as_int()
                .and_then(|group| u64::try_from(group).ok())
                .ok_or(AdapterError::Input("history jump requires a group_id"))?;
            if symbol == "reel::saves::jump" {
                self.enqueue_save(ticket, SaveOperation::Jump { group }, None, None)?;
                return Ok(NativeDispatch::Ready { work: 1 });
            }
            Value::bool(
                self.history
                    .as_ref()
                    .and_then(|window| window.record(group))
                    .is_some()
                    && session.view().history.find_interaction(group).is_some(),
            )
        };
        self.respond_ready(ticket, result)?;
        Ok(NativeDispatch::Ready { work: 1 })
    }
    pub(super) fn dispatch_save_availability(
        &mut self,
        ticket: HostTicket,
        budget: NativeBudget,
    ) -> Result<NativeDispatch, AdapterError> {
        let active = self.flow_boundary().and_then(|(task, boundary)| {
            let bound = self.vm.resume_wait_bound(&self.resume, task).ok()?;
            Some((task, boundary, u32::try_from(bound.work).ok()?))
        });
        let work = active.map_or(1, |(_, _, work)| work);
        if budget.with_minimum(work) < work {
            return Ok(NativeDispatch::BudgetYield {
                work: 0,
                required_work: work,
            });
        }
        let available = active.is_some_and(|(task, boundary, _)| {
            self.vm.can_capture_resume(&self.resume, task, boundary)
        });
        self.respond_ready(ticket, Value::bool(available))?;
        Ok(NativeDispatch::Ready { work })
    }

    pub(super) fn dispatch_save(
        &mut self,
        session: &crate::Session,
        ticket: HostTicket,
        symbol: &str,
        work: u32,
    ) -> Result<NativeDispatch, AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let mut charge = None;
        let mut used = 1;
        let operation = if symbol == "reel::saves::list" {
            SaveOperation::List
        } else {
            let slot = text::read_string(self.vm.heap(), args[0])?;
            if slot.is_empty() {
                return Err(AdapterError::Input("save slot must not be empty"));
            }
            match symbol {
                "reel::saves::save" => {
                    let thumbnail = if args[2].tag() == ValueTag::Null {
                        None
                    } else {
                        if self.vm.heap().info(args[2])?.kind != aside_vm::ObjectKind::Bytes {
                            return Err(AdapterError::Input("save thumbnail requires PNG Bytes"));
                        }
                        let (captured, spent) =
                            capture_argument(self.scheduler.reader(), &self.vm, args[2], work)?;
                        used = spent;
                        let Some(captured) = captured else {
                            return Ok(NativeDispatch::Decoding { work: spent });
                        };
                        charge = Some(captured.charge);
                        Some(captured.data)
                    };
                    let title = if args[1].tag() == ValueTag::Null {
                        session
                            .view()
                            .history
                            .last()
                            .and_then(|group| group.lines().last())
                            .map(|line| {
                                line.resolved_text()
                                    .chars()
                                    .take(96)
                                    .take_while(|&ch| ch != '\r' && ch != '\n')
                                    .collect()
                            })
                            .unwrap_or_default()
                    } else {
                        text::read_string(self.vm.heap(), args[1])?
                    };
                    SaveOperation::Save {
                        slot,
                        title,
                        thumbnail,
                    }
                }
                "reel::saves::load" => SaveOperation::Load { slot },
                "reel::saves::copy" => {
                    let destination = text::read_string(self.vm.heap(), args[1])?;
                    if destination.is_empty() {
                        return Err(AdapterError::Input("save destination must not be empty"));
                    }
                    SaveOperation::Copy {
                        source: slot,
                        destination,
                    }
                }
                "reel::saves::delete" => SaveOperation::Delete { slot },
                "reel::saves::thumbnail" => SaveOperation::Thumbnail { slot },
                _ => unreachable!(),
            }
        };
        self.enqueue_save(ticket, operation, None, charge)?;
        Ok(NativeDispatch::Ready { work: used })
    }

    pub(super) fn dispatch_persistent(
        &mut self,
        ticket: HostTicket,
        symbol: &str,
        work: u32,
    ) -> Result<NativeDispatch, AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let key = text::read_string(self.vm.heap(), args[0])?;
        if key.is_empty() {
            return Err(AdapterError::Input("persistent key must not be empty"));
        }
        let mut used = 1;
        let (operation, fallback, charge) = match symbol {
            "reel::persistent::read" => (SaveOperation::ReadData { key }, Some(args[1]), None),
            "reel::persistent::delete" => (SaveOperation::DeleteData { key }, None, None),
            "reel::persistent::write" => {
                let (captured, spent) =
                    capture_argument(self.scheduler.reader(), &self.vm, args[1], work)?;
                used = spent;
                let Some(Captured { data, charge }) = captured else {
                    return Ok(NativeDispatch::Decoding { work: spent });
                };
                (SaveOperation::WriteData { key, data }, None, Some(charge))
            }
            _ => unreachable!(),
        };
        self.enqueue_save(ticket, operation, fallback, charge)?;
        Ok(NativeDispatch::Ready { work: used })
    }

    fn enqueue_save(
        &mut self,
        ticket: HostTicket,
        operation: SaveOperation,
        fallback: Option<Value>,
        charge: Option<HeapReservation>,
    ) -> Result<(), AdapterError> {
        let saves = &mut self.requests.saves;
        let serial = saves
            .serial
            .checked_add(1)
            .ok_or(AdapterError::Input("save request identity exhausted"))?;
        saves.pending.reserve_one(self.vm.heap())?;
        let object = self.results.create_operation(&mut self.vm)?;
        let heap = self.vm.heap_mut();
        let fields = heap.host_fields(object)?;
        let status = heap.alloc_string("pending")?;
        for (i, (key, value)) in [("status", status), ("error", Value::NULL)]
            .into_iter()
            .enumerate()
        {
            let key = heap.alloc_string(key)?;
            heap.dict_store(fields, i as u32, key, value)?;
        }
        heap.observe_host_properties(object, 0, 2)?;
        let root = heap.add_root(self.root_owner, RootKind::Host, object)?;
        let fallback = match fallback {
            Some(value) => match heap.add_root(self.root_owner, RootKind::Host, value) {
                Ok(fallback) => Some(fallback),
                Err(error) => {
                    heap.release_root(root)?;
                    return Err(error.into());
                }
            },
            None => None,
        };
        saves.serial = serial;
        saves.pending.push_reserved(Pending {
            serial,
            operation: Some(operation),
            reply: Reply {
                root,
                fallback,
                _charge: charge,
            },
        });
        self.respond_ready(ticket, object)
    }

    /// Claim once, in submission order. Claimed writes belong to the host service.
    pub fn take_save_request(&mut self) -> Option<SaveRequest> {
        if !self.phase.active() {
            return None;
        }
        self.requests.saves.claim(self.owner.identity)
    }

    /// Accept one response to a claimed request. Further deliveries return false
    /// even while the VM is rebuilding the first response.
    pub fn complete_save_request(
        &mut self,
        id: SaveRequestId,
        result: SaveResult,
    ) -> Result<bool, AdapterError> {
        if !self.accepts(id.session) {
            return Ok(false);
        }
        self.requests.saves.accept(
            self.vm.heap_mut(),
            self.root_owner,
            &mut self.results,
            id.serial,
            result,
        )
    }

    /// Whether accepted read responses still need incremental reconstruction.
    pub fn save_results_pending(&self) -> bool {
        !self.requests.saves.restores.is_empty()
    }

    /// Rebuild a read result under the same work budget as other VM adapters.
    pub fn maintain_save_results(&mut self, work: u32) -> Result<(), AdapterError> {
        self.requests
            .saves
            .advance(&mut self.vm, &mut self.results, work)
    }
}

aside_host::native_documentation! {
    pub(super) fn documentation {
        /// Report whether the main story is waiting at a verified save point.
        /// Query when opening a save menu. The save request captures its data and
        /// reports storage and data errors through the returned operation.
        "reel::saves::can_capture";
        /// Retain a bounded window of recent dialogue checkpoints in this story.
        /// Call from the story Root when the game offers history jump buttons.
        "reel::saves::track_history";
        /// Report whether a history entry's `group_id` has a retained checkpoint.
        "reel::saves::can_jump";
        /// Restore the retained checkpoint for a history entry's `group_id`.
        /// Failure rejects the operation in the current session. A successful
        /// jump replaces the session, just as loading a save does.
        "reel::saves::jump";
        /// Save the current session to a nonempty slot identifier.
        /// Omit `title` to use up to 96 characters from the first line of the most recent
        /// transcript entry. An explicit title, including an empty string, takes precedence.
        /// `thumbnail` is null or PNG Bytes, commonly obtained from `stage.capture`.
        /// Returns an awaitable operation with reactive
        /// `status` and `error` fields. Awaiting yields null on success and throws on
        /// storage failure. Loading rebuilds the current Root and reconnects the saved
        /// business point. Host-claimed writes continue independently of the requesting
        /// UI's node lifetime.
        "reel::saves::save";
        /// Request restoration of a nonempty save slot and return an awaitable operation.
        /// A successful load rebuilds the current Root with the saved State and point;
        /// code after this request does not continue in the old session. Failure rejects
        /// the operation and remains catchable in the requesting session.
        "reel::saves::load";
        /// Copy an existing committed slot to another nonempty slot identifier.
        /// Preserves the saved checkpoint, title, timestamp and thumbnail and
        /// atomically replaces the destination. The current session keeps running.
        /// Returns a session-owned operation; awaiting yields null on success or
        /// throws on missing source or storage failure. Equal identifiers validate
        /// the source and succeed without writing. Accepted copies follow the same
        /// storage ordering and lifetime as saves and deletes.
        "reel::saves::copy";
        /// Delete a nonempty save slot identifier and return a session-owned operation.
        /// Awaiting yields null after deletion or throws on storage failure.
        /// This affects story save slots rather than persistent key/value records.
        "reel::saves::delete";
        /// Return a session-owned awaitable operation listing available save slots.
        /// Awaiting yields records with `id`, `title`, `saved_at` (UTC Unix seconds)
        /// and `has_thumbnail`. Storage failures reject the operation.
        "reel::saves::list";
        /// Read a nonempty save slot's thumbnail through a session-owned operation.
        /// Awaiting yields the PNG Bytes or null when no thumbnail is available.
        /// The bytes can be used as an image source; storage failures throw.
        "reel::saves::thumbnail";
    }
}
