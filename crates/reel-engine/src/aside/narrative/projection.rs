//! Rebuild current observable rows without republishing a dialogue operation.
use super::*;

/// Public collections stay bound to the current Root. The private dialogue
/// rows, current line builder and partial group are traced by the model roots.
pub(in crate::aside) struct ReadingProjection {
    phase: Phase,
    rows: Value,
    ids: Value,
    options: Value,
    progress: DialogueProgress,
    first: Option<Value>,
}

enum Phase {
    Page {
        lines: Value,
        index: usize,
        builder: Option<RowBuilder>,
    },
    Private {
        index: usize,
        builder: Option<RowBuilder>,
    },
    Choice {
        index: usize,
        key: Option<Value>,
        text: StringBuilder,
    },
    Group(usize),
    HistoryLine {
        group: usize,
        lines: Value,
        index: usize,
        builder: Option<RowBuilder>,
    },
    Locale {
        group: usize,
        lines: Value,
        locale: StringBuilder,
    },
    Publish,
}

impl ReadingProjection {
    pub(in crate::aside) fn begin(
        model: &mut Narrative,
        heap: &mut Heap,
    ) -> Result<Self, AdapterError> {
        // Existing references captured by Root must see the rebuilt contents.
        let mut reset = |host, field| -> Result<Value, HeapError> {
            let previous = heap.host_property(PropertyId { host, field })?;
            let empty = heap.alloc_array(&[])?;
            heap.commit_collection(previous, empty)?;
            Ok(previous)
        };
        let lines = reset(model.dialogue, DialogueField::Lines as u32)?;
        let ids = reset(model.dialogue, DialogueField::CurrentLineIds as u32)?;
        let options = reset(model.choice, ChoiceField::Options as u32)?;
        if let Some(history) = &mut model.history {
            history.begin_projection(heap)?;
        }
        let rows = heap.alloc_array(&[])?;
        heap.array_push(model.roots, rows)?;
        Ok(Self {
            phase: Phase::Page {
                lines,
                index: 0,
                builder: None,
            },
            rows,
            ids,
            options,
            progress: DialogueProgress::default(),
            first: None,
        })
    }

    /// One slice unit advances at most one row field, media item or group.
    pub(in crate::aside) fn step(
        &mut self,
        model: &mut Narrative,
        heap: &mut Heap,
        session: &Session,
        chunk: usize,
    ) -> Result<bool, AdapterError> {
        let view = session.view();
        let roots = model.roots;
        match &mut self.phase {
            Phase::Page {
                lines,
                index,
                builder,
            } => {
                if !model.page.cleared
                    && let Some(line) = model.page.lines.get(*index)
                {
                    let Some((row, id)) = project_dialogue_row(builder, heap, roots, line, chunk)?
                    else {
                        return Ok(false);
                    };
                    // A displayed group starts at line zero. The most recent
                    // group supplies the ADV fields even after its wait ends.
                    if line.id().index() == 0 {
                        self.first = Some(row);
                        self.progress = DialogueProgress::group();
                    }
                    self.progress
                        .include(line.id().index(), DialogueProgress::line(line));
                    heap.array_push(*lines, row)?;
                    if matches!(view.interaction, Some(InteractionView::Dialogue(dialogue)) if dialogue.id() == line.id().interaction_id())
                    {
                        heap.array_push(self.rows, row)?;
                        heap.array_push(self.ids, id)?;
                    }
                    *index += 1;
                } else if let Some(InteractionView::Dialogue(dialogue)) = view.interaction {
                    let projected = heap.sequence_len(self.rows)? as usize;
                    if projected == 0 {
                        self.first = None;
                        self.progress = DialogueProgress::group();
                    }
                    self.progress.read &= dialogue.previously_read();
                    self.phase = if projected < dialogue.lines().len() {
                        Phase::Private {
                            index: projected,
                            builder: None,
                        }
                    } else {
                        Phase::Group(0)
                    };
                } else if let Some(InteractionView::Choice(choice)) = view.interaction
                    && !choice.options().is_empty()
                {
                    self.phase = Phase::Choice {
                        index: 0,
                        key: None,
                        text: StringBuilder::new(heap, roots)?,
                    };
                } else {
                    self.phase = Phase::Group(0);
                }
            }
            Phase::Private { index, builder } => {
                // A cleared page has no visible rows, but an open speech can
                // still reveal, accept input, and reappear when text changes.
                let Some(InteractionView::Dialogue(dialogue)) = view.interaction else {
                    return Err(AdapterError::Input(
                        "restored dialogue changed during projection",
                    ));
                };
                let line = &dialogue.lines()[*index];
                if let Some((row, id)) = project_dialogue_row(builder, heap, roots, line, chunk)? {
                    heap.array_push(self.rows, row)?;
                    if !model.page.cleared {
                        heap.array_push(self.ids, id)?;
                    }
                    self.progress.include(*index, DialogueProgress::line(line));
                    *index += 1;
                    if *index == dialogue.lines().len() {
                        self.phase = Phase::Group(0);
                    }
                }
            }
            Phase::Choice { index, key, text } => {
                let Some(InteractionView::Choice(choice)) = view.interaction else {
                    return Err(AdapterError::Input(
                        "restored choice changed during projection",
                    ));
                };
                let option = &choice.options()[*index];
                let source = if key.is_some() {
                    option.label()
                } else {
                    option.key()
                };
                if !text.step(heap, source, chunk)? {
                    return Ok(false);
                }
                if let Some(key) = key.take() {
                    push_option(heap, self.options, *index, key, text.value)?;
                    heap.array_pop(roots)?; // label
                    heap.array_pop(roots)?; // key
                    *index += 1;
                    if *index == choice.options().len() {
                        self.phase = Phase::Group(0);
                        return Ok(false);
                    }
                } else {
                    *key = Some(text.value);
                }
                *text = StringBuilder::new(heap, roots)?;
            }
            Phase::Group(group) => {
                if model.history.is_some() && *group < view.history.len() {
                    let lines = array(heap)?;
                    heap.array_push(roots, lines)?;
                    self.phase = Phase::HistoryLine {
                        group: *group,
                        lines,
                        index: 0,
                        builder: None,
                    };
                } else {
                    self.phase = Phase::Publish;
                }
            }
            Phase::HistoryLine {
                group,
                lines,
                index,
                builder,
            } => {
                let history = model.history.as_mut().unwrap();
                if let Some(line) = view.history[*group].lines().get(*index) {
                    if let Some(row) =
                        project_history_row(builder, heap, roots, line, history, chunk)?
                    {
                        heap.array_push(*lines, row)?;
                        *index += 1;
                    }
                } else {
                    self.phase = Phase::Locale {
                        group: *group,
                        lines: *lines,
                        locale: StringBuilder::new(heap, roots)?,
                    };
                }
            }
            Phase::Locale {
                group,
                lines,
                locale,
            } => {
                let entry = &view.history[*group];
                if locale.step(heap, entry.page_locale(), chunk)? {
                    let history = model.history.as_mut().unwrap();
                    history.project_group(heap, entry, *lines, locale.value)?;
                    heap.array_pop(roots)?; // locale
                    heap.array_pop(roots)?; // group lines
                    self.phase = Phase::Group(*group + 1);
                }
            }
            Phase::Publish => {
                let interaction = match view.interaction {
                    Some(InteractionView::Dialogue(dialogue)) => ProjectedInteraction::Dialogue {
                        id: dialogue.id(),
                        text_revision: dialogue.text_revision,
                        rows: self.rows,
                    },
                    Some(InteractionView::Choice(choice)) => {
                        ProjectedInteraction::Choice(choice.id())
                    }
                    None => ProjectedInteraction::Idle,
                };
                let first = self
                    .first
                    .map(|row| LineValues::from_row(heap, row))
                    .transpose()?;
                model.install_interaction(heap, interaction)?;
                model.publish_first(heap, first)?;
                model.publish_progress(heap, self.progress)?;
                model.sync_reading(heap, session)?;
                heap.array_pop(roots)?; // dialogue rows now held by the active model
                return Ok(true);
            }
        }
        Ok(false)
    }
}

enum RowInput<'a> {
    Dialogue(&'a crate::DialogueLine),
    History(&'a crate::HistoryLine),
}
impl RowInput<'_> {
    fn id(&self) -> crate::DialogueLineId {
        match self {
            Self::Dialogue(l) => l.id,
            Self::History(l) => l.id,
        }
    }
    fn content(&self) -> &crate::TextContent {
        match self {
            Self::Dialogue(l) => &l.content,
            Self::History(l) => &l.content,
        }
    }
    fn name(&self) -> &str {
        match self {
            Self::Dialogue(l) => &l.speaker_name,
            Self::History(l) => &l.speaker_name,
        }
    }
    fn speaker(&self) -> Option<&str> {
        match self {
            Self::Dialogue(l) => l.speaker_id.as_deref(),
            Self::History(l) => l.speaker_id.as_deref(),
        }
    }
}
struct StringBuilder {
    value: Value,
    offset: usize,
}
impl StringBuilder {
    fn new(heap: &mut Heap, roots: Value) -> Result<Self, AdapterError> {
        let value = heap.alloc_byte_buffer(&[])?;
        heap.array_push(roots, value)?;
        Ok(Self { value, offset: 0 })
    }

    fn step(&mut self, heap: &mut Heap, source: &str, chunk: usize) -> Result<bool, AdapterError> {
        let end = source.len().min(self.offset.saturating_add(chunk));
        heap.bytes_append(self.value, &source.as_bytes()[self.offset..end])?;
        self.offset = end;
        if end < source.len() {
            return Ok(false);
        }
        heap.seal_string(self.value)?;
        Ok(true)
    }
}

// The values array keeps each completed field and the current buffer traced
// until the line record takes ownership. Plain is present only for rich text.
#[derive(Clone, Copy)]
#[repr(u32)]
enum RowField {
    Id,
    SpeakerName,
    SpeakerId,
    ContentId,
    Source,
    Plain,
    Complete,
}

struct RowBuilder {
    values: Value,
    field: RowField,
    string: Option<StringBuilder>,
    media: Option<history::LineMedia>,
}
impl RowBuilder {
    fn new(heap: &mut Heap, roots: Value) -> Result<Self, AdapterError> {
        let values = heap.alloc_array(&[])?;
        heap.array_push(roots, values)?;
        Ok(Self {
            values,
            field: RowField::Id,
            string: None,
            media: None,
        })
    }

    fn step_fields(
        &mut self,
        heap: &mut Heap,
        input: &RowInput<'_>,
        chunk: usize,
    ) -> Result<bool, AdapterError> {
        let id;
        let (text, next) = match self.field {
            RowField::Id => {
                id = line_id(input.id());
                (id.as_str(), RowField::SpeakerName)
            }
            RowField::SpeakerName => (input.name(), RowField::SpeakerId),
            RowField::SpeakerId => {
                let Some(speaker) = input.speaker() else {
                    heap.array_push(self.values, Value::NULL)?;
                    self.field = RowField::ContentId;
                    return Ok(false);
                };
                (speaker, RowField::ContentId)
            }
            RowField::ContentId => (input.content().id(), RowField::Source),
            RowField::Source => {
                let styled = input.content().styled();
                match styled.markup() {
                    Some(markup) => (markup.as_ref(), RowField::Plain),
                    None => (styled.as_ref(), RowField::Complete),
                }
            }
            RowField::Plain => (input.content().styled().as_ref(), RowField::Complete),
            RowField::Complete => return Ok(true),
        };
        if self.string.is_none() {
            self.string = Some(StringBuilder::new(heap, self.values)?);
        }
        if self.string.as_mut().unwrap().step(heap, text, chunk)? {
            self.string = None;
            self.field = next;
        }
        Ok(false)
    }

    fn line_fields(
        &self,
        heap: &mut Heap,
        input: &RowInput<'_>,
    ) -> Result<LineValues, AdapterError> {
        let id = heap.sequence_get(self.values, RowField::Id as u32)?;
        let speaker_name = heap.sequence_get(self.values, RowField::SpeakerName as u32)?;
        let speaker_id = heap.sequence_get(self.values, RowField::SpeakerId as u32)?;
        let content_id = heap.sequence_get(self.values, RowField::ContentId as u32)?;
        let source = heap.sequence_get(self.values, RowField::Source as u32)?;
        let text = if input.content().styled().markup().is_some() {
            let plain = heap.sequence_get(self.values, RowField::Plain as u32)?;
            super::super::rich_text::assemble(heap, source, plain)?
        } else {
            source
        };
        Ok(LineValues {
            id,
            speaker_id,
            speaker_name,
            content_id,
            text,
        })
    }
}

fn project_dialogue_row(
    builder: &mut Option<RowBuilder>,
    heap: &mut Heap,
    roots: Value,
    line: &crate::DialogueLine,
    chunk: usize,
) -> Result<Option<(Value, Value)>, AdapterError> {
    if builder.is_none() {
        *builder = Some(RowBuilder::new(heap, roots)?);
    }
    let row_builder = builder.as_mut().unwrap();
    let input = RowInput::Dialogue(line);
    if !row_builder.step_fields(heap, &input, chunk)? {
        return Ok(None);
    }
    let fields = row_builder.line_fields(heap, &input)?;
    let row = fields.dialogue_record(heap, DialogueProgress::line(line))?;
    heap.array_pop(roots)?;
    *builder = None;
    Ok(Some((row, fields.id)))
}

fn project_history_row(
    builder: &mut Option<RowBuilder>,
    heap: &mut Heap,
    roots: Value,
    line: &crate::HistoryLine,
    history: &mut history::History,
    chunk: usize,
) -> Result<Option<Value>, AdapterError> {
    if builder.is_none() {
        *builder = Some(RowBuilder::new(heap, roots)?);
    }
    let row_builder = builder.as_mut().unwrap();
    let input = RowInput::History(line);
    if !row_builder.step_fields(heap, &input, chunk)? {
        return Ok(None);
    }
    if row_builder.media.is_none() {
        let media = history.prepare_line_media(heap, line)?;
        for value in media.roots() {
            heap.array_push(row_builder.values, value)?;
        }
        row_builder.media = Some(media);
    }
    let media = row_builder.media.as_ref().unwrap();
    if !media.step(heap, line)? {
        return Ok(None);
    }
    let fields = row_builder.line_fields(heap, &input)?;
    let row = history.line_record(heap, fields, media)?;
    heap.array_pop(roots)?;
    *builder = None;
    Ok(Some(row))
}
