//! Incremental authored dialogue shares the existing interaction and history.
use crate::*;
use reel_core::text::Text;

fn joined(prefix: &Text, suffix: &Text) -> Result<Text, SessionError> {
    prefix
        .concat(suffix)
        .map_err(|_| SessionError::AllocationFailed)
}

pub(crate) fn boundaries(text: &str, previous: &[usize]) -> Result<Vec<usize>, SessionError> {
    // Only the former terminal grapheme can absorb newly appended code points.
    // The cursor still sees the full body for Unicode pre-context (RI, ZWJ, Indic).
    let keep = previous.len().saturating_sub(1);
    let prefix = &previous[..keep];
    let start = prefix.last().copied().unwrap_or(0);
    let tail = &text[start..];
    // ASCII has one boundary per byte except for CRLF. Include the old
    // terminal grapheme so a CR and LF in separate fragments still join.
    let simple = tail.is_ascii() && !tail.contains('\r');
    let estimate = if simple {
        tail.len()
    } else {
        // Bound speculative space for long combining sequences.
        tail[..tail.floor_char_boundary(1024)].chars().count()
    };
    let mut output = reserved_vec(keep.max(1) + estimate)?;
    if prefix.is_empty() {
        output.push(0);
    } else {
        output.extend_from_slice(prefix);
    }
    if simple {
        output.extend(start + 1..=text.len());
        return Ok(output);
    }
    let mut cursor = unicode_segmentation::GraphemeCursor::new(start, text.len(), true);
    while let Some(end) = cursor.next_boundary(text, 0).expect("complete UTF-8 body") {
        output
            .try_reserve(1)
            .map_err(|_| SessionError::AllocationFailed)?;
        output.push(end);
    }
    Ok(output)
}

impl Reading {
    /// Submit one ADV group and append its recent history in the same transaction.
    /// The locale and displayed text remain fixed for this interaction.
    pub fn begin_say(
        &mut self,
        owner: OwnerHandle,
        lines: &[DialogueLineInput<'_>],
        page_locale: &str,
        reveal_skippable: bool,
    ) -> Result<InteractionId, SessionError> {
        let prepared = self.prepare_say(owner, lines, page_locale, reveal_skippable)?;
        Ok(prepared.commit(self))
    }

    pub(crate) fn clear_dialogue_advance_request(&mut self) {
        if let Some(Interaction::Dialogue(dialogue)) = &mut self.fg.reading_data.active {
            for line in &mut dialogue.lines {
                line.advance_requested = false;
            }
        }
    }

    pub fn begin_open_say(
        &mut self,
        owner: OwnerHandle,
        lines: &[DialogueLineInput<'_>],
        locale: &str,
        reveal_skippable: bool,
    ) -> Result<InteractionId, SessionError> {
        let prepared = self.prepare_open_say(owner, lines, locale, reveal_skippable)?;
        Ok(prepared.commit(self))
    }

    pub(crate) fn prepare_open_say(
        &mut self,
        owner: OwnerHandle,
        lines: &[DialogueLineInput<'_>],
        locale: &str,
        reveal_skippable: bool,
    ) -> Result<PreparedInteraction, SessionError> {
        let mut pending = reserved_vec(lines.len())?;
        for line in lines {
            pending.push(copy_text(line.content_id)?);
        }
        let mut prepared = self.prepare_say(owner, lines, locale, reveal_skippable)?;
        let Interaction::Dialogue(dialogue) = &mut prepared.interaction else {
            unreachable!()
        };
        dialogue.open = true;
        dialogue.awaiting_advance = false;
        dialogue.pending_read_ids = pending;
        Ok(prepared)
    }

    pub(crate) fn open_dialogue(
        &self,
        id: InteractionId,
    ) -> Result<&DialogueInteraction, SessionError> {
        self.ensure_running()?;
        match &self.fg.reading_data.active {
            Some(Interaction::Dialogue(d)) if d.id == id && d.open && !d.awaiting_advance => Ok(d),
            _ => Err(SessionError::InvalidDialogueHandle),
        }
    }

    pub fn wait_dialogue(
        &mut self,
        owner: OwnerHandle,
        id: InteractionId,
    ) -> Result<(), SessionError> {
        if owner != self.root_owner() || !self.is_owner_live(owner) {
            return Err(SessionError::MainOwnerRequired);
        }
        self.open_dialogue(id)?;
        if self.fg.reading_data.completion.is_some() {
            return Err(SessionError::CompletionPending);
        }
        let Some(Interaction::Dialogue(d)) = &mut self.fg.reading_data.active else {
            unreachable!()
        };
        d.awaiting_advance = true;
        d.revision = d.revision.wrapping_add(1);
        Ok(())
    }

    pub fn append_dialogue(
        &mut self,
        owner: OwnerHandle,
        id: InteractionId,
        suffix: &Text,
        content_id: &str,
        history: HistoryInput<'_>,
    ) -> Result<(), SessionError> {
        if owner != self.root_owner() || !self.is_owner_live(owner) {
            return Err(SessionError::MainOwnerRequired);
        }
        let dialogue = self.open_dialogue(id)?;
        if dialogue.lines.len() != 1 {
            return Err(SessionError::SingleDialogueLineRequired);
        }
        if content_id.is_empty() {
            return Err(SessionError::EmptyContentId);
        }
        let line = &dialogue.lines[0];
        let joined = joined(line.content.styled(), suffix)?;
        let boundaries = boundaries(&joined, &line.grapheme_boundaries)?;
        // Appended combining marks may extend the last visible grapheme. Keep that
        // whole grapheme visible rather than hiding its already displayed base.
        let revealed = boundaries.partition_point(|&b| b < line.reveal().visible_bytes.end);
        let history_index = self.fg.reading_data.history.find_interaction(id.generation);
        let history_text = if let Some(index) = history_index {
            if let Some(previous) = self.fg.reading_data.history[index].lines.first() {
                match history {
                    HistoryInput::Omit => None,
                    HistoryInput::Display if previous.content.styled() == line.content.styled() => {
                        Some(joined.clone())
                    }
                    HistoryInput::Display => Some(self::joined(previous.content.styled(), suffix)?),
                    HistoryInput::Text(text) => {
                        let text = match text {
                            TextInput::Plain(s) => Text::from(s),
                            TextInput::Styled(t) => t.clone(),
                        };
                        Some(self::joined(previous.content.styled(), &text)?)
                    }
                }
            } else {
                None
            }
        } else {
            None
        };
        let pending_id = copy_text(content_id)?;
        let read = self.read_progress.contains(content_id);
        let pending_count = dialogue.pending_read_ids.len();
        self.read_progress
            .ids
            .try_reserve(
                pending_count
                    .checked_add(1)
                    .ok_or(SessionError::AllocationFailed)?,
            )
            .map_err(|_| SessionError::AllocationFailed)?;
        let Some(Interaction::Dialogue(d)) = &mut self.fg.reading_data.active else {
            unreachable!()
        };
        d.pending_read_ids
            .try_reserve(1)
            .map_err(|_| SessionError::AllocationFailed)?;
        // All fallible preparation is complete before replacing any visible data.
        d.pending_read_ids.push(pending_id);
        let line = &mut d.lines[0];
        line.previously_read = if pending_count == 0 {
            read
        } else {
            line.previously_read && read
        };
        d.previously_read = line.previously_read;
        line.content.fallback = joined;
        line.grapheme_boundaries = boundaries.into();
        line.revealed_count = revealed;
        line.advance_requested = false;
        d.revision = d.revision.wrapping_add(1);
        if let (Some(index), Some(text)) = (history_index, history_text) {
            self.fg.reading_data.history.edit(index, |group| {
                group.lines[0].content.fallback = text;
            });
        }
        d.text_revision = d.text_revision.wrapping_add(1);
        self.fg.reading_data
            .history
            .enforce_limits(self.history_limits);
        self.check_skip_boundary();
        Ok(())
    }
}
