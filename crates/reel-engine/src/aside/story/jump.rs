//! One temporary foreground borrows the running VM and its mounted devices.
use super::*;
use std::mem::swap;

pub(super) struct Jump {
    pub(super) save: StorySave,
    parked: Foreground,
    ready: bool,
    pub(super) rollback: bool,
}

struct Foreground {
    chapter: Option<Chapter>,
    scheduler: scheduler::Scheduler,
    stage: stage::StageBinding,
    narratives: narrative::Contexts,
    scopes: scopes::Scopes,
    results: results::Results,
    activities: activity::Activities,
    particles: particles::Particles,
    transitions: transitions::Transitions,
    media: media::Media,
    owner: RootOwner,
    track_history: bool,
    reading: crate::reading::ReadingData,
    contexts: Vec<crate::reading::ParkedReading>,
    reading_id: crate::reading::ReadingId,
    pointer: Option<RootToken>,
    hints: Option<RootToken>,
    language: Option<RootToken>,
}

impl Foreground {
    fn exchange(&mut self, host: &mut SessionVm, session: &mut Session) {
        swap(&mut self.chapter, &mut host.story.active);
        swap(&mut self.scheduler, &mut host.scheduler);
        swap(&mut self.stage, &mut host.stage);
        swap(&mut self.narratives, &mut host.narratives);
        swap(&mut self.scopes, &mut host.scopes);
        swap(&mut self.results, &mut host.results);
        swap(&mut self.activities, &mut host.activities);
        swap(&mut self.particles, &mut host.particles);
        swap(&mut self.transitions, &mut host.transitions);
        host.media.exchange(&mut self.media);
        swap(&mut self.owner, &mut host.root_owner);
        swap(&mut self.track_history, &mut host.story.track_history);
        swap(&mut self.reading, &mut session.reading_data);
        swap(&mut self.contexts, &mut session.parked_readings);
        swap(&mut self.reading_id, &mut session.reading_id);
        swap(&mut self.pointer, &mut host.window.pointer_revision);
        swap(&mut self.hints, &mut host.window.input_hints.root);
        swap(&mut self.language, &mut host.translations.revision);
    }

    fn discard(mut self, host: &mut SessionVm, session: &mut Session) -> Result<()> {
        self.scheduler.retire(&mut host.vm, session)?;
        let heap = host.vm.heap_mut();
        self.activities.revoke(heap)?;
        self.stage.retire_nodes(heap)?;
        heap.release_owner_step(self.owner, &mut 0, u32::MAX);
        if self.owner.0 != host.owner.owner_id().0 {
            session.revoke_owner(OwnerHandle {
                identity: host.owner.identity,
                id: crate::OwnerId(self.owner.0),
            })?;
        }
        Ok(())
    }
}

impl SessionVm {
    /// Whether normal advancement and input should remain parked for a jump.
    pub fn jumping(&self) -> bool {
        self.story.jump_in_progress()
    }

    /// Whether the chapter has reached the pending input and can prepare its target frame.
    pub fn jump_ready(&self) -> bool {
        self.story.jump.as_ref().is_some_and(|j| j.ready)
    }

    /// Park the current foreground and start replay in the same VM. Version
    /// checks precede allocation, and live tasks retain their original waits.
    pub fn begin_jump(&mut self, session: &mut Session, mut save: StorySave) -> Result<()> {
        self.live(session)?;
        let old = self.story.active.as_ref().ok_or(MISMATCH)?;
        if self.jumping()
            || old.recording.is_some()
            || old.play.game_id != save.game_id
            || old.play.story_ver != save.story_ver
            || old.play.chapter_id != save.chapter_id
            || save.format_ver != 2
        {
            return Err(MISMATCH);
        }
        let stage = self.stage.fresh(self.vm.heap())?;
        let owner = session.create_owner()?;
        let root_owner = RootOwner(owner.owner_id().0);
        let (mut chapter, task) =
            match self.start_chapter(old.play.clone(), save.entry_state.clone(), root_owner) {
                Ok(pair) => pair,
                Err(error) => {
                    session.revoke_owner(owner)?;
                    return Err(error);
                }
            };
        chapter.events = std::mem::take(&mut save.events);
        let mut draft = Foreground {
            track_history: self.story.track_history,
            chapter: Some(chapter),
            stage,
            owner: root_owner,
            scheduler: Default::default(),
            narratives: Default::default(),
            scopes: Default::default(),
            results: Default::default(),
            activities: Default::default(),
            particles: Default::default(),
            transitions: Default::default(),
            media: Default::default(),
            reading: Default::default(),
            contexts: vec![],
            reading_id: session.reading_id,
            pointer: None,
            hints: None,
            language: None,
        };
        draft.scheduler.set_main(Some(task));
        draft.exchange(self, session);
        self.story.jump = Some(Box::new(Jump {
            save,
            parked: draft,
            ready: false,
            rollback: false,
        }));
        let save = &self.story.jump.as_ref().unwrap().save;
        let imported = save
            .history_prefix
            .iter()
            .take_while(|g| g.interaction_id().generation() < save.chapter_start)
            .try_for_each(|group| session.import_history(group.clone()).map(drop));
        if let Err(err) = imported {
            self.abort_jump(session)?;
            return Err(err.into());
        }
        self.story.active.as_mut().unwrap().chapter_start =
            session.next_interaction.unwrap_or(u64::MAX);
        Ok(())
    }

    /// Advance ordinary script slices until the budget expires or the target is ready.
    pub fn advance_jump(
        &mut self,
        session: &mut Session,
        locale: &str,
        budget: SliceBudget,
        mut now: impl FnMut() -> u64,
    ) -> Result<bool> {
        if !self.jumping() {
            return Err(MISMATCH);
        }
        let result = self.replay(session, locale, budget, &mut now);
        if result.is_err() {
            self.abort_jump(session)?;
        }
        result
    }

    fn replay(
        &mut self,
        session: &mut Session,
        locale: &str,
        budget: SliceBudget,
        now: &mut impl FnMut() -> u64,
    ) -> Result<bool> {
        for _ in 0..4096 {
            if self.jump_ready() {
                break;
            }
            let at_target = !self.completion_pending(session)
                && self
                    .story
                    .active
                    .as_ref()
                    .is_some_and(|c| c.pending.is_some());
            if at_target && self.stage_ready() {
                if self.media.prepared(&mut self.stage, self.vm.heap_mut())? {
                    self.sync_narrative(session)?;
                    self.sync_stage(session)?;
                    self.story.jump.as_mut().unwrap().ready = true;
                }
                break;
            }
            match self.step(session, SessionBudget::RetryMinimum(budget), &mut *now)? {
                SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                    if let NativeDispatch::Published { .. } =
                        self.dispatch(session, ticket, locale, NativeBudget::RetryMinimum(16384))?
                    {
                        self.replay_input(session)?;
                    }
                }
                SessionStep::Progress | SessionStep::Vm(RunOutcome::BudgetYield(_)) => (),
                SessionStep::Vm(RunOutcome::Waiting(_))
                    if at_target || self.completion_pending(session) =>
                {
                    ()
                }
                _ => return Err(MISMATCH),
            }
            if budget.deadline_ns.is_some_and(|end| now() >= end) {
                break;
            }
        }
        Ok(self.jump_ready())
    }

    fn replay_input(&mut self, session: &mut Session) -> Result<()> {
        let c = self.story.active.as_mut().ok_or(MISMATCH)?;
        let Some(site) = c.pending.as_ref() else {
            return Ok(());
        };
        let jump = self.story.jump.as_mut().unwrap();
        let save = &jump.save;
        let event = c.events.get(c.cursor);
        if *site != *event.map(|e| &e.site).unwrap_or(&save.pending_target) {
            return Err(MISMATCH);
        }
        if let Some(data) = event.map(|e| &e.edits).unwrap_or(&save.pending_edits) {
            data.apply(self.vm.heap_mut(), self.root_owner, &c.original, c.state)?;
        }
        if let Some(event) = event {
            self.media.pass_input(&save.positions);
            let outcome = match (&event.outcome_or_err, &mut session.reading_data.active) {
                (Outcome::Advance, Some(Interaction::Dialogue(d))) => {
                    for line in &mut d.lines {
                        line.complete_display();
                    }
                    CompletionOutcome::Advanced
                }
                (Outcome::Selected(key), Some(Interaction::Choice(choice)))
                    if choice.options().iter().any(|o| o.key() == key) =>
                {
                    CompletionOutcome::Selected(key.clone())
                }
                _ => return Err(MISMATCH),
            };
            session.finish_input(outcome, false);
        } else {
            if let Some(Interaction::Dialogue(d)) = &mut session.reading_data.active {
                for (line, count) in d.lines.iter_mut().zip(&save.reading_presentation) {
                    line.revealed_count = (*count).min(line.grapheme_boundaries.len() - 1);
                }
            }
            if jump.rollback {
                let old = jump.parked.chapter.as_ref().unwrap();
                if let Some(offset) = old.events[c.cursor..]
                    .iter()
                    .position(|e| matches!(e.outcome_or_err, Outcome::Selected(_)))
                {
                    let first = session.next_interaction.unwrap_or(u64::MAX);
                    for &(id, index) in old.history.iter().filter(|(_, i)| *i > c.cursor + offset) {
                        let log = &jump.parked.reading.history;
                        if let Some(at) = log.find_interaction(id) {
                            c.history
                                .push_back((session.import_history(log[at].clone())?, index));
                        }
                    }
                    c.future = Some((
                        first..session.next_interaction.unwrap_or(u64::MAX),
                        old.future
                            .as_ref()
                            .and_then(|f| f.1.clone())
                            .or_else(|| old.pending.clone()),
                    ));
                }
            }
            c.trim(session);
            if !jump.rollback {
                self.media.cue(&mut jump.save.positions)?;
            }
        }
        Ok(())
    }

    /// Drop unaccepted work and resume the original scene and tasks.
    pub fn abort_jump(&mut self, session: &mut Session) -> Result<()> {
        let Some(mut jump) = self.story.jump.take() else {
            return Ok(());
        };
        jump.parked.exchange(self, session);
        self.media.discard(&mut jump.parked.media);
        jump.parked.discard(self, session)
    }

    /// Hand off the prepared chapter after the host accepts its frame.
    pub fn commit_jump(&mut self, session: &mut Session) -> Result<()> {
        if !self.jump_ready() {
            return Err(MISMATCH);
        }
        let mut jump = self.story.jump.take().unwrap();
        if let Some(c) = &mut self.story.active
            && c.future.is_some()
        {
            swap(
                &mut c.events,
                &mut jump.parked.chapter.as_mut().unwrap().events,
            );
        }
        self.requests.saves.discard_pending();
        self.requests.captures.discard_pending();
        self.requests.assets.cancel_pending();
        self.window.discard_pending();
        self.media
            .handoff(&mut jump.parked.media, self.vm.heap_mut())?;
        jump.parked.discard(self, session)
    }

    pub(in crate::aside) fn close_chapter(&mut self, session: &mut Session) -> Result<()> {
        self.abort_jump(session)?;
        if let Some(chapter) = self.story.active.take() {
            scheduler::retire_task(&mut self.vm, chapter.play.parent)?;
            self.release_chapter(chapter)?;
        }
        Ok(())
    }
}
