//! Committed text is written through the same property binding as other controls.
use super::*;
use reel_ui::{
    stage::{NodeText, TextInputOptions},
    widgets::{TextInputEvent, TextSelection},
};
pub(in crate::aside) mod filter;
mod history;
mod queue;
mod runtime;
pub(super) use history::History;
pub(super) use runtime::describe;
pub(in crate::aside) use runtime::{Command, contracts, dispatch, documentation};

/// UI batches and editor transactions can commit at different times. Both
/// handles are weak, even while an older frame still displays its own string.
#[derive(Clone, Copy)]
pub(super) struct Source {
    displayed: Option<HeapHandle>,
    published: HeapHandle,
}

impl Source {
    pub(super) fn displayed(value: HeapHandle) -> Self {
        Self {
            displayed: Some(value),
            published: value,
        }
    }
}

impl NodeBinding {
    fn text_source(&self) -> Option<Source> {
        match self.source {
            NodeSource::TextInput(source) => Some(source),
            _ => None,
        }
    }

    fn text_model_current(&self, value: HeapHandle) -> bool {
        self.text_source()
            .is_some_and(|source| source.published == value)
    }

    fn commit_text_value(&mut self, value: HeapHandle) {
        self.source = NodeSource::TextInput(Source {
            displayed: self.text_source().and_then(|source| source.displayed),
            published: value,
        });
    }

    pub(super) fn project_text_input(
        &mut self,
        heap: &mut Heap,
        host: Value,
        fields: Value,
        previous: &Arc<str>,
        multiline: bool,
        previous_options: &TextInputOptions,
    ) -> Result<(NodeKind, NodeSource), AdapterError> {
        let current = heap
            .dict_entry(fields, TextInputField::Value.index() as u32)?
            .1;
        let handle = heap.handle(current)?;
        let displayed = self.text_source().and_then(|source| source.displayed);
        let value = if displayed == Some(handle)
            || displayed.is_none() && text::matches_string(heap, current, previous)?
        {
            previous.clone()
        } else {
            Arc::from(text::read_string(heap, current)?)
        };
        if !self.text_model_current(handle) {
            let reset = SelectionReset::prepare(heap, host, current, None)?;
            publish(heap, host, None, reset.selection, false, false)?;
            reset.commit(heap, host, self, handle)?;
        }
        let mut kind = NodeKind::TextInput {
            multiline,
            options: options(heap, fields, Some(previous_options))?,
            value,
        };
        project(heap, host, &mut kind)?;
        queue::project(self.text_history.as_deref(), &mut kind);
        Ok((kind, NodeSource::TextInput(Source::displayed(handle))))
    }
}

fn byte_boundary(
    heap: &Heap,
    value: Value,
    length: usize,
    offset: usize,
) -> Result<bool, HeapError> {
    Ok(offset == length
        || offset < length && heap.byte_segment(value, offset as u32)?[0] & 0xc0 != 0x80)
}

struct SelectionReset {
    selection: TextSelection,
    revision: u64,
}

impl SelectionReset {
    fn prepare(
        heap: &Heap,
        host: Value,
        current: Value,
        resumed: Option<TextSelection>,
    ) -> Result<Self, HeapError> {
        let selection = if let Some(requested) = resumed {
            requested
        } else {
            let mut selected = selection(heap, host)?;
            let length = heap.info(current)?.len as usize;
            for offset in [&mut selected.anchor, &mut selected.focus] {
                *offset = (*offset).min(length);
                while !byte_boundary(heap, current, length, *offset)? {
                    *offset -= 1;
                }
            }
            selected
        };
        let revision = revision(heap, host)?
            .checked_add(1)
            .ok_or(HeapError::IdentityExhausted)?;
        Ok(Self {
            selection,
            revision,
        })
    }

    // Both synchronous projection and a resumable native command publish the
    // metric writes first. Only an accepted publication retires the journal.
    fn commit(
        self,
        heap: &mut Heap,
        host: Value,
        binding: &mut NodeBinding,
        value: HeapHandle,
    ) -> Result<(), HeapError> {
        set_revision(heap, host, self.revision)?;
        binding.text_history = None;
        binding.commit_text_value(value);
        Ok(())
    }
}

pub(super) const METRICS: [&str; 4] = [
    "selection_anchor",
    "selection_focus",
    "can_undo",
    "can_redo",
];
pub(super) fn metrics() -> u32 {
    (TextInputField::PROPERTIES.len()
        + NodeProperty::PROPERTIES.len()
        + interaction::Field::NAMES.len()) as u32
}
fn selection(heap: &Heap, host: Value) -> Result<TextSelection, HeapError> {
    Ok(TextSelection {
        anchor: heap
            .host_property(PropertyId {
                host,
                field: metrics(),
            })?
            .as_int()
            .unwrap() as usize,
        focus: heap
            .host_property(PropertyId {
                host,
                field: metrics() + 1,
            })?
            .as_int()
            .unwrap() as usize,
    })
}
fn revision(heap: &Heap, host: Value) -> Result<u64, HeapError> {
    Ok(heap
        .host_payload(host, node_payload::COUNTER)?
        .as_int()
        .unwrap() as u64)
}
fn set_revision(heap: &mut Heap, host: Value, revision: u64) -> Result<(), HeapError> {
    heap.set_host_payload(host, node_payload::COUNTER, Value::int(revision as i64))
}
pub(super) fn project(heap: &Heap, host: Value, kind: &mut NodeKind) -> Result<(), HeapError> {
    if let NodeKind::TextInput { options, .. } = kind {
        options.selection = selection(heap, host)?;
        options.selection_revision = revision(heap, host)?;
    }
    Ok(())
}

fn value_property(host: Value) -> PropertyId {
    PropertyId {
        host,
        field: TextInputField::Value.index() as u32,
    }
}

fn metric_writes(
    host: Value,
    selection: TextSelection,
    undo: bool,
    redo: bool,
) -> [(PropertyId, Value); METRICS.len()] {
    let metric = |offset| PropertyId {
        host,
        field: metrics() + offset,
    };
    [
        (metric(0), Value::int(selection.anchor as i64)),
        (metric(1), Value::int(selection.focus as i64)),
        (metric(2), Value::bool(undo)),
        (metric(3), Value::bool(redo)),
    ]
}

fn edit_writes(
    host: Value,
    value: Value,
    selection: TextSelection,
    undo: bool,
    redo: bool,
) -> [(PropertyId, Value); METRICS.len() + 1] {
    let [anchor, focus, undo, redo] = metric_writes(host, selection, undo, redo);
    [anchor, focus, undo, redo, (value_property(host), value)]
}

fn publish(
    heap: &mut Heap,
    host: Value,
    value: Option<Value>,
    selection: TextSelection,
    undo: bool,
    redo: bool,
) -> Result<(), HeapError> {
    match value {
        Some(value) => {
            heap.publish_host_properties(&edit_writes(host, value, selection, undo, redo))
        }
        None => heap.publish_host_properties(&metric_writes(host, selection, undo, redo)),
    }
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
    #[aside(name = "edit_filter", ty = Any, doc_type = filter::source_type(), default = null, validate = validate_callback)]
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
    if index == count + NodeProperty::TextGradient.index() as u32 && value.tag() != ValueTag::Null {
        return Err(HeapError::TypeMismatch);
    }
    if (metrics()..metrics() + 4).contains(&index) {
        if index < metrics() + 2 {
            if value.as_int().is_some_and(|n| n >= 0) {
                Ok(())
            } else {
                Err(HeapError::TypeMismatch)
            }
        } else if value.as_bool().is_some() {
            Ok(())
        } else {
            Err(HeapError::TypeMismatch)
        }
    } else if multiline && index == TextInputField::Value.index() as u32 {
        if heap.info(value)?.kind == ObjectKind::String {
            Ok(())
        } else {
            Err(HeapError::TypeMismatch)
        }
    } else if index < count {
        TextInputField::validate(heap, index, value)
    } else {
        if index - count == NodeProperty::WritingMode.index() as u32
            && super::writing_mode(heap, value)?.is_vertical()
        {
            return Err(HeapError::TypeMismatch);
        }
        validate_layout_property(heap, index - count, value)
    }
}
pub(super) fn kind(heap: &Heap, fields: Value, multiline: bool) -> Result<NodeKind, AdapterError> {
    let gradient = heap
        .dict_entry(
            fields,
            (TextInputField::PROPERTIES.len() + NodeProperty::TextGradient.index()) as u32,
        )?
        .1;
    if gradient.tag() != ValueTag::Null {
        return Err(AdapterError::Input(
            "text_gradient for editable text must be null",
        ));
    }
    for index in 0..TextInputField::PROPERTIES.len() as u32 {
        validate(heap, index, heap.dict_entry(fields, index)?.1, multiline)?;
    }
    Ok(NodeKind::TextInput {
        value: text::read_string(heap, heap.dict_entry(fields, 0)?.1)?.into(),
        multiline,
        options: options(heap, fields, None)?,
    })
}

fn options(
    heap: &Heap,
    fields: Value,
    previous: Option<&TextInputOptions>,
) -> Result<TextInputOptions, AdapterError> {
    let get = |field: TextInputField| -> Result<Value, HeapError> {
        Ok(heap.dict_entry(fields, field.index() as u32)?.1)
    };
    let hint = get(TextInputField::Placeholder)?;
    // An unchanged hint shares the existing Arc instead of copying text on every sync.
    let placeholder = if heap.info(hint)?.len == 0 {
        None
    } else if let Some(old) = previous.and_then(|old| old.placeholder.as_ref())
        && text::matches_string(heap, hint, old)?
    {
        Some(old.clone())
    } else {
        Some(text::read_string(heap, hint)?.into())
    };
    let caret = get(TextInputField::CaretColor)?;
    Ok(TextInputOptions {
        placeholder,
        read_only: boolean(get(TextInputField::ReadOnly)?)?,
        password: boolean(get(TextInputField::Password)?)?,
        selection_color: color(heap, get(TextInputField::SelectionColor)?)?,
        caret_color: if caret.tag() == ValueTag::Null {
            None
        } else {
            Some(color(heap, caret)?)
        },
        selection: Default::default(),
        selection_revision: 0,
        pending_edit: false,
        filter_edits: get(TextInputField::EditFilter)?.tag() != ValueTag::Null,
        replay: None,
    })
}

pub(in crate::aside) enum InputAction {
    Ignored,
    Applied,
    Notify {
        target: Value,
        callback: Value,
        value: Value,
    },
    History {
        target: Value,
        redo: bool,
    },
    Filter {
        target: Value,
        proposal: Value,
        filter: Value,
    },
}

impl StageBinding {
    #[cfg(test)]
    pub(in crate::aside) fn text_history_entries(
        &self,
        node: reel_ui::stage::NodeId,
    ) -> Option<usize> {
        self.handles
            .get(&node)?
            .text_history
            .as_ref()
            .map(|h| h.entries.len())
    }
    pub(in crate::aside) fn text_input(
        &mut self,
        heap: &mut Heap,
        input: &NodeText,
    ) -> Result<InputAction, AdapterError> {
        let node = input.node;
        let replay = input.event.replay_id();
        if let Some(id) = replay
            && !self.text_replay_current(node, id)
        {
            return Ok(InputAction::Ignored);
        }
        match &input.event {
            TextInputEvent::CompositionCancelled => {
                self.cancel_text_composition(node);
                return Ok(InputAction::Applied);
            }
            TextInputEvent::ReplayCompleted(id) => {
                self.complete_text_replay(node, *id);
                return Ok(InputAction::Applied);
            }
            _ => {}
        }
        if !self
            .scene
            .node(node)
            .is_some_and(|node| matches!(node.kind, NodeKind::TextInput { .. }))
            || !self.permits_input(heap, node)?
        {
            return Ok(InputAction::Ignored);
        }
        let target = self.value(heap, node)?;
        let property = |field: TextInputField| PropertyId {
            host: target,
            field: field.index() as u32,
        };
        if matches!(
            input.event,
            TextInputEvent::Changed { .. }
                | TextInputEvent::Undo { .. }
                | TextInputEvent::Redo { .. }
        ) && heap
            .host_property(property(TextInputField::ReadOnly))?
            .as_bool()
            == Some(true)
        {
            return Ok(InputAction::Ignored);
        }
        let current_value =
            |baseline: &str, requested: Option<u64>| -> Result<Option<Value>, AdapterError> {
                if let Some(requested) = requested
                    && requested != revision(heap, target)?
                {
                    return Ok(None);
                }
                let current = heap.host_property(value_property(target))?;
                Ok(text::matches_string(heap, current, baseline)?.then_some(current))
            };
        let action = match &input.event {
            TextInputEvent::Deferred {
                intent,
                revision: requested,
            } => {
                return self.queue_text_intent(
                    heap,
                    node,
                    intent,
                    *requested,
                    revision(heap, target)?,
                );
            }
            TextInputEvent::Undo {
                value, revision, ..
            }
            | TextInputEvent::Redo {
                value, revision, ..
            } => {
                if current_value(value, Some(*revision))?.is_none() {
                    return Ok(InputAction::Ignored);
                }
                return Ok(InputAction::History {
                    target,
                    redo: matches!(input.event, TextInputEvent::Redo { .. }),
                });
            }
            TextInputEvent::Selection {
                value: baseline,
                selection,
                revision,
                ..
            } => {
                if current_value(baseline, Some(*revision))?.is_none() {
                    return Ok(InputAction::Ignored);
                }
                validate_selection(baseline, *selection)?;
                let history = self.handles.get_mut(&node).unwrap().text_history.as_mut();
                let (undo, redo) = history
                    .as_ref()
                    .map_or((false, false), |h| (h.can_undo(), h.can_redo()));
                publish(heap, target, None, *selection, undo, redo)?;
                if let Some(history) = history {
                    history.split();
                }
                InputAction::Applied
            }
            TextInputEvent::Changed {
                edit,
                value,
                previous: baseline,
            } => {
                let Some(current) = current_value(baseline, Some(edit.revision))? else {
                    return Ok(InputAction::Ignored);
                };
                let (removed, inserted) = replacement(baseline, value, edit)?;
                let filter = heap.host_property(property(TextInputField::EditFilter))?;
                if filter.tag() != ValueTag::Null {
                    let proposal = filter::alloc_proposal(heap, current, value, inserted, edit)?;
                    return Ok(InputAction::Filter {
                        target,
                        proposal,
                        filter,
                    });
                }
                let value = heap.alloc_string(value)?;
                let expected = heap.handle(current)?;
                let binding = self.handles.get_mut(&node).unwrap();
                let mut candidate =
                    if binding.text_history.is_none() || !binding.text_model_current(expected) {
                        Some(History::new(heap)?)
                    } else {
                        None
                    };
                let history = candidate
                    .as_deref_mut()
                    .unwrap_or_else(|| binding.text_history.as_deref_mut().unwrap());
                let prepared = history.prepare(edit, removed, inserted)?;
                if let Err(error) = publish(heap, target, Some(value), edit.after, true, false) {
                    history.abort(prepared);
                    return Err(error.into());
                }
                history.commit(prepared, edit, removed, inserted);
                binding.commit_text_value(heap.handle(value)?);
                if let Some(candidate) = candidate {
                    binding.text_history = Some(candidate);
                }
                InputAction::Notify {
                    target,
                    callback: heap.host_property(property(TextInputField::OnChange))?,
                    value,
                }
            }
            TextInputEvent::Submitted { value, .. } => {
                let Some(current) = current_value(value, None)? else {
                    return Ok(InputAction::Ignored);
                };
                if let Some(history) = self.handles.get_mut(&node).unwrap().text_history.as_mut() {
                    history.split();
                }
                InputAction::Notify {
                    target,
                    callback: heap.host_property(property(TextInputField::OnSubmit))?,
                    value: current,
                }
            }
            TextInputEvent::ReplayCompleted(_) | TextInputEvent::CompositionCancelled => {
                unreachable!("queue event already handled")
            }
        };
        if let Some(id) = replay {
            self.complete_text_replay(node, id);
        }
        Ok(action)
    }
}

fn validate_selection(value: &str, selection: TextSelection) -> Result<(), HeapError> {
    if value.is_char_boundary(selection.anchor) && value.is_char_boundary(selection.focus) {
        Ok(())
    } else {
        Err(HeapError::OutOfBounds)
    }
}

/// Validate the single replacement emitted by the shared editor. Both filtered
/// and immediate publication use these same UTF-8 and proposal checks.
fn replacement<'a>(
    baseline: &'a str,
    value: &'a str,
    edit: &reel_ui::widgets::TextEdit,
) -> Result<(&'a str, &'a str), HeapError> {
    let removed = baseline
        .get(edit.range.clone())
        .ok_or(HeapError::OutOfBounds)?;
    let inserted_end = value
        .len()
        .checked_sub(baseline.len() - edit.range.end)
        .ok_or(HeapError::OutOfBounds)?;
    let inserted = value
        .get(edit.range.start..inserted_end)
        .ok_or(HeapError::OutOfBounds)?;
    if baseline[..edit.range.start] != value[..edit.range.start]
        || baseline[edit.range.end..] != value[inserted_end..]
    {
        return Err(HeapError::TypeMismatch);
    }
    validate_selection(baseline, edit.before)?;
    validate_selection(value, edit.after)?;
    Ok((removed, inserted))
}
