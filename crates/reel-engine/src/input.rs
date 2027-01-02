//! Reading input sequencing and interaction completion.
use super::{
    ChoiceOption, CompletionOutcome, InputAction, InputEvent, InputOutcome, InputRejection,
    InputSequence, Interaction, InteractionId, OwnerHandle, Reading, SessionStatus,
};

impl Reading {
    /// Process each live same-session sequence at most once, even if its action is
    /// stale or invalid. Foreign/dead sources do not change the high-water mark.
    pub fn handle_input(&mut self, event: InputEvent) -> Result<InputOutcome, InputRejection> {
        self.validate_input_source(event.source_owner)?;
        self.apply_sequenced_input(event.sequence, event.action, true)
    }

    /// Dispatch one new local action, assigning its sequence from this Reading's
    /// shared watermark under the same exclusive borrow as processing the event.
    /// This follows every prior live-source event, including stale/invalid actions
    /// submitted through `handle_input`; UI attachment or replacement never resets
    /// the sequence. Exhaustion rejects explicitly without wrapping or mutation.
    ///
    /// Use `handle_input` for events that already carry a sequence, retaining that
    /// original sequence on replay. Replaying through this entry would create a
    /// new event instead of checking whether the original was already consumed.
    pub fn handle_local_input(
        &mut self,
        source_owner: OwnerHandle,
        action: InputAction,
    ) -> Result<InputOutcome, InputRejection> {
        let sequence = self.local_sequence(source_owner)?;
        self.apply_sequenced_input(sequence, action, true)
    }

    /// Dispatch playback-driven input without recording a manual advance request.
    pub fn handle_playback_input(
        &mut self,
        source_owner: OwnerHandle,
        action: InputAction,
    ) -> Result<InputOutcome, InputRejection> {
        let sequence = self.local_sequence(source_owner)?;
        self.apply_sequenced_input(sequence, action, false)
    }

    /// The projection has checked the opaque row identity. Reading admission
    /// still owns the source, sequence, pause and interaction checks.
    pub(crate) fn select_projected_choice(
        &mut self,
        source_owner: OwnerHandle,
        interaction: InteractionId,
        index: usize,
    ) -> Result<InputOutcome, InputRejection> {
        let sequence = self.local_sequence(source_owner)?;
        self.select_choice(sequence, interaction, |options| options.get_mut(index))
    }

    fn local_sequence(&self, source_owner: OwnerHandle) -> Result<InputSequence, InputRejection> {
        self.validate_input_source(source_owner)?;
        self.last_input_sequence
            .map_or(0, |last| last.0)
            .checked_add(1)
            .map(InputSequence)
            .ok_or(InputRejection::SequenceExhausted)
    }

    fn validate_input_source(&self, source_owner: OwnerHandle) -> Result<(), InputRejection> {
        if self.status != SessionStatus::Running {
            return Err(InputRejection::SessionNotRunning);
        }
        if source_owner.identity != self.identity {
            return Err(InputRejection::ForeignOwner);
        }
        if !self.is_owner_live(source_owner) {
            return Err(InputRejection::OwnerNotLive);
        }
        Ok(())
    }

    fn admit_input(
        &mut self,
        sequence: InputSequence,
        target: InteractionId,
    ) -> Result<&mut Interaction, InputRejection> {
        if self
            .last_input_sequence
            .is_some_and(|last| sequence <= last)
        {
            return Err(InputRejection::DuplicateOrOutOfOrder);
        }
        self.last_input_sequence = Some(sequence);
        if self.fg.reading_data.control.paused() {
            return Err(InputRejection::ReadingPaused);
        }
        let active = self
            .fg.reading_data
            .active
            .as_mut()
            .ok_or(InputRejection::NoActiveInteraction)?;
        if target != active.id() {
            return Err(InputRejection::StaleInteraction);
        }
        Ok(active)
    }

    fn select_choice(
        &mut self,
        sequence: InputSequence,
        interaction: InteractionId,
        resolve: impl FnOnce(&mut [ChoiceOption]) -> Option<&mut ChoiceOption>,
    ) -> Result<InputOutcome, InputRejection> {
        let Interaction::Choice(choice) = self.admit_input(sequence, interaction)? else {
            return Err(InputRejection::WrongInteractionKind);
        };
        let selected = resolve(&mut choice.options).ok_or(InputRejection::UnknownChoice)?;
        // Move the reserved key; no terminal allocation or duplicate copy.
        let key = std::mem::take(&mut selected.id.key);
        self.complete(CompletionOutcome::Selected(key));
        Ok(InputOutcome::Completed)
    }

    fn apply_sequenced_input(
        &mut self,
        sequence: InputSequence,
        action: InputAction,
        manual: bool,
    ) -> Result<InputOutcome, InputRejection> {
        let target = match action {
            InputAction::Advance(id) => id,
            InputAction::Select(id) => {
                return self.select_choice(sequence, id.interaction_id, |options| {
                    options.iter_mut().find(|option| option.id == id)
                });
            }
        };
        let Interaction::Dialogue(dialogue) = self.admit_input(sequence, target)? else {
            return Err(InputRejection::WrongInteractionKind);
        };
        if !dialogue.reveal_skippable && dialogue.lines.iter().any(|line| !line.playback_complete())
        {
            return Ok(InputOutcome::Pending);
        }
        let mut revealed = false;
        for line in &mut dialogue.lines {
            if manual {
                line.advance_requested = true;
            }
            let total_count = line.grapheme_boundaries.len() - 1;
            if !line.playback_complete() {
                line.revealed_count = total_count;
                line.skip_timing();
                revealed = true;
            }
        }
        if revealed {
            return Ok(InputOutcome::Revealed);
        }
        if !dialogue.awaiting_advance {
            return Ok(InputOutcome::Pending);
        }
        self.complete(CompletionOutcome::Advanced);
        Ok(InputOutcome::Completed)
    }
}
