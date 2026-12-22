//! Typed editor operations share the input journal and ordinary native continuation.
use super::*;
use crate::aside::{NativeBudget, NativeCall, NativeDispatch, native_continuation};
use aside_compiler::semantic::TypeHint;
use aside_host::{
    NativeContract,
    source::{Api, Member, named, nullable},
};
use aside_vm::{
    bytecode::{BuiltinType, Const},
    executor::{HostResponse, NativeInput, Vm},
};

aside_host::native_documentation! {
    pub(in crate::aside) fn documentation {
        /// Select UTF-8 byte endpoints without moving keyboard focus. Null focus collapses
        /// at anchor; out-of-range or non-UTF-8 boundaries fail at this call. The shared
        /// editor snaps display endpoints to cluster starts on the next presentation.
        /// Return the same TextInputNode. Selection changes split undo transactions.
        "reel::text_input::select_bytes";
        /// Select the complete committed text without requesting focus. Return this input.
        "reel::text_input::select_all";
        /// Restore the preceding edit transaction and its selection. Continuous typing
        /// and same-direction deletion merge; selection moves and IME commits split them.
        /// on_change observes the committed value once. No history leaves the value alone.
        /// Read-only inputs reject mutation. Another task's pending edit or unreplayed
        /// accepted input throws ConcurrentModification before changing the value.
        /// UI shortcuts retain their queue order. Return the same TextInputNode.
        "reel::text_input::undo";
        /// Reapply the next undone transaction and its selection. A new edit or external
        /// value replacement discards redo. Concurrent pending edits are rejected
        /// before mutation, as with undo. Return the same TextInputNode.
        "reel::text_input::redo";
    }
}

const EDIT_METHODS: [&str; 4] = ["select_bytes", "select_all", "undo", "redo"];

pub(in crate::aside) fn contracts() -> impl Iterator<Item = NativeContract> {
    EDIT_METHODS
        .into_iter()
        .map(|name| {
            let receiver = registry::required("receiver");
            let parameters = if name == "select_bytes" {
                vec![
                    receiver,
                    registry::typed("anchor", BuiltinType::Int),
                    registry::nullable("focus"),
                ]
            } else {
                vec![receiver]
            };
            registry::stage_command(format!("reel::text_input::{name}"), parameters)
        })
        .chain(std::iter::once_with(super::filter::contract))
}

pub(in crate::aside::stage) fn describe(api: &mut Api, members: &mut Vec<Member>) {
    super::filter::describe(api);
    let owner = "reel::types::TextInputNode";
    for name in EDIT_METHODS {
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
        progress = vm
            .heap_mut()
            .commit_property_batch(plan, writes, grant - used)?;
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
    let binding = &stage.handles[&id];
    let stale = binding.text_history.as_ref().map_or_else(
        || binding.source.text_input() != Some(expected),
        |history| history.state == HistoryState::Invalidated || history.expected != expected,
    );
    if stale {
        if stage.handles[&id].text_history.is_none() {
            let minimum = aside_vm::PropertyBatch::INITIAL_WORK as u32;
            if budget.with_minimum(minimum) < minimum {
                return Ok((blocked(minimum), None));
            }
            let mut marker = History::new(vm.heap(), expected)?;
            marker.state = HistoryState::Invalidated;
            stage.handles.get_mut(&id).unwrap().text_history = Some(marker);
        }
        let (requested, plan) = if let NativeInput::Continue {
            version: 1,
            stage: 5,
        } = ticket.input
        {
            let roots = vm.host_continuation(ticket)?;
            if !roots[0].same_bits(current) {
                return Err(HeapError::ConcurrentModification.into());
            }
            (
                TextSelection {
                    anchor: roots[1].as_int().unwrap() as usize,
                    focus: roots[2].as_int().unwrap() as usize,
                },
                roots[3],
            )
        } else {
            let mut selected = selection(vm.heap(), receiver)?;
            for offset in [&mut selected.anchor, &mut selected.focus] {
                *offset = (*offset).min(vm.heap().info(current)?.len as usize);
                while *offset < vm.heap().info(current)?.len as usize
                    && vm.heap().byte_segment(current, *offset as u32)?[0] & 0xc0 == 0x80
                {
                    *offset -= 1;
                }
            }
            (selected, Value::NULL)
        };
        let updates = metric_writes(receiver, requested, false, false);
        let mut roots = [
            current,
            Value::int(requested.anchor as i64),
            Value::int(requested.focus as i64),
            plan,
        ];
        let next_revision = revision(vm.heap(), receiver)?
            .checked_add(1)
            .ok_or(HeapError::IdentityExhausted)?;
        let work = match publication(vm, &mut roots[3], &updates, budget, 0, |_| Ok(()))? {
            Publication::Committed((), work) => work,
            Publication::Pending(progress) => {
                call.respond(HostResponse::Continue(native_continuation(5, &roots)))?;
                return Ok((progress, None));
            }
        };
        set_revision(vm.heap_mut(), receiver, next_revision)?;
        let length = vm.heap().info(current)?.len as usize;
        stage
            .handles
            .get_mut(&id)
            .unwrap()
            .text_history
            .as_mut()
            .unwrap()
            .reset_published(expected, length);
        stage.mark_text_projection(id);
        return defer(call, 0, &[], work);
    }
    if matches!(command, Command::SelectBytes | Command::SelectAll) {
        let (original, requested, plan) = match ticket.input {
            NativeInput::Entry
            | NativeInput::Continue {
                version: 1,
                stage: 0,
            } => {
                let requested = if matches!(command, Command::SelectAll) {
                    TextSelection {
                        anchor: 0,
                        focus: vm.heap().info(current)?.len as usize,
                    }
                } else {
                    let args = vm.host_arguments(ticket)?;
                    let anchor = usize::try_from(args[1].as_int().ok_or(HeapError::TypeMismatch)?)
                        .map_err(|_| HeapError::OutOfBounds)?;
                    let focus = if args[2].tag() == ValueTag::Null {
                        anchor
                    } else {
                        usize::try_from(args[2].as_int().ok_or(HeapError::TypeMismatch)?)
                            .map_err(|_| HeapError::OutOfBounds)?
                    };
                    for offset in [anchor, focus] {
                        let len = vm.heap().info(current)?.len as usize;
                        if offset > len
                            || offset < len
                                && vm.heap().byte_segment(current, offset as u32)?[0] & 0xc0 == 0x80
                        {
                            return Err(HeapError::OutOfBounds.into());
                        }
                    }
                    TextSelection { anchor, focus }
                };
                (current, requested, Value::NULL)
            }
            NativeInput::Continue {
                version: 1,
                stage: 4,
            } => {
                let r = vm.host_continuation(ticket)?;
                (
                    r[0],
                    TextSelection {
                        anchor: r[1].as_int().unwrap() as usize,
                        focus: r[2].as_int().unwrap() as usize,
                    },
                    r[3],
                )
            }
            _ => return Err(AdapterError::Input("selection continuation")),
        };
        if !original.same_bits(current) {
            return Err(HeapError::ConcurrentModification.into());
        }
        let h = stage.handles[&id].text_history.as_ref();
        let (undo, redo) = h.map_or((false, false), |h| (h.can_undo(), h.can_redo()));
        let updates = metric_writes(receiver, requested, undo, redo);
        let mut roots = [
            original,
            Value::int(requested.anchor as i64),
            Value::int(requested.focus as i64),
            plan,
        ];
        let work = match publication(vm, &mut roots[3], &updates, budget, 0, |_| Ok(()))? {
            Publication::Committed((), work) => work,
            Publication::Pending(progress) => {
                call.respond(HostResponse::Continue(native_continuation(4, &roots)))?;
                return Ok((progress, None));
            }
        };
        if let Some(h) = stage.handles.get_mut(&id).unwrap().text_history.as_mut() {
            h.split();
        }
        let revision = revision(vm.heap(), receiver)?.wrapping_add(1);
        set_revision(vm.heap_mut(), receiver, revision)?;
        stage.mark_text_projection(id);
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
    let idle_noop = stage.handles[&id]
        .text_history
        .as_ref()
        .is_none_or(|history| {
            history.delta(redo).is_none()
                && history.queue.as_ref().is_none_or(|queue| !queue.pending())
        });
    if idle_noop {
        if budget.with_minimum(1) == 0 {
            return Ok((blocked(1), None));
        }
        call.respond(HostResponse::Ready(receiver))?;
        return Ok((NativeDispatch::Ready { work: 1 }, None));
    }
    let queue = stage.ensure_text_queue(vm.heap(), id)?;
    if queue.active.is_some_and(|task| task != ticket.task)
        || queue.active.is_none() && !queue.entries.is_empty()
    {
        return Err(HeapError::ConcurrentModification.into());
    }
    queue.active = Some(ticket.task);
    stage.mark_text_projection(id);
    let history = stage.handles[&id].text_history.as_ref().unwrap();
    let Some(delta) = history.delta(redo) else {
        if budget.with_minimum(1) == 0 {
            return Ok((blocked(1), None));
        }
        stage.finish_text_operation(vm.heap_mut(), id, ticket.task, None)?;
        call.respond(HostResponse::Ready(receiver))?;
        return Ok((NativeDispatch::Ready { work: 1 }, None));
    };
    let total = vm.heap().info(current)?.len as usize - delta.replaced_len(redo)
        + delta.replacement_len(redo);
    let (original, builder, mut offset, history_revision, plan) = match ticket.input {
        NativeInput::Entry
        | NativeInput::Continue {
            version: 1,
            stage: 0,
        } => {
            if budget.with_minimum(64) < 64 {
                return Ok((blocked(64), None));
            }
            (
                current,
                vm.heap_mut().alloc_byte_buffer(&[])?,
                0usize,
                history.revision,
                Value::NULL,
            )
        }
        NativeInput::Continue {
            version: 1,
            stage: 1,
        } => {
            let r = vm.host_continuation(ticket)?;
            (
                r[0],
                r[1],
                r[2].as_int().unwrap() as usize,
                r[3].as_int().unwrap() as u64,
                Value::NULL,
            )
        }
        NativeInput::Continue {
            version: 1,
            stage: 3,
        } => {
            let r = vm.host_continuation(ticket)?;
            (r[0], r[1], total, r[2].as_int().unwrap() as u64, r[3])
        }
        _ => return Err(AdapterError::Input("editor continuation")),
    };
    if !original.same_bits(current) || history_revision != history.revision {
        return Err(HeapError::ConcurrentModification.into());
    }
    if !matches!(ticket.input, NativeInput::Continue { stage: 3, .. }) {
        const COPY_WORK: u32 = 32;
        const SEGMENT_WORK: u32 = 16;
        let work = budget.with_minimum(64);
        let required_work = if offset < total {
            COPY_WORK + SEGMENT_WORK + 1
        } else {
            COPY_WORK
        };
        if work < required_work {
            return Ok((blocked(required_work), None));
        }
        let mut used = COPY_WORK;
        let mut scratch = [0; 1024];
        while offset < total && work - used > SEGMENT_WORK {
            let count = scratch
                .len()
                .min((work - used - SEGMENT_WORK) as usize)
                .min(total - offset);
            let length = if offset < delta.start {
                let bytes = vm.heap().byte_segment(current, offset as u32)?;
                let n = count.min(bytes.len()).min(delta.start - offset);
                scratch[..n].copy_from_slice(&bytes[..n]);
                n
            } else if offset < delta.start + delta.replacement_len(redo) {
                delta.read_replacement(redo, offset - delta.start, &mut scratch[..count])
            } else {
                let source = offset - delta.replacement_len(redo) + delta.replaced_len(redo);
                let bytes = vm.heap().byte_segment(current, source as u32)?;
                let n = count.min(bytes.len());
                scratch[..n].copy_from_slice(&bytes[..n]);
                n
            };
            vm.heap_mut().bytes_append(builder, &scratch[..length])?;
            offset += length;
            used += length as u32 + SEGMENT_WORK;
        }
        if offset != total {
            return defer(
                call,
                1,
                &[
                    original,
                    builder,
                    Value::int(offset as i64),
                    Value::int(history_revision as i64),
                ],
                used,
            );
        }
        vm.heap_mut().seal_string(builder)?;
        return defer(
            call,
            3,
            &[
                original,
                builder,
                Value::int(history_revision as i64),
                Value::NULL,
            ],
            used,
        );
    }
    let selected = delta.selection(redo);
    let replacement = (
        delta.start,
        delta.replaced_len(redo),
        delta.replacement_len(redo),
    );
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
    let mut roots = [original, builder, Value::int(history_revision as i64), plan];
    let (remap, work) = match publication(
        vm,
        &mut roots[3],
        &updates,
        budget,
        history.queue.as_ref().unwrap().entries.len() as u64 * 8,
        |heap| {
            history.queue.as_ref().unwrap().prepare_remap(
                heap,
                replacement.0,
                replacement.1,
                replacement.2,
            )
        },
    )? {
        Publication::Committed(remap, work) => (remap, work),
        Publication::Pending(progress) => {
            call.respond(HostResponse::Continue(native_continuation(3, &roots)))?;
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
        .moved(redo, expected);
    stage.finish_text_operation(vm.heap_mut(), id, ticket.task, Some(remap))?;
    respond_changed(call, id, receiver, builder, work)
}
