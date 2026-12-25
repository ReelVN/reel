//! Script surface for editable stage nodes.
use super::*;
use crate::aside::{NativeBudget, NativeCall, NativeDispatch, native_continuation};
use aside_compiler::semantic::TypeHint::{self, Bool, Int};
use aside_host::source::{Api, Member, NamedType, named, nullable};
use aside_vm::{
    bytecode::{BuiltinType, Const},
    executor::{HostResponse, NativeInput},
};

const EDIT: &str = "reel::types::TextEdit";
const FIELDS: [(&str, &str); 5] = [
    ("previous", "Committed text before the edit."),
    ("value", "Complete proposal before filtering."),
    ("text", "Proposed replacement for previous[start..end]."),
    ("start", "Inclusive UTF-8 byte start in previous."),
    ("end", "Exclusive UTF-8 byte end in previous."),
];

pub(super) fn source_type() -> TypeHint {
    nullable(TypeHint::Callable(
        vec![named(EDIT)],
        Box::new(nullable(TypeHint::String)),
    ))
}

pub(super) fn proposal(
    heap: &mut Heap,
    host: Value,
    next: &str,
    edit: &TextEdit,
    inserted: &str,
) -> Result<Value, AdapterError> {
    let fields = heap.alloc_dict()?;
    let candidate = heap.alloc_string(next)?;
    let values = [
        read(heap, host, TextInputField::Value)?,
        candidate,
        if inserted.len() == next.len() {
            candidate
        } else {
            heap.alloc_string(inserted)?
        },
        Value::int(edit.range.start as i64),
        Value::int(edit.range.end as i64),
    ];
    for (i, value) in values.into_iter().enumerate() {
        let key = heap.alloc_string(FIELDS[i].0)?;
        heap.dict_store(fields, i as u32, key, value)?;
    }
    let proposal = heap.alloc_immutable_host(fields, &[])?;
    set_host_type(heap, proposal, EDIT)?;
    Ok(proposal)
}

#[derive(Clone, Copy)]
pub(in crate::aside) enum Command {
    SelectBytes,
    SelectAll,
    Undo,
    Redo,
    Filter,
}
use Command::*;

aside_host::native_documentation! {
    /// Select UTF-8 byte boundaries without moving focus. A null focus collapses at anchor.
    /// The widget snaps to cluster starts. Invalid offsets fail. Returns the same node.
    const SELECT_BYTES;
}
aside_host::native_documentation! {
    /// Select the whole committed value without requesting focus. Returns the same node.
    const SELECT_ALL;
}
aside_host::native_documentation! {
    /// Undo and restore selection. Continuous typing and same-direction deletes merge until
    /// selection moves or IME commits. Calls on_change once on success. Returns this node.
    /// Read-only and busy inputs reject mutation. Empty history leaves the value alone.
    const UNDO;
}
aside_host::native_documentation! {
    /// Reapply an undone edit. New edits or value replacements discard redo.
    /// Uses the same callback, return and concurrency rules as undo.
    const REDO;
}
const METHODS: [(&str, Command, &str); 4] = [
    ("select_bytes", SelectBytes, SELECT_BYTES),
    ("select_all", SelectAll, SELECT_ALL),
    ("undo", Undo, UNDO),
    ("redo", Redo, REDO),
];

pub(in crate::aside) fn bindings() -> impl Iterator<Item = registry::Binding> {
    use crate::aside::dispatch::Kind::TextInput;
    use aside_host::ReplayPolicy::Pure;
    use registry::{command, required, stage_command};
    METHODS
        .into_iter()
        .chain([("filter", Filter, "")])
        .map(|(name, op, doc)| {
            let mut args = vec![required("receiver")];
            match op {
                SelectBytes => args.extend([
                    registry::typed("anchor", BuiltinType::Int),
                    registry::nullable("focus"),
                ]),
                Filter => args.extend([required("edit"), required("filter")]),
                _ => {}
            }
            let symbol = format!("reel::text_input::{name}");
            command(TextInput(op), Pure, stage_command(symbol, args), doc)
        })
}

pub(in crate::aside::stage) fn describe(api: &mut Api, members: &mut Vec<Member>) {
    let fields = FIELDS
        .iter()
        .enumerate()
        .map(|(i, &(name, doc))| {
            let ty = if i < 3 { TypeHint::String } else { Int };
            Member::field(EDIT, name, ty, None, doc, None)
        })
        .collect();
    api.types.push(NamedType::new(
        EDIT,
        "Readonly proposed replacement in UTF-8 byte offsets.",
        fields,
    ));
    let owner = "reel::types::TextInputNode";
    for (name, op, _) in METHODS {
        let symbol = format!("reel::text_input::{name}");
        let mut args = vec![("receiver", named(owner))];
        if matches!(op, SelectBytes) {
            args.extend([("anchor", Int), ("focus", nullable(Int))]);
        }
        api.refine(&symbol, named(owner), &args);
        api.native_mut(&symbol).returns_parameter("receiver");
        members.push(Member::method(api.native(&symbol).clone().bound(name)));
    }
    for (i, (name, doc)) in METRICS.into_iter().enumerate() {
        let (ty, value) = if i < 2 {
            (Int, Const::Int(0))
        } else {
            (Bool, Const::Bool(false))
        };
        members.push(Member::field(owner, name, ty, None, doc, Some(value)));
    }
}

pub(in crate::aside) type Change = (NodeId, Value, Value, Value);

pub(in crate::aside) fn dispatch(
    stage: &mut StageBinding,
    call: NativeCall<'_>,
    command: Command,
    budget: NativeBudget,
) -> Result<(NativeDispatch, Option<Change>), AdapterError> {
    let ticket = call.ticket;
    let vm = &mut *call.vm;
    let host = vm.host_arguments(ticket)?[0];
    let id = stage.id(vm.heap(), host)?;
    let node = stage.handles.get_mut(&id).unwrap();
    let editor = node.editor.as_mut().ok_or(HeapError::TypeMismatch)?;
    let mut work = 1;
    let result = match ticket.input {
        NativeInput::CallbackReturned => vm.host_resume_value(ticket)?,
        _ => Value::NULL,
    };
    let redo = matches!(command, Redo);
    let index = if redo {
        editor.cursor
    } else {
        editor.cursor.wrapping_sub(1)
    };
    if matches!(command, Undo | Redo) || result.tag() != ValueTag::Null {
        work += editor.text.len();
        if let Some(d) = editor.entries.get(index) {
            work += d.removed.len() + d.inserted.len();
        }
        if result.tag() != ValueTag::Null {
            work += vm.heap().info(result)?.len as usize;
        }
    }
    let work = work.min(u32::MAX as usize) as u32;
    if budget.with_minimum(work) < work {
        return Ok((NativeDispatch::need_work(work), None));
    }
    let ready = NativeDispatch::Ready { work };
    if matches!(ticket.input, NativeInput::CallbackFault) {
        let fault = vm.host_callback_fault(ticket)?.unwrap().id;
        call.respond(HostResponse::ForwardFault(fault))?;
        return Ok((ready, None));
    }
    let (args, heap) = vm.host_arguments_and_heap(ticket)?;
    editor.sync(heap, host)?;
    let locked = read(heap, host, TextInputField::ReadOnly)?.as_bool() == Some(true);
    let mut change = None;
    match command {
        SelectAll | SelectBytes => {
            let selection = if matches!(command, SelectAll) {
                TextSelection {
                    anchor: 0,
                    focus: editor.text.len(),
                }
            } else {
                let offset = |value| {
                    heap.as_int(value)
                        .and_then(|v| usize::try_from(v).ok())
                        .ok_or(HeapError::OutOfBounds)
                };
                let anchor = offset(args[1])?;
                let focus = if args[2].tag() == ValueTag::Null {
                    anchor
                } else {
                    offset(args[2])?
                };
                TextSelection { anchor, focus }
            };
            let position = (editor.cursor, editor.entries.len());
            editor.publish(heap, host, None, selection, position)?;
        }
        Undo | Redo => {
            if locked {
                return Err(HeapError::ReadOnly.into());
            }
            if match editor.active.as_ref() {
                Some((owner, edit)) => *owner != ticket.task || edit.is_some(),
                None => !editor.pending.is_empty(),
            } {
                return Err(HeapError::ConcurrentModification.into());
            }
            if let Some(delta) = editor.entries.get(index) {
                let start = delta.edit.range.start;
                let (old, replacement, selection) = if redo {
                    (delta.removed.len(), &delta.inserted, delta.edit.after)
                } else {
                    (delta.inserted.len(), &delta.removed, delta.edit.before)
                };
                let new = replacement.len();
                let mut text = editor.text.to_string();
                text.replace_range(start..start + old, replacement);
                let position = (index + usize::from(redo), editor.entries.len());
                change =
                    Some(editor.publish(heap, host, Some(text.into()), selection, position)?);
                editor.remap(start, old, new);
            } else if editor.active.is_none() {
                call.respond(HostResponse::Ready(host))?;
                return Ok((ready, None));
            }
        }
        Filter => {
            let Some((_, Some(mut edit))) =
                editor.active.clone().filter(|(t, _)| *t == ticket.task)
            else {
                call.respond(HostResponse::Ready(host))?;
                return Ok((ready, None));
            };
            if !locked && edit.revision == editor.revision {
                if matches!(ticket.input, NativeInput::Entry) {
                    let (proposal, filter) = (args[1], args[2]);
                    call.respond(HostResponse::CallScript {
                        closure: filter,
                        arguments: &[proposal],
                        continuation: native_continuation(0, &[]),
                    })?;
                    return Ok((ready, None));
                }
                if result.tag() != ValueTag::Null {
                    let replacement = text::read_string(heap, result)?;
                    let fields = heap.host_fields(args[1])?;
                    if !text::matches_string(heap, heap.dict_entry(fields, 2)?.1, &replacement)? {
                        let caret = edit.range.start + replacement.len();
                        edit.after = TextSelection {
                            anchor: caret,
                            focus: caret,
                        };
                    }
                    let mut text = editor.text.to_string();
                    text.replace_range(edit.range.clone(), &replacement);
                    change = Some(editor.replace(heap, host, edit, text.into())?);
                }
            }
        }
    }
    editor.revision += 1;
    stage.invalidate_projection(id);
    let callback = read(heap, host, TextInputField::OnChange)?;
    call.respond(HostResponse::Ready(host))?;
    Ok((ready, change.map(|value| (id, host, callback, value))))
}
