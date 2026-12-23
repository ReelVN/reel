//! User replacements run through the existing editor task, journal and publication.
use super::runtime::{CopyProgress, Publication, Replacement, blocked};
use super::*;
use crate::aside::{NativeBudget, NativeCall, NativeDispatch, native_continuation};
use aside_compiler::semantic::TypeHint;
use aside_host::{
    NativeContract,
    source::{Api, Member, NamedType, named, nullable},
};
use aside_vm::executor::{HostResponse, NativeInput};
use reel_ui::widgets::{TextEdit, TextEditKind};

pub(in crate::aside) const SYMBOL: &str = "reel::text_input::filter";
const TYPE: &str = "reel::types::TextEdit";
const FIELDS: [&str; 5] = ["previous", "value", "text", "start", "end"];

pub(super) fn source_type() -> TypeHint {
    nullable(TypeHint::Callable(
        vec![named(TYPE)],
        Box::new(nullable(TypeHint::String)),
    ))
}
pub(super) fn describe(api: &mut Api) {
    let members = FIELDS
        .into_iter()
        .enumerate()
        .map(|(i, name)| {
            Member::field(
                TYPE,
                name,
                if i < 3 {
                    TypeHint::String
                } else {
                    TypeHint::Int
                },
                None,
                match i {
                    0 => "The complete committed text before this edit.",
                    1 => "The complete proposed text before filtering.",
                    2 => "The text replacing previous[start..end].",
                    3 => "The inclusive UTF-8 byte start in previous.",
                    _ => "The exclusive UTF-8 byte end in previous.",
                },
                None,
            )
        })
        .collect();
    api.types.push(NamedType::new(
        TYPE,
        "A readonly proposed user replacement. start/end are UTF-8 byte offsets into previous. Return replacement text from edit_filter, or null to reject it.",
        members,
    ));
}
pub(super) fn contract() -> NativeContract {
    registry::stage_command(
        SYMBOL,
        ["receiver", "edit", "filter"]
            .map(registry::required)
            .into(),
    )
}

pub(super) fn alloc_proposal(
    heap: &mut Heap,
    original: Value,
    value: &str,
    inserted: &str,
    edit: &TextEdit,
) -> Result<Value, AdapterError> {
    // Reuse the authoritative old value and allocate the ordinary candidate once.
    let candidate = heap.alloc_string(value)?;
    let text = if inserted.len() == value.len() {
        candidate
    } else {
        heap.alloc_string(inserted)?
    };
    let fields = heap.alloc_dict()?;
    let values = [
        original,
        candidate,
        text,
        Value::int(edit.range.start as i64),
        Value::int(edit.range.end as i64),
    ];
    for (index, value) in values.into_iter().enumerate() {
        let key = heap.alloc_string(FIELDS[index])?;
        heap.dict_store(fields, index as u32, key, value)?;
    }
    let kind = match edit.kind {
        TextEditKind::Insert => 0,
        TextEditKind::Backspace => 1,
        TextEditKind::Delete => 2,
        TextEditKind::Transaction => 3,
    };
    let payload = [
        Value::int(edit.revision as i64),
        Value::int(edit.before.anchor as i64),
        Value::int(edit.before.focus as i64),
        Value::int(edit.after.anchor as i64),
        Value::int(edit.after.focus as i64),
        Value::int(kind),
    ];
    let proposal = heap.alloc_immutable_host(fields, &payload)?;
    set_host_type(heap, proposal, TYPE)?;
    Ok(proposal)
}

struct Proposal {
    original: Value,
    candidate: Value,
    text: Value,
    edit: TextEdit,
}

fn read_proposal(heap: &Heap, proposal: Value) -> Result<Proposal, HeapError> {
    let fields = heap.host_fields(proposal)?;
    let mut values = [Value::NULL; FIELDS.len()];
    for (index, value) in values.iter_mut().enumerate() {
        *value = heap.dict_entry(fields, index as u32)?.1;
    }
    let [original, candidate, text, start, end] = values;
    let mut payload = [0; 6];
    for (index, value) in payload.iter_mut().enumerate() {
        *value = heap.host_payload(proposal, index as u32)?.as_int().unwrap();
    }
    let [
        revision,
        before_anchor,
        before_focus,
        after_anchor,
        after_focus,
        kind,
    ] = payload;
    let edit = TextEdit {
        range: start.as_int().unwrap() as usize..end.as_int().unwrap() as usize,
        before: TextSelection {
            anchor: before_anchor as usize,
            focus: before_focus as usize,
        },
        after: TextSelection {
            anchor: after_anchor as usize,
            focus: after_focus as usize,
        },
        kind: match kind {
            0 => TextEditKind::Insert,
            1 => TextEditKind::Backspace,
            2 => TextEditKind::Delete,
            _ => TextEditKind::Transaction,
        },
        revision: revision as u64,
        replay: None,
    };
    Ok(Proposal {
        original,
        candidate,
        text,
        edit,
    })
}

const CALL_FILTER: u64 = 0;
const COMPARE: u64 = 1;
const COPY: u64 = 2;
const PUBLISH: u64 = 3;

enum FilterStep {
    Compare {
        offset: usize,
    },
    Copy {
        builder: Value,
        offset: usize,
    },
    Publish {
        value: Value,
        accepted: bool,
        plan: Value,
    },
}

impl FilterStep {
    fn resume(phase: u64, values: [Value; 4]) -> Result<(Value, Self), AdapterError> {
        let [replacement, output, position, plan] = values;
        let step = match phase {
            COMPARE => Self::Compare {
                offset: runtime::byte_offset(position)?,
            },
            COPY => Self::Copy {
                builder: output,
                offset: runtime::byte_offset(position)?,
            },
            PUBLISH => Self::Publish {
                value: output,
                accepted: position.as_bool().ok_or(HeapError::TypeMismatch)?,
                plan,
            },
            _ => return Err(AdapterError::Input("editor filter phase")),
        };
        Ok((replacement, step))
    }

    fn suspend(
        self,
        call: NativeCall<'_>,
        replacement: Value,
        progress: NativeDispatch,
    ) -> Result<(NativeDispatch, Option<runtime::Change>), AdapterError> {
        let (phase, output, position, plan) = match self {
            Self::Compare { offset } => {
                (COMPARE, Value::NULL, Value::int(offset as i64), Value::NULL)
            }
            Self::Copy { builder, offset } => {
                (COPY, builder, Value::int(offset as i64), Value::NULL)
            }
            Self::Publish {
                value,
                accepted,
                plan,
            } => (PUBLISH, value, Value::bool(accepted), plan),
        };
        let values = [replacement, output, position, plan];
        call.respond(HostResponse::Continue(native_continuation(phase, &values)))?;
        Ok((progress, None))
    }
}

fn edit_fragments<'a>(
    heap: &'a Heap,
    original: Value,
    edit: &TextEdit,
    replacement: Value,
    length: usize,
) -> (history::EditText<'a>, history::EditText<'a>) {
    let removed = history::EditText::Vm {
        heap,
        value: original,
        start: edit.range.start,
        length: edit.range.len(),
    };
    let inserted = history::EditText::Vm {
        heap,
        value: replacement,
        start: 0,
        length,
    };
    (removed, inserted)
}

pub(super) fn dispatch(
    stage: &mut StageBinding,
    call: NativeCall<'_>,
    budget: NativeBudget,
) -> Result<(NativeDispatch, Option<runtime::Change>), AdapterError> {
    let ticket = call.ticket;
    let vm = &mut *call.vm;
    if matches!(ticket.input, NativeInput::CallbackFault) {
        if budget.with_minimum(1) == 0 {
            return Ok((blocked(1), None));
        }
        let fault = vm
            .host_callback_fault(ticket)?
            .expect("filter callback fault");
        call.respond(HostResponse::ForwardFault(fault.id))?;
        return Ok((NativeDispatch::Ready { work: 1 }, None));
    }
    let args = vm.host_arguments(ticket)?;
    let (receiver, proposal, filter) = (args[0], args[1], args[2]);
    let id = stage.id(vm.heap(), receiver)?;
    let Proposal {
        original,
        candidate,
        text,
        mut edit,
    } = read_proposal(vm.heap(), proposal)?;
    let current = vm.heap().host_property(value_property(receiver))?;
    let read_only = vm
        .heap()
        .host_property(PropertyId {
            host: receiver,
            field: TextInputField::ReadOnly.index() as u32,
        })?
        .as_bool()
        == Some(true);
    let stale = !stage.owns_text_operation(id, ticket.task)
        || !original.same_bits(current)
        || revision(vm.heap(), receiver)? != edit.revision
        || read_only;
    if stale || matches!(ticket.input, NativeInput::Entry) {
        if budget.with_minimum(1) == 0 {
            return Ok((blocked(1), None));
        }
        if stale {
            call.respond(HostResponse::Ready(receiver))?;
        } else {
            call.respond(HostResponse::CallScript {
                closure: filter,
                arguments: &[proposal],
                continuation: native_continuation(CALL_FILTER, &[]),
            })?;
        }
        return Ok((NativeDispatch::Ready { work: 1 }, None));
    }
    let (replacement, step) = match ticket.input {
        NativeInput::CallbackReturned => {
            let result = vm.host_resume_value(ticket)?;
            if result.tag() == ValueTag::Null {
                if budget.with_minimum(1) == 0 {
                    return Ok((blocked(1), None));
                }
                stage.finish_text_operation(vm.heap_mut(), id, ticket.task, None)?;
                call.respond(HostResponse::Ready(receiver))?;
                return Ok((NativeDispatch::Ready { work: 1 }, None));
            }
            (result, FilterStep::Compare { offset: 0 })
        }
        NativeInput::Continue { version: 1, stage } => {
            FilterStep::resume(stage, runtime::roots(vm, ticket)?)?
        }
        _ => return Err(AdapterError::Input("editor filter continuation")),
    };
    let info = vm.heap().info(replacement)?;
    if info.kind != ObjectKind::String {
        return Err(HeapError::TypeMismatch.into());
    }
    let replacement_len = info.len as usize;
    let (value, accepted, mut plan) = match step {
        FilterStep::Compare { mut offset } => {
            let work = budget.with_minimum(64);
            if work < 64 {
                return Ok((blocked(64), None));
            }
            let mut used = 16;
            let mut equal = replacement_len == vm.heap().info(text)?.len as usize;
            while equal && offset < replacement_len && work - used > 16 {
                let returned = vm.heap().byte_segment(replacement, offset as u32)?;
                let proposed = vm.heap().byte_segment(text, offset as u32)?;
                let count = returned
                    .len()
                    .min(proposed.len())
                    .min((work - used - 16) as usize);
                equal = returned[..count] == proposed[..count];
                offset += count;
                used += count as u32 + 16;
            }
            let next = if equal && offset < replacement_len {
                FilterStep::Compare { offset }
            } else if equal {
                FilterStep::Publish {
                    value: candidate,
                    accepted: true,
                    plan: Value::NULL,
                }
            } else {
                FilterStep::Copy {
                    builder: vm.heap_mut().alloc_byte_buffer(&[])?,
                    offset: 0,
                }
            };
            return next.suspend(call, replacement, NativeDispatch::Decoding { work: used });
        }
        FilterStep::Copy { builder, offset } => {
            let source = Replacement::Filtered {
                range: &edit.range,
                value: replacement,
                length: replacement_len,
            };
            let (next, work) = match source.copy(vm, original, builder, offset, budget)? {
                CopyProgress::Blocked(required) => return Ok((blocked(required), None)),
                CopyProgress::Pending { offset, work } => {
                    (FilterStep::Copy { builder, offset }, work)
                }
                CopyProgress::Complete { work } => (
                    FilterStep::Publish {
                        value: builder,
                        accepted: false,
                        plan: Value::NULL,
                    },
                    work,
                ),
            };
            return next.suspend(call, replacement, NativeDispatch::Decoding { work });
        }
        FilterStep::Publish {
            value,
            accepted,
            plan,
        } => (value, accepted, plan),
    };
    if !accepted {
        let caret = edit.range.start + replacement_len;
        edit.after = TextSelection {
            anchor: caret,
            focus: caret,
        };
    }
    let expected = vm.heap().handle(value)?;
    let history = stage
        .handles
        .get_mut(&id)
        .unwrap()
        .text_history
        .as_mut()
        .unwrap();
    let extra = (edit.range.len() + replacement_len) as u64 * 2
        + history.queue.as_ref().unwrap().remap_work()
        + (history.entries.len() - history.position) as u64 * 8
        + 16;
    let updates = edit_writes(receiver, value, edit.after, true, false);
    let mut prepared = None;
    let publication = runtime::publication(vm, &mut plan, &updates, budget, extra, |heap| {
        let (removed, inserted) =
            edit_fragments(heap, original, &edit, replacement, replacement_len);
        let remap = history.queue.as_ref().unwrap().prepare_remap(
            heap,
            edit.range.start,
            edit.range.len(),
            replacement_len,
        )?;
        prepared = Some(history.prepare(&edit, removed, inserted)?);
        Ok(remap)
    });
    if !matches!(publication, Ok(Publication::Committed(..)))
        && let Some(reservation) = prepared.take()
    {
        history.abort(reservation);
    }
    let (remap, work) = match publication? {
        Publication::Committed(remap, work) => (remap, work),
        Publication::Pending(progress) => {
            return FilterStep::Publish {
                value,
                accepted,
                plan,
            }
            .suspend(call, replacement, progress);
        }
    };
    let (removed, inserted) =
        edit_fragments(vm.heap(), original, &edit, replacement, replacement_len);
    history.commit(prepared.unwrap(), &edit, removed, inserted);
    stage.finish_text_operation(vm.heap_mut(), id, ticket.task, Some((expected, remap)))?;
    runtime::respond_changed(call, id, receiver, value, work)
}
