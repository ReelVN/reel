//! Presentation-aware text playback shared by all session hosts.
use super::*;
use reel_engine::DialogueInteraction;
use std::time::Duration;
#[cfg(test)]
mod tests;

#[derive(Default)]
pub(super) struct Playback {
    interaction: Option<InteractionId>,
    dialogue_revision: u64,
    last_ns: Option<u64>,
    reading_revision: u64,
    auto_revision: u64,
    auto_last: Option<u64>,
    remaining: Duration,
}

impl Playback {
    fn tracks(&self, dialogue: &DialogueInteraction, reading_revision: u64) -> bool {
        self.interaction == Some(dialogue.id())
            && self.dialogue_revision == dialogue.revision()
            && self.reading_revision == reading_revision
    }
}

pub(super) fn dialogue_complete(session: &Session) -> bool {
    matches!(session.view().interaction, Some(InteractionView::Dialogue(d)) if d.lines().iter().all(|line| line.playback_complete()))
}

pub(super) fn dialogue_revision(session: &Session) -> u64 {
    match session.view().interaction {
        Some(InteractionView::Dialogue(d)) => d.revision(),
        _ => 0,
    }
}

enum DialogueAction {
    Reveal,
    FinishReveal,
    Advance,
    AutoAdvance,
}

impl SessionUi {
    /// A newly published waiting line can start complete during fast-forward.
    /// Its first accepted frame is still what permits the next story step.
    pub(crate) fn reveal_published_skip(
        &mut self,
        interaction: InteractionId,
    ) -> Result<(), Error> {
        if let Some((dialogue, DialogueAction::FinishReveal)) = self.ready_dialogue()
            && dialogue.id() == interaction
            && dialogue.awaiting_advance()
        {
            self.finish_skip_reveal(interaction)?;
        }
        Ok(())
    }

    fn finish_skip_reveal(&mut self, id: InteractionId) -> Result<bool, Error> {
        let changed =
            self.session
                .advance_reveal(self.session.root_owner(), id, Duration::ZERO, 0.)?;
        self.pause_dialogue();
        Ok(changed)
    }

    // A skippable reveal can finish before presentation. Advancing the story
    // always requires a receipt for the completed dialogue.
    fn dialogue_action(&self) -> Option<(&DialogueInteraction, DialogueAction)> {
        let Some(InteractionView::Dialogue(dialogue)) = self.session.view().interaction else {
            return None;
        };
        let reading = self.session.reading();
        if !self.reading_focused || self.reading_modal || reading.paused() || self.gesture_active()
        {
            return None;
        }
        let accepted = self
            .binding
            .borrow()
            .accepted
            .filter(|stamp| stamp.interaction == Some(dialogue.id()));
        let skip_reveal = reading.skipping() && dialogue.reveal_skippable();
        if accepted.is_none() && !skip_reveal {
            return None;
        }
        let lines = dialogue.lines();
        let action = if lines.iter().any(|line| !line.playback_complete()) {
            if skip_reveal {
                DialogueAction::FinishReveal
            } else {
                DialogueAction::Reveal
            }
        } else if !dialogue.awaiting_advance()
            || !accepted.is_some_and(|stamp| stamp.dialogue_complete)
        {
            return None;
        } else if reading.skipping()
            || (!lines.is_empty()
                && lines
                    .iter()
                    .all(|line| line.content().styled().continue_after()))
        {
            DialogueAction::Advance
        } else if reading.automatic() && reading.auto_ready() {
            DialogueAction::AutoAdvance
        } else {
            return None;
        };
        Some((dialogue, action))
    }

    // Pending images block playback. The presentation gate still needs to see
    // an unfinished fast-forward reveal while its images are loading.
    fn ready_dialogue(&self) -> Option<(&DialogueInteraction, DialogueAction)> {
        if self.images_pending() {
            return None;
        }
        self.dialogue_action()
    }

    pub(crate) fn skip_reveal_pending(&self) -> bool {
        self.session.reading().skipping()
            && matches!(
                self.dialogue_action(),
                Some((_, DialogueAction::FinishReveal))
            )
    }

    /// Whether the reading clock can make progress in the current presentation.
    pub fn dialogue_needs_time(&self) -> bool {
        self.ready_dialogue().is_some()
    }

    pub fn pause_dialogue(&mut self) {
        self.playback.last_ns = None;
        self.playback.auto_last = None;
        self.playback.remaining = self.session.reading().delay();
    }

    /// Preserve elapsed reveal time and restart automatic advance after suspension.
    pub(crate) fn suspend_dialogue(&mut self, now_ns: u64, speed: f64) -> Result<(), Error> {
        if !dialogue_complete(&self.session) {
            self.advance_dialogue(now_ns, speed)?;
        }
        self.pause_dialogue();
        Ok(())
    }

    pub(super) fn wait_for_image_presentation(&mut self) {
        self.pause_dialogue();
        // A receipt recorded before this resource wait cannot resume reading.
        self.stamp.advance_revision = self.stamp.advance_revision.wrapping_add(1);
        self.binding.borrow_mut().accepted = None;
    }

    /// Supply monotonic logical nanoseconds and finite nonnegative graphemes/sec.
    /// Zero reveals skippable groups immediately; protected groups retain authored
    /// speeds and pauses. Auto advances only after a fully presented group.
    /// Returns whether the interaction or its projection changed.
    pub fn advance_dialogue(&mut self, now_ns: u64, speed: f64) -> Result<bool, Error> {
        if !speed.is_finite() || speed < 0. {
            return Err("text speed must be finite and nonnegative".into());
        }
        let Some((dialogue, action)) = self.ready_dialogue() else {
            self.pause_dialogue();
            return Ok(false);
        };
        let id = dialogue.id();
        let reading_revision = self.session.reading().revision();
        let auto_revision = self.session.reading().auto_revision();
        if !self.playback.tracks(dialogue, reading_revision) {
            let revision = dialogue.revision();
            self.pause_dialogue();
            self.playback.interaction = Some(id);
            self.playback.dialogue_revision = revision;
            self.playback.reading_revision = reading_revision;
        } else if self.playback.auto_revision != auto_revision {
            self.playback.auto_last = None;
            self.playback.remaining = self.session.reading().delay();
        }
        self.playback.auto_revision = auto_revision;
        match action {
            DialogueAction::FinishReveal => return self.finish_skip_reveal(id),
            DialogueAction::Reveal => {
                let last = self.playback.last_ns.replace(now_ns).unwrap_or(now_ns);
                return self
                    .session
                    .advance_reveal(
                        self.session.root_owner(),
                        id,
                        Duration::from_nanos(now_ns.saturating_sub(last)),
                        speed,
                    )
                    .map_err(Into::into);
            }
            DialogueAction::AutoAdvance => {
                let last = self.playback.auto_last.replace(now_ns).unwrap_or(now_ns);
                self.playback.remaining = self
                    .playback
                    .remaining
                    .saturating_sub(Duration::from_nanos(now_ns.saturating_sub(last)));
                if !self.playback.remaining.is_zero() {
                    return Ok(false);
                }
            }
            DialogueAction::Advance => {}
        }
        self.session
            .handle_playback_input(self.session.root_owner(), InputAction::Advance(id))?;
        self.pause_dialogue();
        Ok(true)
    }

    pub(crate) fn dialogue_interval(&self, speed: f64) -> Option<Duration> {
        let (dialogue, action) = self.ready_dialogue()?;
        // A newly accepted reveal or automatic advance needs a first sample
        // before we can schedule its next grapheme or delay.
        if !self
            .playback
            .tracks(dialogue, self.session.reading().revision())
        {
            return Some(Duration::ZERO);
        }
        match action {
            DialogueAction::Reveal if self.playback.last_ns.is_some() => dialogue
                .lines()
                .iter()
                .map(|line| line.playback_interval(speed, dialogue.reveal_skippable()))
                .min(),
            DialogueAction::AutoAdvance
                if self.playback.auto_last.is_some()
                    && self.playback.auto_revision == self.session.reading().auto_revision() =>
            {
                Some(self.playback.remaining)
            }
            _ => Some(Duration::ZERO),
        }
    }
}
