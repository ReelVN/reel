//! Shared stage state for the reel-text editor in reel-ui.
use super::*;
use aside_vm::executor::TaskId;
use reel_ui::{
    stage::{NodeText, TextInputOptions},
    widgets::{
        TextEdit, TextEditKind, TextInputEvent, TextInputIntent, TextInputReplay,
        TextInputReplayId, TextSelection,
    },
};
use std::collections::VecDeque;

mod runtime;
pub(super) use runtime::describe;
pub(in crate::aside) use runtime::{Command, bindings, dispatch};

pub(super) const METRICS: [(&str, &str); 4] = [
    ("selection_anchor", "Selection anchor in UTF-8 bytes."),
    ("selection_focus", "Selection focus in UTF-8 bytes."),
    ("can_undo", "An earlier edit can be restored."),
    ("can_redo", "An undone edit can be reapplied."),
];
pub(super) fn metrics() -> u32 {
    (TextInputField::PROPERTIES.len()
        + NodeProperty::PROPERTIES.len()
        + interaction::Field::NAMES.len()) as u32
}
#[derive(aside_host::Properties)]
pub(in crate::aside) enum TextInputField {
    /// Committed text. Bind a writable string to share it with other controls.
    #[aside(name = "value", ty = String, default = "", validate = validate_value)]
    Value,
    /// Receive `{ target, value }` after a user edit commits.
    #[aside(name = "on_change", ty = Any, doc_type = aside_host::source::nullable(aside_compiler::semantic::TypeHint::Closure), default = null, validate = validate_callback)]
    OnChange,
    /// Receive `{ target, value }` when the user submits the input.
    #[aside(name = "on_submit", ty = Any, doc_type = aside_host::source::nullable(aside_compiler::semantic::TypeHint::Closure), default = null, validate = validate_callback)]
    OnSubmit,
    /// Empty-value hint; hidden during IME composition and never written to value.
    #[aside(name = "placeholder", ty = String, default = "")]
    Placeholder,
    /// Preserve focus, selection, copying and submission while preventing user edits.
    /// Scripted value assignment remains available; enabling cancels active preedit.
    #[aside(name = "read_only", ty = Bool, default = false)]
    ReadOnly,
    /// Selection background in #rrggbb or #rrggbbaa form. Changes only affect paint.
    #[aside(name = "selection_color", ty = String, default = "#3c78dc5f", validate = validate_color)]
    SelectionColor,
    /// Caret color in #rrggbb or #rrggbbaa form. Null follows the common color.
    #[aside(name = "caret_color", ty = Any, doc_type = aside_host::source::nullable(aside_compiler::semantic::TypeHint::String), default = null, validate = validate_background)]
    CaretColor,
    /// Filter one user replacement before publishing value, selection and undo history.
    /// Receive a readonly TextEdit with previous/value/text and start/end UTF-8 byte
    /// offsets into previous. Return replacement text, or null to reject the edit.
    /// Returning the same text preserves selection; transformed text places the caret
    /// after its replacement. IME preedit, undo/redo and script assignments bypass it.
    /// Filtering may yield to the execution budget, but cannot wait. Faults commit
    /// nothing. on_change runs once after an accepted transaction.
    #[aside(name = "edit_filter", ty = Any, doc_type = runtime::source_type(), default = null, validate = validate_callback)]
    EditFilter,

    /// Display one bullet per Unicode grapheme, including IME preedit. The value,
    /// selection and undo history retain source UTF-8; switching preserves them.
    /// Copy exports no text, cut only deletes, and accessibility hides the original text.
    #[aside(name = "password", ty = Bool, default = false)]
    Password,
}

fn validate_value(heap: &Heap, value: Value) -> Result<(), HeapError> {
    let info = heap.info(value)?;
    if info.kind != ObjectKind::String {
        return Err(HeapError::TypeMismatch);
    }
    let mut offset = 0;
    while offset < info.len {
        let bytes = heap.byte_segment(value, offset)?;
        if bytes.iter().any(|c| matches!(c, b'\r' | b'\n')) {
            return Err(HeapError::TypeMismatch);
        }
        offset += bytes.len() as u32;
    }
    Ok(())
}
pub(super) fn validate(
    heap: &Heap,
    index: u32,
    value: Value,
    multiline: bool,
) -> Result<(), HeapError> {
    let count = TextInputField::PROPERTIES.len() as u32;
    if index >= metrics() {
        // These four observed properties are published only by this editor.
        return Ok(());
    }
    if multiline && index == TextInputField::Value.index() as u32 {
        return (heap.info(value)?.kind == ObjectKind::String)
            .then_some(())
            .ok_or(HeapError::TypeMismatch);
    }
    if index < count {
        return TextInputField::validate(heap, index, value);
    }
    let field = index - count;
    if field == NodeProperty::TextGradient.index() as u32 && value.tag() != ValueTag::Null
        || field == NodeProperty::WritingMode.index() as u32
            && writing_mode(heap, value)?.is_vertical()
    {
        return Err(HeapError::TypeMismatch);
    }
    validate_layout_property(heap, field, value)
}

pub(super) fn kind(heap: &Heap, fields: Value, multiline: bool) -> Result<NodeKind, AdapterError> {
    let dict = heap.dict_read(fields)?;
    let count = TextInputField::PROPERTIES.len() as u32;
    let gradient = count + NodeProperty::TextGradient.index() as u32;
    for i in (0..count).chain([gradient]) {
        validate(heap, i, dict.value(i)?, multiline)?;
    }
    Ok(NodeKind::TextInput {
        value: text::read_string(heap, dict.value(0)?)?.into(),
        multiline,
        options: options(heap, fields, None)?,
    })
}

fn options(
    heap: &Heap,
    fields: Value,
    old: Option<&Arc<str>>,
) -> Result<TextInputOptions, AdapterError> {
    use TextInputField::*;
    let dict = heap.dict_read(fields)?;
    let get = |f: TextInputField| dict.value(f.index() as u32);
    let hint = get(Placeholder)?;
    let placeholder = match old {
        _ if heap.info(hint)?.len == 0 => None,
        Some(old) => Some(text::read_shared_string(heap, hint, old)?),
        None => Some(text::read_string(heap, hint)?.into()),
    };
    let caret = get(CaretColor)?;
    Ok(TextInputOptions {
        placeholder,
        read_only: boolean(get(ReadOnly)?)?,
        password: boolean(get(Password)?)?,
        selection_color: color(heap, get(SelectionColor)?)?,
        caret_color: (caret.tag() != ValueTag::Null)
            .then(|| color(heap, caret))
            .transpose()?,
        filter_edits: get(EditFilter)?.tag() != ValueTag::Null,
        ..Default::default()
    })
}

fn read(heap: &Heap, host: Value, f: TextInputField) -> Result<Value, HeapError> {
    heap.host_property(PropertyId {
        host,
        field: f.index() as u32,
    })
}

// The widget owns caret layout and IME preedit. The stage owns committed text only.
#[derive(Default)]
pub(super) struct Editor {
    model: Option<RootHandle>,
    text: Arc<str>,
    selection: TextSelection,
    revision: u64,
    entries: Vec<Delta>,
    cursor: usize,
    typing: bool,
    active: Option<(TaskId, Option<TextEdit>)>,
    pending: VecDeque<Arc<TextInputReplay>>,
    generation: u64,
    sequence: u64,
}

impl Editor {
    pub(super) fn new(
        heap: &Heap,
        host: Value,
        kind: &NodeKind,
    ) -> Result<Option<Box<Self>>, HeapError> {
        let NodeKind::TextInput { value, .. } = kind else {
            return Ok(None);
        };
        Ok(Some(Box::new(Self {
            model: Some(heap.handle(read(heap, host, TextInputField::Value)?)?),
            text: value.clone(),
            ..Self::default()
        })))
    }
    fn sync(&mut self, heap: &mut Heap, host: Value) -> Result<(), AdapterError> {
        let current = read(heap, host, TextInputField::Value)?;
        let model = Some(heap.handle(current)?);
        if self.model != model {
            let text = text::read_string(heap, current)?;
            let anchor = text.floor_char_boundary(self.selection.anchor);
            let focus = text.floor_char_boundary(self.selection.focus);
            let revision = self.revision + 1;
            let mut replacement = Self {
                model,
                text: text.into(),
                revision,
                generation: revision,
                ..Default::default()
            };
            replacement.publish(heap, host, None, TextSelection { anchor, focus }, (0, 0))?;
            *self = replacement;
        }
        Ok(())
    }
    pub(super) fn project(
        &mut self,
        heap: &mut Heap,
        host: Value,
        fields: Value,
        multiline: bool,
        previous: &TextInputOptions,
    ) -> Result<NodeKind, AdapterError> {
        self.sync(heap, host)?;
        let mut options = options(heap, fields, previous.placeholder.as_ref())?;
        options.selection = self.selection;
        options.selection_revision = self.revision;
        options.pending_edit = self.active.is_some() || !self.pending.is_empty();
        if self.active.is_none() {
            options.replay = self.pending.front().cloned();
        }
        Ok(NodeKind::TextInput {
            value: self.text.clone(),
            multiline,
            options,
        })
    }

    fn publish(
        &mut self,
        heap: &mut Heap,
        host: Value,
        text: Option<Arc<str>>,
        selected: TextSelection,
        (cursor, len): (usize, usize),
    ) -> Result<Value, HeapError> {
        let displayed = text.as_deref().unwrap_or(&self.text);
        if !displayed.is_char_boundary(selected.anchor)
            || !displayed.is_char_boundary(selected.focus)
        {
            return Err(HeapError::OutOfBounds);
        }
        let metric = |i| PropertyId {
            host,
            field: metrics() + i,
        };
        let a = (metric(0), Value::int(selected.anchor as i64));
        let b = (metric(1), Value::int(selected.focus as i64));
        let c = (metric(2), Value::bool(cursor > 0));
        let d = (metric(3), Value::bool(cursor < len));
        let mut value = Value::NULL;
        if let Some(text) = text {
            value = heap.alloc_string(&text)?;
            let property = PropertyId {
                host,
                field: TextInputField::Value.index() as u32,
            };
            heap.publish_host_properties(&[a, b, c, d, (property, value)])?;
            self.model = Some(heap.handle(value)?);
            self.text = text;
        } else {
            heap.publish_host_properties(&[a, b, c, d])?;
        }
        self.selection = selected;
        self.cursor = cursor;
        self.typing = false;
        Ok(value)
    }
}

struct Delta {
    edit: TextEdit,
    removed: String,
    inserted: String,
    _memory: aside_vm::HeapReservation,
}

impl Editor {
    fn replacement<'a>(&self, next: &'a str, edit: &TextEdit) -> Result<&'a str, HeapError> {
        let start = edit.range.start;
        if !self.text.is_char_boundary(edit.before.focus)
            || !self.text.is_char_boundary(edit.before.anchor)
        {
            return Err(HeapError::OutOfBounds);
        }
        self.text
            .get(edit.range.clone())
            .ok_or(HeapError::OutOfBounds)?;
        let end = next
            .len()
            .checked_sub(self.text.len() - edit.range.end)
            .ok_or(HeapError::OutOfBounds)?;
        let new = next.get(start..end).ok_or(HeapError::OutOfBounds)?;
        if next[..start] != self.text[..start] || next[end..] != self.text[edit.range.end..] {
            return Err(HeapError::TypeMismatch);
        }
        Ok(new)
    }
    fn replace(
        &mut self,
        heap: &mut Heap,
        host: Value,
        mut edit: TextEdit,
        next: Arc<str>,
    ) -> Result<Value, AdapterError> {
        let start = edit.range.start;
        let new = self.replacement(&next, &edit)?;
        let old = &self.text[edit.range.clone()];
        let (removed_len, added_len) = (old.len(), new.len());
        let merge = self.entries.last().filter(|d| {
            self.typing
                && d.edit.after == edit.before
                && d.edit.kind == edit.kind
                && match edit.kind {
                    TextEditKind::Insert => {
                        old.is_empty() && start == d.edit.range.start + d.inserted.len()
                    }
                    TextEditKind::Delete => new.is_empty() && start == d.edit.range.start,
                    TextEditKind::Backspace => {
                        new.is_empty() && edit.range.end == d.edit.range.start
                    }
                    TextEditKind::Transaction => false,
                }
        });
        let cursor = self.cursor + usize::from(merge.is_none());
        let extra = merge.map_or(0, |d| d.removed.len() + d.inserted.len());
        let bytes = size_of::<Delta>() + old.len() + new.len() + extra;
        let memory = heap.budget_usage().reserve(bytes as u64)?;
        let (removed, inserted) = if let Some(prior) = merge {
            edit.before = prior.edit.before;
            edit.range.start = start.min(prior.edit.range.start);
            let r = prior.removed.as_str();
            let removed = if edit.kind == TextEditKind::Backspace {
                [old, r].concat()
            } else {
                [r, old].concat()
            };
            (removed, [prior.inserted.as_str(), new].concat())
        } else {
            (old.to_owned(), new.to_owned())
        };
        let value = self.publish(heap, host, Some(next), edit.after, (cursor, cursor))?;
        self.entries.truncate(cursor - 1);
        self.typing =
            edit.before.anchor == edit.before.focus && (removed.is_empty() || inserted.is_empty());
        self.entries.push(Delta {
            edit,
            removed,
            inserted,
            _memory: memory,
        });
        self.remap(start, removed_len, added_len);
        Ok(value)
    }
    fn remap(&mut self, start: usize, old: usize, new: usize) {
        for item in &mut self.pending {
            if let TextInputIntent::Selection { mut selection } = *item.intent {
                for p in [&mut selection.anchor, &mut selection.focus] {
                    *p = if *p > start && *p >= start + old {
                        *p - old + new
                    } else {
                        (*p).min(start + new)
                    };
                }
                Arc::make_mut(item).intent = Arc::new(TextInputIntent::Selection { selection });
            }
        }
    }
}

impl StageBinding {
    pub(in crate::aside) fn retire_text_operation(&mut self, node: NodeId, task: TaskId) {
        if let Some(e) = self.handles.get_mut(&node).and_then(|b| b.editor.as_mut())
            && e.active.take_if(|(owner, _)| *owner == task).is_some()
        {
            self.invalidate_projection(node);
        }
    }
}

impl crate::aside::Session {
    /// Publish committed editor state. Composition stays in the focused widget.
    pub(in crate::aside) fn text_input(&mut self, input: &NodeText) -> Result<bool, AdapterError> {
        use crate::aside::CallbackTarget;
        use TextInputEvent::*;
        use aside_vm::bytecode::Context;
        use reel_core::result::{RejectCode, RejectReason};
        self.live()?;
        let id = input.node;
        let cleanup = matches!(input.event, CompositionCancelled | ReplayCompleted(_));
        if !self.fg.stage.handles.contains_key(&id)
            || !cleanup && !self.fg.stage.permits_input(self.vm.heap(), id)?
        {
            return Ok(false);
        }
        let host = self.fg.stage.value(self.vm.heap(), id)?;
        let Some(e) = self.fg.stage.handles.get_mut(&id).unwrap().editor.as_mut() else {
            return Ok(false);
        };
        let heap = self.vm.heap_mut();
        e.sync(heap, host)?;
        let replay = input.event.replay_id();
        let mut notify = None;
        let mut start = |vm: &mut aside_vm::executor::Vm, method, args: &[Value], context| {
            let target = CallbackTarget::Node(id);
            self.fg.scheduler
                .start_callback(vm, &mut self.reading, target, method, args, context)
        };
        match &input.event {
            CompositionCancelled => e
                .pending
                .retain(|p| !matches!(*p.intent, TextInputIntent::Preedit { .. })),
            ReplayCompleted(token) => {
                if e.pending.front().is_some_and(|p| p.id == *token) {
                    e.pending.pop_front();
                }
            }
            Deferred { intent, revision } => {
                if *revision < e.generation
                    || *revision > e.revision
                    || *revision != e.revision
                        && matches!(**intent, TextInputIntent::Selection { .. })
                {
                    return Ok(false);
                }
                let limits = self.fg.stage.editing_limits;
                let bytes: usize = e.pending.iter().map(|p| p.intent.text_bytes()).sum();
                if e.pending.len() >= limits.max_events
                    || intent.text_bytes() > limits.max_text_bytes.saturating_sub(bytes)
                {
                    return Err(AdapterError::InputQueue(RejectReason::new(
                        RejectCode::Busy,
                        "editing queue full",
                    )));
                }
                e.sequence += 1;
                let id = TextInputReplayId {
                    generation: e.generation,
                    sequence: e.sequence,
                };
                e.pending.push_back(Arc::new(TextInputReplay {
                    id,
                    intent: intent.clone(),
                }));
            }
            _ if e.active.is_some() || replay != e.pending.front().map(|p| p.id) => {
                return Ok(false);
            }
            Submitted { value, .. } if *value == e.text => {
                e.typing = false;
                notify = Some((
                    TextInputField::OnSubmit,
                    read(heap, host, TextInputField::Value)?,
                ));
            }
            Selection {
                value,
                selection,
                revision,
                ..
            } if *revision == e.revision && *value == e.text => {
                e.publish(heap, host, None, *selection, (e.cursor, e.entries.len()))?;
            }
            _ if read(heap, host, TextInputField::ReadOnly)?.as_bool() == Some(true) => {
                return Ok(false);
            }
            Changed {
                previous,
                value,
                edit,
            } if *previous == e.text && edit.revision == e.revision => {
                let filter = read(heap, host, TextInputField::EditFilter)?;
                if filter.tag() == ValueTag::Null {
                    let value = e.replace(heap, host, edit.clone(), value.clone())?;
                    notify = Some((TextInputField::OnChange, value));
                } else {
                    let inserted = e.replacement(value, edit)?;
                    let proposal = runtime::proposal(heap, host, value, edit, inserted)?;
                    let adapter = self
                        .natives
                        .text_filter
                        .ok_or(AdapterError::Input("missing edit filter"))?;
                    let method = self.vm.bind_native(host, adapter)?;
                    let task = start(&mut self.vm, method, &[proposal, filter], Context::NoWait)?;
                    e.active = Some((task, Some(edit.clone())));
                }
            }
            Undo {
                value, revision, ..
            }
            | Redo {
                value, revision, ..
            } if *revision == e.revision && *value == e.text => {
                let name = if matches!(input.event, Redo { .. }) {
                    "redo"
                } else {
                    "undo"
                };
                let method = self
                    .vm
                    .bind_host_method(host, name)?
                    .ok_or(AdapterError::Input("missing history command"))?;
                let task = start(&mut self.vm, method, &[], Context::Ordinary)?;
                e.active = Some((task, None));
            }
            _ => return Ok(false),
        }
        if replay.is_some() {
            e.pending.pop_front();
        }
        self.fg.stage.invalidate_projection(id);
        self.fg.stage
            .record_change(crate::aside::stage::ProjectionOrigin::Authored);
        self.sync_stage()?;
        if let Some((field, value)) = notify {
            let callback = read(self.vm.heap(), host, field)?;
            self.start_text_callback(id, host, callback, value)?;
        }
        Ok(true)
    }
}
