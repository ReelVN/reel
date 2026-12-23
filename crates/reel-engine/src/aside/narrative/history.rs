use super::*;
use aside_vm::HeapHandle;

#[cfg(test)]
mod tests;

#[repr(u32)]
enum HistoryLineField {
    Id = 0,
    SpeakerName = 2,
    Text = 4,
    Voice = 5,
    Voices = 6,
    Notes = 8,
}

#[repr(u32)]
enum HistoryGroupField {
    Id = 0,
    Lines = 3,
    SpeakerName = 4,
    Text = 5,
}

/// Prepare a private tail before changing the observable array. Retained row
/// values are reused; one payload swap detaches the prefix and notifies once.
fn retain_tail(
    heap: &mut Heap,
    array: Value,
    remove: u32,
    roots: Value,
) -> Result<(), AdapterError> {
    if remove == 0 {
        return Ok(());
    }
    let len = heap.sequence_len(array)?;
    let prepared = heap.alloc_array(&[])?;
    heap.array_push(roots, prepared)?;
    let result = (|| {
        for index in remove..len {
            let value = heap.sequence_get(array, index)?;
            heap.array_push(prepared, value)?;
        }
        heap.commit_collection(array, prepared)?;
        heap.request_collection();
        Ok(())
    })();
    heap.array_pop(roots)?;
    result
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct History {
    pub value: Value,
    groups: usize,
    first_group: Option<u64>,
    #[serde(skip)]
    first_line: Option<usize>,
    #[serde(skip)]
    keys: super::super::observable::SchemaKeys,
    #[serde(skip)]
    empty_media: Option<HeapHandle>,
}

pub(super) struct LineMedia {
    voices: Value,
    portrait: Value,
    notes: Value,
}

impl LineMedia {
    pub(super) fn roots(&self) -> [Value; 3] {
        [self.voices, self.portrait, self.notes]
    }

    pub(super) fn step(
        &self,
        heap: &mut Heap,
        line: &crate::HistoryLine,
    ) -> Result<bool, AdapterError> {
        let Some(media) = line.media.as_deref() else {
            return Ok(true);
        };
        let voice = heap.sequence_len(self.voices)? as usize;
        if let Some(path) = media.voices.get(voice) {
            let value = heap.alloc_string(path)?;
            heap.array_push(self.voices, value)?;
            return Ok(false);
        }
        let note = heap.sequence_len(self.notes)? as usize;
        if let Some(note) = media.notes.get(note) {
            let value = super::super::dialogue::history_media::project_data(heap, note)?;
            heap.array_push(self.notes, value)?;
            return Ok(false);
        }
        Ok(true)
    }
}

impl History {
    pub(super) fn begin_projection(&mut self, heap: &mut Heap) -> Result<(), AdapterError> {
        let empty = heap.alloc_array(&[])?;
        heap.commit_collection(self.value, empty)?;
        self.groups = 0;
        self.first_group = None;
        self.first_line = None;
        Ok(())
    }
    pub(super) fn project_group(
        &mut self,
        heap: &mut Heap,
        group: &crate::HistoryGroup,
        lines: Value,
        locale: Value,
    ) -> Result<(), AdapterError> {
        let (name, text) = if heap.sequence_len(lines)? == 0 {
            let empty = heap.alloc_string("")?;
            (empty, empty)
        } else {
            let first = heap.sequence_get(lines, 0)?;
            (
                heap.host_property(PropertyId {
                    host: first,
                    field: HistoryLineField::SpeakerName as u32,
                })?,
                heap.host_property(PropertyId {
                    host: first,
                    field: HistoryLineField::Text as u32,
                })?,
            )
        };
        let generation = group.interaction_id().generation();
        let id = Value::int(generation as i64);
        let row = self.keys.record(
            heap,
            &[
                ("group_id", id),
                ("interaction_id", id),
                ("locale", locale),
                ("lines", lines),
                ("speaker_name", name),
                ("text", text),
            ],
            &[],
        )?;
        heap.array_push(self.value, row)?;
        if self.groups == 0 {
            self.first_group = Some(generation);
            self.first_line = group.lines().first().map(|line| line.id().index());
        }
        self.groups += 1;
        Ok(())
    }
    pub(super) fn update_dialogue(
        &mut self,
        heap: &mut Heap,
        session: &Session,
        dialogue: &crate::DialogueInteraction,
        active: Value,
    ) -> Result<(), AdapterError> {
        let Some(index) = session
            .view()
            .history
            .find_interaction(dialogue.id().generation())
        else {
            return Ok(());
        };
        let group = &session.view().history[index];
        let projected = heap.sequence_get(self.value, index as u32)?;
        let lines = heap.host_property(PropertyId {
            host: projected,
            field: HistoryGroupField::Lines as u32,
        })?;
        for (index, line) in group.lines().iter().enumerate() {
            let row = heap.sequence_get(lines, index as u32)?;
            let display = &dialogue.lines()[line.id().index()];
            let text = if display.content() == line.content() {
                heap.host_property(PropertyId {
                    host: heap.sequence_get(active, line.id().index() as u32)?,
                    field: LineField::Text as u32,
                })?
            } else {
                let previous = heap.host_property(PropertyId {
                    host: row,
                    field: HistoryLineField::Text as u32,
                })?;
                let content = line.content().styled();
                if super::super::rich_text::matches(heap, previous, content)? {
                    previous
                } else {
                    super::super::rich_text::alloc(heap, content)?
                }
            };
            publish(heap, row, HistoryLineField::Text as u32, text)?;
            if index == 0 {
                publish(heap, projected, HistoryGroupField::Text as u32, text)?;
            }
        }
        Ok(())
    }

    pub fn new(heap: &mut Heap) -> Result<Self, AdapterError> {
        Ok(Self {
            value: array(heap)?,
            groups: 0,
            first_group: None,
            first_line: None,
            keys: Default::default(),
            empty_media: None,
        })
    }

    fn empty_media(&mut self, heap: &mut Heap) -> Result<Value, AdapterError> {
        if let Some(value) = self
            .empty_media
            .and_then(|handle| heap.import_handle(handle).ok())
        {
            return Ok(value);
        }
        let value = array(heap)?;
        self.empty_media = Some(heap.handle(value)?);
        Ok(value)
    }

    pub(super) fn sync_line_media(
        &mut self,
        heap: &mut Heap,
        history: &crate::reading::HistoryLog,
        generation: u64,
    ) -> Result<(), AdapterError> {
        let Some(index) = history.find_interaction(generation) else {
            return Ok(());
        };
        let group = &history[index];
        let Some(media) = group.lines().last().and_then(|line| line.media.as_deref()) else {
            return Ok(());
        };
        let group_row = heap.sequence_get(self.value, index as u32)?;
        let lines = heap.host_property(PropertyId {
            host: group_row,
            field: HistoryGroupField::Lines as u32,
        })?;
        let row = heap.sequence_get(lines, group.lines().len() as u32 - 1)?;
        let voices = extend_media(
            heap,
            row,
            HistoryLineField::Voices,
            media.voices.len(),
            |heap, i| Ok(heap.alloc_string(&media.voices[i])?),
        )?;
        if !media.voices.is_empty() {
            let first = heap.sequence_get(voices, 0)?;
            publish(heap, row, HistoryLineField::Voice as u32, first)?;
        }
        extend_media(
            heap,
            row,
            HistoryLineField::Notes,
            media.notes.len(),
            |heap, i| super::super::dialogue::history_media::project_data(heap, &media.notes[i]),
        )?;
        Ok(())
    }

    fn project_line(
        &mut self,
        heap: &mut Heap,
        line: &crate::HistoryLine,
        active: Option<(&DialogueInteraction, Value)>,
    ) -> Result<Value, AdapterError> {
        let fields = if let Some((display, rows)) = active {
            let row = heap.sequence_get(rows, line.id().index() as u32)?;
            let mut fields = LineValues::from_row(heap, row)?;
            if display.lines()[line.id().index()].content() != line.content() {
                fields.text = super::super::rich_text::alloc(heap, line.content().styled())?;
            }
            fields
        } else {
            LineValues {
                id: heap.alloc_string(&line_id(line.id()))?,
                speaker_name: heap.alloc_string(line.speaker_name())?,
                text: super::super::rich_text::alloc(heap, line.content().styled())?,
                speaker_id: line
                    .speaker_id()
                    .map_or(Ok(Value::NULL), |name| heap.alloc_string(name))?,
                content_id: heap.alloc_string(line.content().id())?,
            }
        };
        let media = self.prepare_line_media(heap, line)?;
        while !media.step(heap, line)? {}
        self.line_record(heap, fields, &media)
    }

    pub(super) fn prepare_line_media(
        &mut self,
        heap: &mut Heap,
        line: &crate::HistoryLine,
    ) -> Result<LineMedia, AdapterError> {
        let voices = if line.voices().is_empty() {
            self.empty_media(heap)?
        } else {
            array(heap)?
        };
        let portrait =
            super::super::dialogue::history_media::portrait(heap, line.media.as_deref())?;
        let notes = if line
            .media
            .as_ref()
            .is_some_and(|media| !media.notes.is_empty())
        {
            array(heap)?
        } else {
            self.empty_media(heap)?
        };
        Ok(LineMedia {
            voices,
            portrait,
            notes,
        })
    }

    pub(super) fn line_record(
        &mut self,
        heap: &mut Heap,
        fields: LineValues,
        media: &LineMedia,
    ) -> Result<Value, AdapterError> {
        let voice = if heap.sequence_len(media.voices)? == 0 {
            Value::NULL
        } else {
            heap.sequence_get(media.voices, 0)?
        };
        self.keys.record(
            heap,
            &[
                ("id", fields.id),
                ("speaker_id", fields.speaker_id),
                ("speaker_name", fields.speaker_name),
                ("content_id", fields.content_id),
                ("text", fields.text),
                ("voice", voice),
                ("voices", media.voices),
                ("portrait", media.portrait),
                ("notes", media.notes),
            ],
            &[],
        )
    }

    pub fn sync(
        &mut self,
        heap: &mut Heap,
        session: &Session,
        current: Option<(&DialogueInteraction, Value)>,
        roots: Value,
    ) -> Result<(), AdapterError> {
        let first_group = session
            .view()
            .history
            .first()
            .map(|g| g.interaction_id().generation());
        // Retain existing projected groups by their stable generation. Hosts
        // can trim and append before synchronization, including equal lengths.
        if self.groups != 0 && self.first_group != first_group {
            let mut removed = 0;
            while removed < self.groups {
                let row = heap.sequence_get(self.value, removed as u32)?;
                let id = heap
                    .host_property(PropertyId {
                        host: row,
                        field: HistoryGroupField::Id as u32,
                    })?
                    .as_int()
                    .unwrap() as u64;
                if Some(id) == first_group {
                    break;
                }
                removed += 1;
            }
            retain_tail(heap, self.value, removed as u32, roots)?;
            self.groups -= removed;
        }
        let group_changed = self.first_group != first_group;
        self.first_group = first_group;
        let first_line = session
            .view()
            .history
            .first()
            .and_then(|group| group.lines().first())
            .map(|line| line.id().index());
        if self.groups != 0 {
            let group = &session.view().history[0];
            let row = heap.sequence_get(self.value, 0)?;
            let lines = heap.host_property(PropertyId {
                host: row,
                field: HistoryGroupField::Lines as u32,
            })?;
            if group_changed || self.first_line != first_line {
                let previous = heap.sequence_len(lines)?;
                let expected = group.lines().first().map(|line| line_id(line.id()));
                let mut removed = 0;
                while removed < previous {
                    let line = heap.sequence_get(lines, removed)?;
                    let id = heap.host_property(PropertyId {
                        host: line,
                        field: HistoryLineField::Id as u32,
                    })?;
                    if let Some(expected) = &expected
                        && text::matches_string(heap, id, expected)?
                    {
                        break;
                    }
                    removed += 1;
                }
                retain_tail(heap, lines, removed, roots)?;
            }
            let previous = heap.sequence_len(lines)? as usize;
            let active = current.filter(|(dialogue, _)| dialogue.id() == group.interaction_id());
            for line in &group.lines()[previous..] {
                let value = self.project_line(heap, line, active)?;
                heap.array_push(lines, value)?;
            }
            if (group_changed || self.first_line != first_line) && heap.sequence_len(lines)? != 0 {
                let first = heap.sequence_get(lines, 0)?;
                for (group_field, line_field) in [
                    (
                        HistoryGroupField::SpeakerName,
                        HistoryLineField::SpeakerName,
                    ),
                    (HistoryGroupField::Text, HistoryLineField::Text),
                ] {
                    let value = heap.host_property(PropertyId {
                        host: first,
                        field: line_field as u32,
                    })?;
                    publish(heap, row, group_field as u32, value)?;
                }
            }
        }
        self.first_line = first_line;
        let history = session.view().history;
        for index in self.groups..history.len() {
            let group = &history[index];
            let lines = array(heap)?;
            let active = current.filter(|(dialogue, _)| dialogue.id() == group.interaction_id());
            for line in group.lines() {
                let row = self.project_line(heap, line, active)?;
                heap.array_push(lines, row)?;
            }
            let locale = heap.alloc_string(group.page_locale())?;
            self.project_group(heap, group, lines, locale)?;
        }
        Ok(())
    }
}

fn extend_media(
    heap: &mut Heap,
    row: Value,
    field: HistoryLineField,
    new_count: usize,
    mut item: impl FnMut(&mut Heap, usize) -> Result<Value, AdapterError>,
) -> Result<Value, AdapterError> {
    let field = field as u32;
    let mut values = heap.host_property(PropertyId { host: row, field })?;
    let count = heap.sequence_len(values)? as usize;
    if count >= new_count {
        return Ok(values);
    }
    if count == 0 {
        values = array(heap)?;
    }
    for index in count..new_count {
        let value = item(heap, index)?;
        heap.array_push(values, value)?;
    }
    publish(heap, row, field, values)?;
    Ok(values)
}
