//! One temporary foreground borrows the running VM and its mounted devices.
use super::*;
use std::mem::swap;

pub(super) struct Jump {
    pub(super) save: StorySave,
    parked: ParkedForeground,
    ready: bool,
    pub(super) rollback: bool,
    pub(super) text_speed: f64,
}

struct ParkedForeground {
    session: foreground::Foreground,
    reading: crate::ReadingForeground,
}

impl ParkedForeground {
    fn exchange(&mut self, host: &mut Session) {
        swap(&mut self.session, &mut host.fg);
        host.fg.stage.invalidate_mounted_fields();
        host.reading.swap_foreground(&mut self.reading);
    }

    fn discard(mut self, host: &mut Session) -> Result<()> {
        self.session
            .scheduler
            .retire(&mut host.vm, &mut host.reading)?;
        let heap = host.vm.heap_mut();
        self.session.activities.revoke(heap)?;
        self.session.stage.retire_nodes(heap)?;
        heap.release_owner_step(self.session.root_owner, &mut 0, u32::MAX);
        heap.request_collection();
        if self.session.root_owner.0 != host.owner.owner_id().0 {
            host.reading.revoke_owner(OwnerHandle {
                identity: host.owner.identity,
                id: crate::OwnerId(self.session.root_owner.0),
            })?;
        }
        Ok(())
    }
}

impl Session {
    /// Whether normal advancement and input should remain parked for a jump.
    pub fn jumping(&self) -> bool {
        self.story.jump_in_progress()
    }

    /// Whether the chapter has reached the pending input and can prepare its target frame.
    pub fn jump_ready(&self) -> bool {
        self.story.jump.as_ref().is_some_and(|j| j.ready)
    }

    /// Whether the pending draft has queued or in-flight storage reads.
    pub fn jump_needs_storage(&self) -> bool {
        self.jumping() && self.fg.saves.active()
    }

    /// Park the current foreground and start replay in the same VM. Version
    /// checks precede allocation, and live tasks retain their original waits.
    pub fn begin_jump(&mut self, devices: &mut MediaOutput, mut save: StorySave) -> Result<()> {
        self.live()?;
        if self.jumping() {
            return Err(AdapterError::Input("a story jump is already in progress"));
        }
        if save.format_ver != STORY_FORMAT {
            return Err(AdapterError::Input("unsupported story save format"));
        }
        let (parent, context, game_id, story_ver) = if let Some(chapter) = &self.fg.story.active {
            if chapter.setup_task.is_some() {
                return Err(AdapterError::Input("cannot load during chapter setup"));
            }
            if chapter.recording.is_some() {
                return Err(AdapterError::Input("cannot load during story.record"));
            }
            let play = &chapter.play;
            (play.parent.clone(), play.context, &play.game_id, play.story_ver)
        } else {
            let cfg = self.story.config.as_ref().ok_or(AdapterError::Input(
                "loading outside a chapter requires story.configure",
            ))?;
            let resume = cfg.resume.ok_or(AdapterError::Input(
                "loading outside a chapter requires a resume function",
            ))?;
            (Parent::Resume(resume), cfg.context, &cfg.game_id, cfg.story_ver)
        };
        if game_id != &save.game_id {
            return Err(AdapterError::Input("save belongs to a different game"));
        }
        if story_ver != save.story_ver {
            return Err(AdapterError::Replay(format!(
                "save uses story version {}, this game uses {story_ver}",
                save.story_ver
            )));
        }
        let play = Play {
            function: chapter_function(&mut self.vm, &save.chapter_id, context, &save.entry_state)?,
            parent,
            context,
            game_id: save.game_id.clone(),
            chapter_id: save.chapter_id.clone(),
            story_ver,
        };
        let stage = self.fg.stage.fresh(self.vm.heap())?;
        let owner = self.reading.create_owner()?;
        let root_owner = RootOwner(owner.owner_id().0);
        let (mut chapter, task) =
            match self.start_chapter(play, save.entry_state.clone(), root_owner) {
                Ok(pair) => pair,
                Err(error) => {
                    self.reading.revoke_owner(owner)?;
                    return Err(error);
                }
            };
        chapter.events = std::mem::take(&mut save.events);
        let mut session_fg = foreground::Foreground::new(root_owner, stage);
        session_fg.story.track_history = self.fg.story.track_history;
        session_fg.story.active = Some(chapter);
        session_fg.scheduler.set_main(Some(task));
        let mut draft = ParkedForeground {
            session: session_fg,
            reading: crate::ReadingForeground {
                reading_id: self.reading.fg.reading_id,
                ..Default::default()
            },
        };
        draft.exchange(self);
        self.story.jump = Some(Box::new(Jump {
            save,
            parked: draft,
            ready: false,
            rollback: false,
            text_speed: self.game.text_speed,
        }));
        let save = &self.story.jump.as_ref().unwrap().save;
        let imported = save
            .history_prefix
            .iter()
            .take_while(|g| g.interaction_id().generation() < save.chapter_start)
            .try_for_each(|group| self.reading.import_history(group.clone()).map(drop));
        if let Err(err) = imported {
            self.abort_jump(devices)?;
            return Err(err.into());
        }
        self.fg.story.active.as_mut().unwrap().chapter_start =
            self.reading.next_interaction.unwrap_or(u64::MAX);
        Ok(())
    }

    /// Advance ordinary script slices until the budget expires or the target is ready.
    pub fn advance_jump(
        &mut self,
        devices: &mut MediaOutput,
        locale: &str,
        budget: SliceBudget,
        mut now: impl FnMut() -> u64,
    ) -> Result<bool> {
        if !self.jumping() {
            return Err(MISMATCH);
        }
        let result = self.replay(devices, locale, budget, &mut now);
        if result.is_err() {
            self.abort_jump(devices)?;
        }
        result
    }

    fn replay(
        &mut self,
        devices: &mut MediaOutput,
        locale: &str,
        budget: SliceBudget,
        now: &mut impl FnMut() -> u64,
    ) -> Result<bool> {
        for turn in 0..4096 {
            if self.jump_ready()
                || (turn != 0 && budget.deadline_ns.is_some_and(|end| now() >= end))
            {
                break;
            }
            // Replay parks the live scheduler. Charge collector slices to the
            // same turn and deadline as the draft, including capacity retries.
            if self.vm.heap().collection_due() {
                self.begin_collection()?;
            }
            if self.vm.heap().phase() != aside_vm::GcPhase::Idle {
                self.gc_step(self.vm.heap().gc_budget())?;
                continue;
            }
            let at_target = !self.completion_pending()
                && self
                    .fg
                    .story
                    .active
                    .as_ref()
                    .is_some_and(|c| c.pending.is_some());
            if at_target {
                self.fg
                    .particles
                    .materialize_deferred_prewarm(&mut self.fg.stage)?;
            }
            if at_target && self.stage_ready() {
                if self
                    .fg
                    .media
                    .prepared(devices, &mut self.fg.stage, self.vm.heap_mut())?
                {
                    self.sync_narrative()?;
                    self.sync_stage()?;
                    self.story.jump.as_mut().unwrap().ready = true;
                }
                break;
            }
            match self.run_slice(devices, SessionBudget::RetryMinimum(budget), &mut *now)? {
                SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                    match self.dispatch(devices, ticket, locale, NativeBudget::RetryMinimum(16384))
                    {
                        Err(AdapterError::AwaitRange) => break,
                        Err(error) => return Err(error),
                        Ok(NativeDispatch::Published { .. }) => self.replay_input(devices)?,
                        _ => (),
                    }
                }
                SessionStep::Progress | SessionStep::Vm(RunOutcome::BudgetYield(_)) => (),
                SessionStep::Vm(RunOutcome::ResourceBlocked(b))
                    if b.resource == aside_vm::executor::BlockedResource::Program =>
                {
                    break;
                }
                SessionStep::Vm(RunOutcome::ResourceBlocked(blocked)) => {
                    if self.begin_collection_for_block(blocked)? == CollectionRetry::Exhausted {
                        let site = self.replay_location(Some(blocked.task))?;
                        return Err(AdapterError::Replay(format!(
                            "{site}: story resource {:?}: used {}, requires {} after garbage collection",
                            blocked.resource, blocked.current, blocked.required
                        )));
                    }
                }
                SessionStep::Vm(RunOutcome::Waiting(_)) if self.jump_needs_storage() => break,
                // A single task yielded. A spawned producer or a pending
                // completion can still satisfy this wait in the draft.
                SessionStep::Vm(RunOutcome::Waiting(_))
                    if at_target || self.completion_pending() || self.has_runnable_tasks() => (),
                SessionStep::Vm(RunOutcome::Waiting(_)) => {
                    let site = self.replay_location(self.task())?;
                    return Err(AdapterError::Replay(format!(
                        "{site}: replay blocked before story event {}", self.fg.story.event_index() + 1
                    )));
                }
                _ => return Err(MISMATCH),
            }
        }
        Ok(self.jump_ready())
    }

    fn replay_location(&self, task: Option<TaskId>) -> Result<String> {
        Ok(match task.map(|id| self.vm.task_location(id)).transpose()?.flatten() {
            Some(location) => self.location_text(location),
            None => self.story.jump.as_ref().unwrap().save.chapter_id.clone(),
        })
    }

    fn replay_input(&mut self, devices: &mut MediaOutput) -> Result<()> {
        let c = self.fg.story.active.as_mut().ok_or(MISMATCH)?;
        let Some(site) = c.pending.as_ref() else {
            return Ok(());
        };
        let jump = self.story.jump.as_mut().unwrap();
        let save = &jump.save;
        let event = c.events.get(c.cursor);
        let expected = event.map(|e| &e.site).unwrap_or(&save.pending_target);
        let skip_state_hash = event.is_some() && jump.rollback;
        let matches = if skip_state_hash {
            site.matches_without_state(expected)
        } else {
            site == expected
        };
        if !matches {
            return Err(site.mismatch(c.cursor, Some(expected)));
        }
        if let Some(data) = event.map(|e| &e.edits).unwrap_or(&save.pending_edits) {
            let original = match &c.original {
                Some(index) if index.unchanged(self.vm.heap()) => index,
                _ => c
                    .original
                    .insert(data::StateIndex::capture_sources(self.vm.heap(), c.state)?),
            };
            data.apply(&mut self.vm, self.fg.root_owner, original, c.state)?;
        }
        self.fg
            .media
            .retire_unowned(devices, self.vm.heap_mut(), &self.fg.stage)?;
        self.fg.media.replay_input(
            devices,
            self.vm.heap_mut(),
            &save.positions,
            event.is_some(),
            jump.rollback,
        )?;
        if let Some(event) = event {
            let outcome = match (&event.outcome_or_err, &mut self.reading.fg.reading_data.active) {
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
            self.reading.finish_input(outcome, false);
        } else {
            if let Some(Interaction::Dialogue(d)) = &mut self.reading.fg.reading_data.active {
                for (line, count) in d.lines.iter_mut().zip(&save.reading_presentation) {
                    line.revealed_count = (*count).min(line.grapheme_boundaries.len() - 1);
                }
            }
            if jump.rollback {
                let old = jump.parked.session.story.active.as_ref().unwrap();
                if let Some(offset) = old.events[c.cursor..]
                    .iter()
                    .position(|e| matches!(e.outcome_or_err, Outcome::Selected(_)))
                {
                    let first = self.reading.next_interaction.unwrap_or(u64::MAX);
                    for &(id, index) in old.history.iter().filter(|(_, i)| *i > c.cursor + offset) {
                        let log = &jump.parked.reading.reading_data.history;
                        if let Some(at) = log.find_interaction(id) {
                            c.history
                                .push_back((self.reading.import_history(log[at].clone())?, index));
                        }
                    }
                    c.future = Some((
                        first..self.reading.next_interaction.unwrap_or(u64::MAX),
                        old.future
                            .as_ref()
                            .and_then(|f| f.1.clone())
                            .or_else(|| old.pending.clone()),
                    ));
                }
            }
            c.trim(&self.reading);
        }
        self.sample_media_positions()?;
        Ok(())
    }

    /// Drop unaccepted work and resume the original scene and tasks.
    pub fn abort_jump(&mut self, devices: &mut MediaOutput) -> Result<()> {
        let Some(mut jump) = self.story.jump.take() else {
            return Ok(());
        };
        jump.parked.exchange(self);
        self.fg.media.discard(devices, &mut jump.parked.session.media);
        jump.parked.discard(self)
    }

    /// Hand off the prepared chapter after the host accepts its frame.
    pub fn commit_jump(&mut self, devices: &mut MediaOutput) -> Result<()> {
        if !self.jump_ready() {
            return Err(MISMATCH);
        }
        let mut jump = self.story.jump.take().unwrap();
        if let Some(c) = &mut self.fg.story.active
            && c.future.is_some()
        {
            swap(
                &mut c.events,
                &mut jump.parked.session.story.active.as_mut().unwrap().events,
            );
        }
        self.requests.captures.discard_pending();
        self.requests.assets.cancel_pending();
        self.window.discard_pending();
        self.fg
            .media
            .handoff(devices, &mut jump.parked.session.media, self.vm.heap_mut())?;
        jump.parked.discard(self)?;
        if jump.text_speed != self.game.text_speed {
            Arc::make_mut(&mut self.game).text_speed = jump.text_speed;
        }
        Ok(())
    }

    pub(in crate::aside) fn close_chapter(&mut self, devices: &mut MediaOutput) -> Result<()> {
        self.abort_jump(devices)?;
        if let Some(chapter) = self.fg.story.active.take() {
            if let Parent::Caller { task, .. } = chapter.play.parent {
                scheduler::retire_task(&mut self.vm, task)?;
            }
            self.release_chapter(chapter)?;
        }
        Ok(())
    }
}
