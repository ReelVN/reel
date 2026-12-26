//! Slot and persistent data requests handled by the player's storage service.
use super::budget::transfer_bytes;
use super::queue::ChargedQueue;
use super::{AdapterError, CallReader, HostTicket, Session, observable, results, text};
use super::{NativeBudget, NativeDispatch, data};
use aside_vm::{Heap, HeapReservation, RootKind, RootOwner, RootToken, Value, ValueTag, executor::Vm};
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
            ("thumbnail", nullable(named("bytes"))),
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
    /// Replay a chapter to a retained dialogue group.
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
    pub(super) fn exchange_pending(&mut self, other: &mut Self) {
        // Claims keep session-wide serial numbers even when the draft is discarded.
        std::mem::swap(&mut self.pending, &mut other.pending);
        std::mem::swap(&mut self.restores, &mut other.restores);
    }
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
        vm: &mut Vm,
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
                .reserve_one(vm.heap())
                .and_then(|()| data::Restore::new(vm, owner, data, false));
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
        self.pending[index].reply.complete(vm.heap_mut(), result)?;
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

impl Session {
    pub fn has_save_requests(&self) -> bool {
        self.active()
            && self
                .requests
                .saves
                .pending
                .iter()
                .any(|p| p.operation.is_some())
    }

    pub(super) fn dispatch_history_save(
        &mut self,
        ticket: HostTicket,
        symbol: &str,
    ) -> Result<NativeDispatch, AdapterError> {
        let arg = self.vm.host_arguments(ticket)?[0];
        let result = if symbol == "reel::saves::track_history" {
            let enabled = arg
                .as_bool()
                .ok_or(AdapterError::Input("history tracking requires a bool"))?;
            self.story.track_history(enabled);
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
                self.story.can_jump(group)
                    && self
                        .reading
                        .view()
                        .history
                        .find_interaction(group)
                        .is_some(),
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
        budget.run_atomic(1, || {
            self.respond_ready(ticket, Value::bool(self.story.can_save()))
        })
    }

    pub(super) fn dispatch_save(
        &mut self,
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
                            return Err(AdapterError::Input("save thumbnail requires WebP bytes"));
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
                        self.reading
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

    fn new_operation(&mut self) -> Result<Value, AdapterError> {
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
        Ok(object)
    }

    pub(super) fn completed_operation(
        &mut self,
        outcome: Result<Value, Value>,
    ) -> Result<Value, AdapterError> {
        let object = self.new_operation()?;
        let heap = self.vm.heap_mut();
        let (status, error, result) = match outcome {
            Ok(value) => (
                "succeeded",
                Value::NULL,
                results::TaskResult::Returned(value),
            ),
            Err(error) => ("failed", error, results::TaskResult::Rejected(error)),
        };
        let status = heap.alloc_string(status)?;
        observable::publish(heap, object, 0, status)?;
        observable::publish(heap, object, 1, error)?;
        results::finish_task(heap, object, result)?;
        Ok(object)
    }

    fn enqueue_save(
        &mut self,
        ticket: HostTicket,
        operation: SaveOperation,
        fallback: Option<Value>,
        charge: Option<HeapReservation>,
    ) -> Result<(), AdapterError> {
        if self.jumping()
            && !matches!(
                operation,
                SaveOperation::ReadData { .. } | SaveOperation::List | SaveOperation::Thumbnail { .. }
            )
        {
            return Err(AdapterError::Input(
                "only storage reads are allowed during replay setup",
            ));
        }
        let saves = &mut self.requests.saves;
        let serial = saves
            .serial
            .checked_add(1)
            .ok_or(AdapterError::Input("save request identity exhausted"))?;
        saves.pending.reserve_one(self.vm.heap())?;
        let object = self.new_operation()?;
        let saves = &mut self.requests.saves;
        let heap = self.vm.heap_mut();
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
        if !self.active() {
            return None;
        }
        self.requests.saves.claim(self.owner.identity)
    }

    /// Accept one response to a claimed request. Further deliveries return false
    /// even while the VM is rebuilding the first response.
    pub(super) fn complete_save_request(
        &mut self,
        id: SaveRequestId,
        result: SaveResult,
    ) -> Result<bool, AdapterError> {
        if !self.accepts(id.session) {
            return Ok(false);
        }
        self.requests.saves.accept(
            &mut self.vm,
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
