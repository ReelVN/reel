//! Typed editor operations share the input journal and ordinary native continuation.
use super::*;
use crate::aside::{NativeBudget, NativeCall, NativeDispatch, native_continuation};
use aside_compiler::semantic::TypeHint;
use aside_host::{
    source::{Api, Member, named, nullable},
};
use aside_vm::{
    bytecode::{BuiltinType, Const},
    executor::{HostResponse, HostTicket, NativeInput, Vm},
};

aside_host::native_documentation! {
    /// Select UTF-8 byte endpoints without moving keyboard focus. Null focus collapses
    /// at anchor; out-of-range or non-UTF-8 boundaries fail at this call. The shared
    /// editor snaps display endpoints to cluster starts on the next presentation.
    /// Return the same TextInputNode. Selection changes split undo transactions.
    const SELECT_BYTES;
}
aside_host::native_documentation! {
    /// Select the complete committed text without requesting focus. Return this input.
    const SELECT_ALL;
}
aside_host::native_documentation! {
    /// Restore the preceding edit transaction and its selection. Continuous typing
    /// and same-direction deletion merge; selection moves and IME commits split them.
    /// on_change observes the committed value once. No history leaves the value alone.
    /// Read-only inputs reject mutation. Another task's pending edit or unreplayed
    /// accepted input throws ConcurrentModification before changing the value.
    /// UI shortcuts retain their queue order. Return the same TextInputNode.
    const UNDO;
}
aside_host::native_documentation! {
    /// Reapply the next undone transaction and its selection. A new edit or external
    /// value replacement discards redo. Concurrent pending edits are rejected
    /// before mutation, as with undo. Return the same TextInputNode.
    const REDO;
}

const EDIT_METHODS: [(&str, Command, &str); 4] = [
    ("select_bytes", Command::SelectBytes, SELECT_BYTES),
    ("select_all", Command::SelectAll, SELECT_ALL),
    ("undo", Command::Undo, UNDO),
    ("redo", Command::Redo, REDO),
];

pub(in crate::aside) fn bindings() -> impl Iterator<Item = registry::Binding> {
    use crate::aside::dispatch::Kind;
    use aside_host::ReplayPolicy::Pure;
    EDIT_METHODS
        .into_iter()
        .map(|(name, command, doc)| {
            let receiver = registry::required("receiver");
            let parameters = if matches!(command, Command::SelectBytes) {
                vec![
                    receiver,
                    registry::typed("anchor", BuiltinType::Int),
                    registry::nullable("focus"),
                ]
            } else {
                vec![receiver]
            };
            registry::command(
                Kind::TextInput(command),
                Pure,
                registry::stage_command(format!("reel::text_input::{name}"), parameters),
                doc,
            )
        })
        .chain(std::iter::once_with(|| {
            registry::command(
                Kind::TextInput(Command::Filter),
                Pure,
                super::filter::contract(),
                "",
            )
        }))
}

pub(in crate::aside::stage) fn describe(api: &mut Api, members: &mut Vec<Member>) {
    super::filter::describe(api);
    let owner = "reel::types::TextInputNode";
    for (name, ..) in EDIT_METHODS {
        let symbol = format!("reel::text_input::{name}");
        api.refine(&symbol, named(owner), &[("receiver", named(owner))]);
        if name == "select_bytes" {
            api.refine(
                &symbol,
                named(owner),
                &[
                    ("anchor", TypeHint::Int),
                    ("focus", nullable(TypeHint::Int)),
                ],
            );
        }
        api.native_mut(&symbol).returns_parameter("receiver");
        members.push(Member::method(api.native(&symbol).clone().bound(name)));
    }
    for (index, name) in METRICS.into_iter().enumerate() {
        members.push(Member::field(
            owner,
            name,
            if index < 2 {
                TypeHint::Int
            } else {
                TypeHint::Bool
            },
            None,
            match index {
                0 => "The last committed selection anchor, as a UTF-8 byte offset.",
                1 => "The last committed selection focus, as a UTF-8 byte offset.",
                2 => "Whether the current value has an earlier edit transaction to undo.",
                _ => "Whether the current value has an undone transaction to reapply.",
            },
            Some(if index < 2 {
                Const::Int(0)
            } else {
                Const::Bool(false)
            }),
        ));
    }
}

#[derive(Clone, Copy)]
pub(in crate::aside) enum Command {
    SelectBytes,
    SelectAll,
    Undo,
    Redo,
    Filter,
}

pub(in crate::aside) type Change = (reel_ui::stage::NodeId, Value, Value, Value);

pub(super) fn blocked(required_work: u32) -> NativeDispatch {
    NativeDispatch::BudgetYield {
        work: 0,
        required_work,
    }
}

pub(super) fn defer(
    call: NativeCall<'_>,
    stage: u64,
    values: &[Value],
    work: u32,
) -> Result<(NativeDispatch, Option<Change>), AdapterError> {
    call.respond(HostResponse::Continue(native_continuation(stage, values)))?;
    Ok((NativeDispatch::Decoding { work }, None))
}

pub(super) fn respond_changed(
    call: NativeCall<'_>,
    id: reel_ui::stage::NodeId,
    receiver: Value,
    value: Value,
    work: u32,
) -> Result<(NativeDispatch, Option<Change>), AdapterError> {
    let callback = call.vm.heap().host_property(PropertyId {
        host: receiver,
        field: TextInputField::OnChange.index() as u32,
    })?;
    call.respond(HostResponse::Ready(receiver))?;
    Ok((
        NativeDispatch::Ready { work },
        Some((id, receiver, callback, value)),
    ))
}

pub(super) enum Publication<R> {
    Pending(NativeDispatch),
    Committed(R, u32),
}

/// The editor uses the same per-call property proposal as node configuration.
/// Only commit must also admit the journal and queued selection remapping.
pub(super) fn publication<R>(
    vm: &mut Vm,
    plan_root: &mut Value,
    writes: &dyn aside_vm::PropertyWrites,
    budget: NativeBudget,
    extra_work: u64,
    prepare: impl FnOnce(&Heap) -> Result<R, AdapterError>,
) -> Result<Publication<R>, AdapterError> {
    use aside_vm::{PropertyBatch, PropertyBatchProgress};
    let plan = (plan_root.tag() != ValueTag::Null).then(|| PropertyBatch::from_value(*plan_root));
    let grant = match budget {
        NativeBudget::Exact(work) => u64::from(work),
        NativeBudget::RetryMinimum(work) => {
            let required = match plan {
                Some(plan) => vm.heap().property_batch_required_work(plan)?,
                None => PropertyBatch::INITIAL_WORK,
            };
            let minimum =
                u32::try_from(required + extra_work).map_err(|_| HeapError::OutOfBounds)?;
            u64::from(work.max(minimum))
        }
    };
    let (plan, mut used) = match plan {
        Some(plan) => (plan, 0),
        None if grant < PropertyBatch::INITIAL_WORK => {
            return Ok(Publication::Pending(blocked(
                PropertyBatch::INITIAL_WORK as u32,
            )));
        }
        None => {
            let plan = vm.heap_mut().begin_host_publication()?;
            *plan_root = plan.value();
            (plan, PropertyBatch::INITIAL_WORK)
        }
    };
    let mut progress = vm
        .heap_mut()
        .step_property_batch(plan, writes, grant - used)?;
    if let PropertyBatchProgress::Prepared {
        work,
        required_commit_work,
    } = progress
        && grant - used - work >= required_commit_work + extra_work
    {
        used += work;
        let prepared = prepare(vm.heap())?;
        progress = vm.heap_mut().commit_property_batch(plan, grant - used)?;
        if let PropertyBatchProgress::Committed { work } = progress {
            let used =
                u32::try_from(used + work + extra_work).map_err(|_| HeapError::OutOfBounds)?;
            return Ok(Publication::Committed(prepared, used));
        }
    }
    let (work, required) = match progress {
        PropertyBatchProgress::Preparing {
            work,
            required_work,
        } => (work, required_work),
        PropertyBatchProgress::Prepared {
            work,
            required_commit_work,
        } => (work, required_commit_work + extra_work),
        PropertyBatchProgress::Committed { .. } => {
            return Err(AdapterError::Input("editor publication already committed"));
        }
    };
    let work = u32::try_from(used + work).map_err(|_| HeapError::OutOfBounds)?;
    let progress = if work == 0 {
        blocked(u32::try_from(required).map_err(|_| HeapError::OutOfBounds)?)
    } else {
        NativeDispatch::Decoding { work }
    };
    Ok(Publication::Pending(progress))
}

const RESTART: u64 = 0;
const COPY_HISTORY: u64 = 1;
const PUBLISH_HISTORY: u64 = 3;
const SELECT: u64 = 4;
const RESET: u64 = 5;

pub(super) fn roots(vm: &Vm, ticket: HostTicket) -> Result<[Value; 4], AdapterError> {
    vm.host_continuation(ticket)?
        .try_into()
        .map_err(|_| AdapterError::Input("editor continuation roots"))
}

pub(super) fn byte_offset(value: Value) -> Result<usize, HeapError> {
    usize::try_from(value.as_int().ok_or(HeapError::TypeMismatch)?)
        .map_err(|_| HeapError::OutOfBounds)
}

pub(super) enum Replacement<'a> {
    History {
        delta: &'a history::Delta,
        redo: bool,
    },
    Filtered {
        range: &'a std::ops::Range<usize>,
        value: Value,
        length: usize,
    },
}

pub(super) enum CopyProgress {
    Blocked(u32),
    Pending { offset: usize, work: u32 },
    Complete { work: u32 },
}

impl Replacement<'_> {
    /// Stream the two unchanged slices and replacement through one bounded
    /// scratch buffer. Offsets count bytes of the result, including on resume.
    pub(super) fn copy(
        self,
        vm: &mut Vm,
        original: Value,
        builder: Value,
        mut offset: usize,
        budget: NativeBudget,
    ) -> Result<CopyProgress, AdapterError> {
        const SEGMENT_WORK: u32 = 16;
        let (start, removed, inserted, mut used) = match self {
            Self::History { delta, redo } => (
                delta.start,
                delta.replaced_len(redo),
                delta.replacement_len(redo),
                32,
            ),
            Self::Filtered { range, length, .. } => (range.start, range.len(), length, 16),
        };
        let total = (vm.heap().info(original)?.len as usize)
            .checked_sub(removed)
            .and_then(|prefix_suffix| prefix_suffix.checked_add(inserted))
            .ok_or(HeapError::OutOfBounds)?;
        let work = budget.with_minimum(64);
        let required = match self {
            Self::Filtered { .. } => 64,
            Self::History { .. } if offset < total => used + SEGMENT_WORK + 1,
            Self::History { .. } => used,
        };
        if work < required {
            return Ok(CopyProgress::Blocked(required));
        }
        let mut scratch = [0; 1024];
        let limit = scratch.len().min(crate::aside::budget::transfer_bytes(vm));
        while offset < total && work - used > SEGMENT_WORK {
            let count = limit
                .min((work - used - SEGMENT_WORK) as usize)
                .min(total - offset);
            let read = |value: Value, index: usize, dst: &mut [u8]| -> Result<usize, HeapError> {
                let bytes = vm.heap().byte_segment(value, index as u32)?;
                let len = bytes.len().min(dst.len());
                dst[..len].copy_from_slice(&bytes[..len]);
                Ok(len)
            };
            let dst = &mut scratch[..count];
            let length = if offset < start {
                read(original, offset, &mut dst[..count.min(start - offset)])?
            } else if offset < start + inserted {
                let index = offset - start;
                match self {
                    Self::History { delta, redo } => delta.read_replacement(redo, index, dst),
                    Self::Filtered { value, .. } => read(value, index, dst)?,
                }
            } else {
                read(original, offset - inserted + removed, dst)?
            };
            vm.heap_mut().bytes_append(builder, &scratch[..length])?;
            offset += length;
            used += length as u32 + SEGMENT_WORK;
        }
        if offset < total {
            return Ok(CopyProgress::Pending { offset, work: used });
        }
        vm.heap_mut().seal_string(builder)?;
        Ok(CopyProgress::Complete { work: used })
    }
}

fn requested_selection(
    vm: &Vm,
    ticket: HostTicket,
    current: Value,
    command: Command,
) -> Result<TextSelection, AdapterError> {
    let length = vm.heap().info(current)?.len as usize;
    if matches!(command, Command::SelectAll) {
        return Ok(TextSelection {
            anchor: 0,
            focus: length,
        });
    }
    let args = vm.host_arguments(ticket)?;
    let anchor = byte_offset(args[1])?;
    let focus = if args[2].tag() == ValueTag::Null {
        anchor
    } else {
        byte_offset(args[2])?
    };
    for offset in [anchor, focus] {
        if !byte_boundary(vm.heap(), current, length, offset)? {
            return Err(HeapError::OutOfBounds.into());
        }
    }
    Ok(TextSelection { anchor, focus })
}

pub(in crate::aside) fn dispatch(
    stage: &mut StageBinding,
    call: NativeCall<'_>,
    command: Command,
    budget: NativeBudget,
) -> Result<(NativeDispatch, Option<Change>), AdapterError> {
    if matches!(command, Command::Filter) {
        return super::filter::dispatch(stage, call, budget);
    }
    let ticket = call.ticket;
    let vm = &mut *call.vm;
    let receiver = vm.host_arguments(ticket)?[0];
    let id = stage.id(vm.heap(), receiver)?;
    if !matches!(
        stage.scene.node(id).unwrap().kind,
        NodeKind::TextInput { .. }
    ) {
        return Err(HeapError::TypeMismatch.into());
    }
    let current = vm.heap().host_property(value_property(receiver))?;
    let expected = vm.heap().handle(current)?;
    let continuing_history = matches!(
        ticket.input,
        NativeInput::Continue {
            version: 1,
            stage: COPY_HISTORY | PUBLISH_HISTORY
        }
    );
    if continuing_history && !stage.owns_text_operation(id, ticket.task) {
        return Err(HeapError::ConcurrentModification.into());
    }
    let binding = stage.handles.get_mut(&id).unwrap();
    let reset_needed = !binding.text_model_current(expected);
    if reset_needed && continuing_history {
        return Err(HeapError::ConcurrentModification.into());
    }
    if reset_needed || matches!(command, Command::SelectBytes | Command::SelectAll) {
        let phase = if reset_needed { RESET } else { SELECT };
        let (resumed, mut plan) = match ticket.input {
            NativeInput::Continue { version: 1, stage } if stage == phase => {
                let [original, anchor, focus, plan] = roots(vm, ticket)?;
                if !original.same_bits(current) {
                    return Err(HeapError::ConcurrentModification.into());
                }
                (
                    Some(TextSelection {
                        anchor: byte_offset(anchor)?,
                        focus: byte_offset(focus)?,
                    }),
                    plan,
                )
            }
            _ if reset_needed => {
                let minimum = aside_vm::PropertyBatch::INITIAL_WORK as u32;
                if binding.text_history.is_none() && budget.with_minimum(minimum) < minimum {
                    return Ok((blocked(minimum), None));
                }
                (None, Value::NULL)
            }
            NativeInput::Entry
            | NativeInput::Continue {
                version: 1,
                stage: RESTART,
            } => (None, Value::NULL),
            _ => return Err(AdapterError::Input("selection continuation")),
        };
        let reset = reset_needed
            .then(|| SelectionReset::prepare(vm.heap(), receiver, current, resumed))
            .transpose()?;
        let (selected, undo, redo) = if let Some(reset) = &reset {
            (reset.selection, false, false)
        } else {
            let selected = match resumed {
                Some(requested) => requested,
                None => requested_selection(vm, ticket, current, command)?,
            };
            let (undo, redo) = binding
                .text_history
                .as_ref()
                .map_or((false, false), |history| {
                    (history.can_undo(), history.can_redo())
                });
            (selected, undo, redo)
        };
        let updates = metric_writes(receiver, selected, undo, redo);
        let work = match publication(vm, &mut plan, &updates, budget, 0, |_| Ok(()))? {
            Publication::Committed((), work) => work,
            Publication::Pending(progress) => {
                let values = [
                    current,
                    Value::int(selected.anchor as i64),
                    Value::int(selected.focus as i64),
                    plan,
                ];
                call.respond(HostResponse::Continue(native_continuation(phase, &values)))?;
                return Ok((progress, None));
            }
        };
        if let Some(reset) = reset {
            reset.commit(vm.heap_mut(), receiver, binding, expected)?;
            stage.invalidate_projection(id);
            return defer(call, RESTART, &[], work);
        }
        if let Some(history) = binding.text_history.as_mut() {
            history.split();
        }
        let revision = revision(vm.heap(), receiver)?.wrapping_add(1);
        set_revision(vm.heap_mut(), receiver, revision)?;
        stage.invalidate_projection(id);
        call.respond(HostResponse::Ready(receiver))?;
        return Ok((NativeDispatch::Ready { work }, None));
    }
    if vm
        .heap()
        .host_property(PropertyId {
            host: receiver,
            field: TextInputField::ReadOnly.index() as u32,
        })?
        .as_bool()
        == Some(true)
    {
        return Err(HeapError::ReadOnly.into());
    }
    let redo = matches!(command, Command::Redo);
    let idle_noop = binding.text_history.as_ref().is_none_or(|history| {
        history.delta(redo).is_none() && history.queue.as_ref().is_none_or(|queue| !queue.pending())
    });
    if idle_noop {
        if budget.with_minimum(1) == 0 {
            return Ok((blocked(1), None));
        }
        call.respond(HostResponse::Ready(receiver))?;
        return Ok((NativeDispatch::Ready { work: 1 }, None));
    }
    if !continuing_history {
        stage.claim_history(vm.heap(), id, ticket.task)?;
    }
    let history = stage.handles[&id].text_history.as_ref().unwrap();
    let Some(delta) = history.delta(redo) else {
        if budget.with_minimum(1) == 0 {
            return Ok((blocked(1), None));
        }
        stage.finish_text_operation(vm.heap_mut(), id, ticket.task, None)?;
        call.respond(HostResponse::Ready(receiver))?;
        return Ok((NativeDispatch::Ready { work: 1 }, None));
    };
    let history_revision = Value::int(history.revision as i64);
    let check_source = |original: Value, saved_revision: Value| -> Result<(), HeapError> {
        if !original.same_bits(current) || !saved_revision.same_bits(history_revision) {
            return Err(HeapError::ConcurrentModification);
        }
        Ok(())
    };
    let (builder, mut plan) = if let NativeInput::Continue {
        version: 1,
        stage: PUBLISH_HISTORY,
    } = ticket.input
    {
        let [original, builder, revision, plan] = roots(vm, ticket)?;
        check_source(original, revision)?;
        (builder, plan)
    } else {
        let (builder, offset) = match ticket.input {
            NativeInput::Entry
            | NativeInput::Continue {
                version: 1,
                stage: RESTART,
            } => {
                if budget.with_minimum(64) < 64 {
                    return Ok((blocked(64), None));
                }
                (vm.heap_mut().alloc_byte_buffer(&[])?, 0)
            }
            NativeInput::Continue {
                version: 1,
                stage: COPY_HISTORY,
            } => {
                let [original, builder, offset, revision] = roots(vm, ticket)?;
                check_source(original, revision)?;
                (builder, byte_offset(offset)?)
            }
            _ => return Err(AdapterError::Input("editor continuation")),
        };
        let replacement = Replacement::History { delta, redo };
        return match replacement.copy(vm, current, builder, offset, budget)? {
            CopyProgress::Blocked(required) => Ok((blocked(required), None)),
            CopyProgress::Pending { offset, work } => defer(
                call,
                COPY_HISTORY,
                &[
                    current,
                    builder,
                    Value::int(offset as i64),
                    history_revision,
                ],
                work,
            ),
            CopyProgress::Complete { work } => defer(
                call,
                PUBLISH_HISTORY,
                &[current, builder, history_revision, Value::NULL],
                work,
            ),
        };
    };
    let selected = delta.selection(redo);
    let next = if redo {
        history.position + 1
    } else {
        history.position - 1
    };
    let updates = edit_writes(
        receiver,
        builder,
        selected,
        next != 0,
        next < history.entries.len(),
    );
    // Prepare immutable selection replacements before the atomic publication. Old
    // frames keep their original replay values; the final queue swap allocates nothing.
    let queue = history.queue.as_ref().unwrap();
    let (remap, work) = match publication(
        vm,
        &mut plan,
        &updates,
        budget,
        queue.remap_work(),
        |heap| {
            queue.prepare_remap(
                heap,
                delta.start,
                delta.replaced_len(redo),
                delta.replacement_len(redo),
            )
        },
    )? {
        Publication::Committed(remap, work) => (remap, work),
        Publication::Pending(progress) => {
            let values = [current, builder, history_revision, plan];
            call.respond(HostResponse::Continue(native_continuation(
                PUBLISH_HISTORY,
                &values,
            )))?;
            return Ok((progress, None));
        }
    };
    let expected = vm.heap().handle(builder)?;
    stage
        .handles
        .get_mut(&id)
        .unwrap()
        .text_history
        .as_mut()
        .unwrap()
        .moved(redo);
    stage.finish_text_operation(vm.heap_mut(), id, ticket.task, Some((expected, remap)))?;
    respond_changed(call, id, receiver, builder, work)
}
