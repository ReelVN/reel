//! One temporary foreground borrows the running VM and its mounted devices.
//!
//! Previous foreground state is held off-heap as a [`VmSnapshot`] alongside a
//! lightweight [`HandoffStash`] for media handoff and rollback metadata, so
//! live heap memory is not retained across jumps and `abort_jump` restores the
//! original VM and foreground cleanly.
use super::*;
use aside_vm::executor::VmSnapshot;
use std::mem::swap;

pub(super) struct Jump {
    pub(super) save: StorySave,
    saved: SavedForeground,
    stash: HandoffStash,
    ready: bool,
    needs_initial_replay_input: bool,
    start_cursor: usize,
    pub(super) rollback: bool,
    pub(super) text_speed: f64,
    pub(super) policy: ReloadPolicy,
    pub(super) fresh_entry: bool,
    original_events: EventLog,
    target_index: Option<usize>,
    fallback_reason: Option<String>,
    outcome: ReloadOutcome,
    auto_delay: std::time::Duration,
    frozen_collections: Vec<Value>,
    pending_edit: Option<data::Materializer>,
}

enum SavedSession {
    OffHeap(Box<foreground::ForegroundSnapshot>),
    Live(Box<foreground::Foreground>),
}

impl SavedSession {
    fn root_owner(&self) -> RootOwner {
        match self {
            Self::OffHeap(snap) => snap.root_owner,
            Self::Live(fg) => fg.root_owner,
        }
    }

    fn chapter_id(&self) -> Option<&str> {
        match self {
            Self::OffHeap(snap) => snap
                .story
                .active
                .as_ref()
                .map(|c| c.play.chapter_id.as_str()),
            Self::Live(fg) => fg.story.active.as_ref().map(|c| c.play.chapter_id.as_str()),
        }
    }
}

struct SavedForeground {
    vm: VmSnapshot,
    session: SavedSession,
    reading: crate::ReadingForeground,
}

struct RollbackSource {
    events: EventLog,
    history: VecDeque<(u64, usize)>,
    future_site: Option<Site>,
}

struct HandoffStash {
    media: Vec<media::HandoffTransport>,
    rollback: Option<RollbackSource>,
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

    #[cfg(test)]
    pub(in crate::aside) fn applying_replay_edit(&self) -> bool {
        self.story
            .jump
            .as_ref()
            .is_some_and(|j| j.pending_edit.is_some())
    }

    /// Whether a story jump is actively replaying toward its target interaction.
    pub fn is_replaying(&self) -> bool {
        self.jumping() && !self.jump_ready()
    }

    /// Whether the pending draft has queued or in-flight storage reads.
    pub fn jump_needs_storage(&self) -> bool {
        self.jumping() && self.fg.saves.active()
    }

    /// Outcome of the currently active jump, if one is in progress.
    pub fn jump_outcome(&self) -> Option<&ReloadOutcome> {
        self.story.jump.as_ref().map(|j| &j.outcome)
    }

    /// Snapshot the current foreground off-heap and start replay (or restore
    /// from the nearest checkpoint) in the same VM using [`ReloadPolicy::Strict`].
    pub fn begin_jump(&mut self, devices: &mut MediaOutput, save: StorySave) -> Result<()> {
        self.begin_jump_with_policy(devices, save, ReloadPolicy::Strict)
    }

    /// Snapshot the current foreground off-heap and start replay (or restore
    /// from the nearest checkpoint) in the same VM under the requested
    /// [`ReloadPolicy`].
    pub fn begin_jump_with_policy(
        &mut self,
        devices: &mut MediaOutput,
        mut save: StorySave,
        policy: ReloadPolicy,
    ) -> Result<()> {
        let original_events = if policy == ReloadPolicy::BestEffortNearestSite {
            save.events.clone()
        } else {
            EventLog::new()
        };
        let mut fresh_entry = false;
        let mut fallback_reason = None;
        if policy == ReloadPolicy::BestEffortNearestSite
            && let Some(current_ver) = self.current_story_ver()
            && current_ver != save.story_ver
        {
            fresh_entry = true;
            fallback_reason = Some(format!(
                "story version changed from {} to {current_ver}",
                save.story_ver
            ));
            save.events.clear();
            save.pending_edits = None;
            save.reading_presentation.clear();
            save.positions.clear();
        }
        let outcome = if fresh_entry {
            ReloadOutcome::ChapterEntry {
                chapter_id: save.chapter_id.clone(),
                reason: fallback_reason.clone().unwrap_or_default(),
            }
        } else {
            ReloadOutcome::ExactSite {
                site: save.pending_target.site_id.clone(),
                events_replayed: save.events.len(),
            }
        };
        self.start_jump(
            devices,
            save,
            policy,
            fresh_entry,
            if fresh_entry {
                EventLog::new()
            } else {
                original_events
            },
            None,
            fallback_reason,
            outcome,
        )
    }

    fn current_story_ver(&self) -> Option<i64> {
        if let Some(chapter) = &self.fg.story.active {
            Some(chapter.play.story_ver)
        } else {
            self.story.config.as_ref().map(|cfg| cfg.story_ver)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn start_jump(
        &mut self,
        devices: &mut MediaOutput,
        mut save: StorySave,
        policy: ReloadPolicy,
        fresh_entry: bool,
        original_events: EventLog,
        target_index: Option<usize>,
        fallback_reason: Option<String>,
        outcome: ReloadOutcome,
    ) -> Result<()> {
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
        if policy == ReloadPolicy::Strict && story_ver != save.story_ver {
            return Err(AdapterError::Replay(format!(
                "save uses story version {}, this game uses {story_ver}",
                save.story_ver
            )));
        }
        // Validate the target chapter function before mutating session state.
        let auto_delay = self.reading.reading().delay();
        let (function, frozen_collections) =
            chapter_function(&mut self.vm, &save.chapter_id, context, &save.entry_state)?;
        let play = Play {
            function,
            parent,
            context,
            game_id: save.game_id.clone(),
            chapter_id: save.chapter_id.clone(),
            story_ver,
        };

        let checkpoint = (!fresh_entry)
            .then(|| self.story.checkpoints.find_nearest(&save))
            .flatten();

        let stash = HandoffStash {
            media: self.fg.media.extract_handoff_stash(),
            rollback: self.fg.story.active.as_ref().map(|c| RollbackSource {
                events: c.events.clone(),
                history: c.history.clone(),
                future_site: c
                    .future
                    .as_ref()
                    .and_then(|f| f.1.clone())
                    .or_else(|| c.pending.clone()),
            }),
        };

        let old_vm_tasks = self.fg.scheduler.vm_task_ids();
        let old_root_owner = self.fg.root_owner;
        let old_track_history = self.fg.story.track_history;
        let old_reading_id = self.reading.fg.reading_id;
        let vm_snapshot = match self.vm.snapshot() {
            Ok(snapshot) => snapshot,
            Err(error) => {
                let _ = unfreeze_collections(self.vm.heap_mut(), &frozen_collections);
                return Err(error.into());
            }
        };
        let saved_reading = self.reading.fg.clone();

        if let Some(cp) = checkpoint {
            // Capture the previous foreground off-heap before restoring the checkpoint.
            let saved_session = if let Some(snap) = self.fg.snapshot_if_clean() {
                let placeholder_stage = match self.fg.stage.fresh(self.vm.heap()) {
                    Ok(stage) => stage,
                    Err(error) => {
                        let _ = unfreeze_collections(self.vm.heap_mut(), &frozen_collections);
                        return Err(error);
                    }
                };
                let _dropped = std::mem::replace(
                    &mut self.fg,
                    foreground::Foreground::new(old_root_owner, placeholder_stage),
                );
                SavedSession::OffHeap(Box::new(snap))
            } else {
                let placeholder_stage = match self.fg.stage.fresh(self.vm.heap()) {
                    Ok(stage) => stage,
                    Err(error) => {
                        let _ = unfreeze_collections(self.vm.heap_mut(), &frozen_collections);
                        return Err(error);
                    }
                };
                let old_fg = std::mem::replace(
                    &mut self.fg,
                    foreground::Foreground::new(old_root_owner, placeholder_stage),
                );
                SavedSession::Live(Box::new(old_fg))
            };

            let saved = SavedForeground {
                vm: vm_snapshot,
                session: saved_session,
                reading: saved_reading,
            };

            let restore_result: Result<usize> = (|| {
                self.vm.restore(&cp.vm)?;
                let mut restored_fg = self.fg.restore_snapshot(&cp.fg, self.vm.heap())?;
                restored_fg.story.track_history = old_track_history;
                let start_cursor = {
                    let chapter = restored_fg.story.active.as_mut().ok_or(MISMATCH)?;
                    chapter.events = std::mem::take(&mut save.events);
                    chapter.future = None;
                    chapter.cursor
                };
                self.fg = restored_fg;
                self.fg.stage.invalidate_mounted_fields();
                let mut restored_reading = cp.reading.clone();
                self.reading.swap_foreground(&mut restored_reading);
                Ok(start_cursor)
            })();

            let start_cursor = match restore_result {
                Ok(cursor) => cursor,
                Err(error) => {
                    // Restore original VM and foreground on failure.
                    let _ = self.vm.restore(&saved.vm);
                    match saved.session {
                        SavedSession::OffHeap(snap) => {
                            if let Ok(restored) = self.fg.restore_snapshot(&snap, self.vm.heap()) {
                                self.fg = restored;
                            }
                        }
                        SavedSession::Live(old_fg) => {
                            self.fg = *old_fg;
                        }
                    }
                    let mut restored_reading = saved.reading;
                    self.reading.swap_foreground(&mut restored_reading);
                    let _ = unfreeze_collections(self.vm.heap_mut(), &frozen_collections);
                    self.fg.stage.invalidate_mounted_fields();
                    return Err(error);
                }
            };

            self.story.last_jump_replayed_events = 0;
            self.story.jump = Some(Box::new(Jump {
                save,
                saved,
                stash,
                ready: false,
                needs_initial_replay_input: true,
                start_cursor,
                rollback: false,
                text_speed: cp.text_speed,
                policy,
                fresh_entry,
                original_events,
                target_index,
                fallback_reason,
                outcome,
                auto_delay,
                frozen_collections,
                pending_edit: None,
            }));
            return Ok(());
        }

        // Checkpoint miss: park the previous foreground off-heap, retire its
        // live VM tasks/roots so the draft does not double-count heap memory,
        // and replay from chapter entry.
        let saved_session = if let Some(snap) = self.fg.snapshot_if_clean() {
            let placeholder_stage = match self.fg.stage.fresh(self.vm.heap()) {
                Ok(stage) => stage,
                Err(error) => {
                    let _ = unfreeze_collections(self.vm.heap_mut(), &frozen_collections);
                    return Err(error);
                }
            };
            let _dropped = std::mem::replace(
                &mut self.fg,
                foreground::Foreground::new(old_root_owner, placeholder_stage),
            );
            SavedSession::OffHeap(Box::new(snap))
        } else {
            let placeholder_stage = match self.fg.stage.fresh(self.vm.heap()) {
                Ok(stage) => stage,
                Err(error) => {
                    let _ = unfreeze_collections(self.vm.heap_mut(), &frozen_collections);
                    return Err(error);
                }
            };
            let old_fg = std::mem::replace(
                &mut self.fg,
                foreground::Foreground::new(old_root_owner, placeholder_stage),
            );
            SavedSession::Live(Box::new(old_fg))
        };

        let saved = SavedForeground {
            vm: vm_snapshot,
            session: saved_session,
            reading: saved_reading,
        };

        let start_result: Result<foreground::Foreground> = (|| {
            for task in old_vm_tasks {
                scheduler::retire_task(&mut self.vm, task)?;
            }
            let heap = self.vm.heap_mut();
            heap.release_owner_step(old_root_owner, &mut 0, u32::MAX);
            heap.request_collection();

            let stage = self.fg.stage.fresh(self.vm.heap())?;
            let owner = self.reading.create_owner()?;
            let root_owner = RootOwner(owner.owner_id().0);
            let (mut chapter, task) =
                match self.start_chapter(play, save.entry_state.clone(), root_owner) {
                    Ok(pair) => pair,
                    Err(error) => {
                        let _ = self.reading.revoke_owner(owner);
                        return Err(error);
                    }
                };
            chapter.events = std::mem::take(&mut save.events);
            let mut draft_fg = foreground::Foreground::new(root_owner, stage);
            draft_fg.story.track_history = old_track_history;
            draft_fg.story.active = Some(chapter);
            draft_fg.scheduler.set_main(Some(task));
            Ok(draft_fg)
        })();

        let draft_fg = match start_result {
            Ok(fg) => fg,
            Err(error) => {
                let _ = self.vm.restore(&saved.vm);
                match saved.session {
                    SavedSession::OffHeap(snap) => {
                        if let Ok(restored) = self.fg.restore_snapshot(&snap, self.vm.heap()) {
                            self.fg = restored;
                        }
                    }
                    SavedSession::Live(old_fg) => {
                        self.fg = *old_fg;
                    }
                }
                let mut restored_reading = saved.reading;
                self.reading.swap_foreground(&mut restored_reading);
                let _ = unfreeze_collections(self.vm.heap_mut(), &frozen_collections);
                self.fg.stage.invalidate_mounted_fields();
                return Err(error);
            }
        };

        self.fg = draft_fg;
        self.fg.stage.invalidate_mounted_fields();
        let mut draft_reading = crate::ReadingForeground {
            reading_id: old_reading_id,
            ..Default::default()
        };
        self.reading.swap_foreground(&mut draft_reading);

        self.story.last_jump_replayed_events = 0;
        self.story.jump = Some(Box::new(Jump {
            save,
            saved,
            stash,
            ready: false,
            needs_initial_replay_input: false,
            start_cursor: 0,
            rollback: false,
            text_speed: self.game.text_speed,
            policy,
            fresh_entry,
            original_events,
            target_index,
            fallback_reason,
            outcome,
            auto_delay,
            frozen_collections,
            pending_edit: None,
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
        loop {
            let result = self.replay(devices, locale, budget, &mut now);
            match result {
                Ok(ready) => return Ok(ready),
                Err(error) => {
                    let can_fallback = self
                        .story
                        .jump
                        .as_ref()
                        .is_some_and(|j| j.policy == ReloadPolicy::BestEffortNearestSite && !j.fresh_entry);
                    if !can_fallback {
                        self.abort_jump(devices)?;
                        return Err(error);
                    }
                    self.fallback_jump(devices, error)?;
                    if budget.deadline_ns.is_some_and(|end| now() >= end) {
                        return Ok(false);
                    }
                }
            }
        }
    }

    fn fallback_jump(&mut self, devices: &mut MediaOutput, error: AdapterError) -> Result<()> {
        let failed_cursor = self.fg.story.event_index();
        let jump = self.story.jump.as_mut().unwrap();
        let original_events = std::mem::take(&mut jump.original_events);
        let prev_target = jump.target_index;
        let reason = jump
            .fallback_reason
            .take()
            .unwrap_or_else(|| error.to_string());
        let mut base_save = StorySave {
            game_id: jump.save.game_id.clone(),
            format_ver: jump.save.format_ver,
            story_ver: jump.save.story_ver,
            chapter_id: jump.save.chapter_id.clone(),
            entry_state: jump.save.entry_state.clone(),
            events: EventLog::new(),
            pending_target: jump.save.pending_target.clone(),
            pending_edits: None,
            chapter_start: jump.save.chapter_start,
            reading_presentation: Vec::new(),
            positions: Vec::new(),
            history_prefix: jump.save.history_prefix.clone(),
        };
        self.abort_jump(devices)?;

        let limit = match prev_target {
            Some(prev) => failed_cursor.min(prev),
            None => failed_cursor.min(original_events.len()),
        };
        let next_interaction = (0..limit).rev().find(|&i| {
            matches!(
                original_events[i].outcome_or_err,
                Outcome::Advance | Outcome::Selected(_)
            )
        });
        if let Some(idx) = next_interaction {
            let site = original_events[idx].site.clone();
            let dropped_events = original_events.len().saturating_sub(idx);
            base_save.events = original_events.prefix(idx);
            base_save.pending_target = site.clone();
            let outcome = ReloadOutcome::NearestSite {
                site: site.site_id,
                events_replayed: idx,
                dropped_events,
                reason: reason.clone(),
            };
            self.start_jump(
                devices,
                base_save,
                ReloadPolicy::BestEffortNearestSite,
                false,
                original_events,
                Some(idx),
                Some(reason),
                outcome,
            )
        } else {
            let outcome = ReloadOutcome::ChapterEntry {
                chapter_id: base_save.chapter_id.clone(),
                reason: reason.clone(),
            };
            self.start_jump(
                devices,
                base_save,
                ReloadPolicy::BestEffortNearestSite,
                true,
                EventLog::new(),
                None,
                Some(reason),
                outcome,
            )
        }
    }

    fn replay(
        &mut self,
        devices: &mut MediaOutput,
        locale: &str,
        budget: SliceBudget,
        now: &mut impl FnMut() -> u64,
    ) -> Result<bool> {
        if self
            .story
            .jump
            .as_ref()
            .is_some_and(|j| j.needs_initial_replay_input)
        {
            self.story
                .jump
                .as_mut()
                .unwrap()
                .needs_initial_replay_input = false;
            self.replay_input(devices)?;
        }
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
            if self
                .story
                .jump
                .as_ref()
                .is_some_and(|j| j.pending_edit.is_some())
            {
                let work = (budget.work.min(1024) as u32).max(1);
                let step = self
                    .story
                    .jump
                    .as_mut()
                    .unwrap()
                    .pending_edit
                    .as_mut()
                    .unwrap()
                    .step(&mut self.vm, work);
                match step {
                    Ok(None) => continue,
                    Ok(Some(_)) => {
                        let edit = self
                            .story
                            .jump
                            .as_mut()
                            .unwrap()
                            .pending_edit
                            .take()
                            .unwrap();
                        edit.release(self.vm.heap_mut())?;
                        self.finish_replay_input(devices)?;
                        continue;
                    }
                    Err(error) => {
                        if let Some(edit) = self.story.jump.as_mut().unwrap().pending_edit.take() {
                            let _ = edit.release(self.vm.heap_mut());
                        }
                        return Err(error);
                    }
                }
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
                    let cursor = self.fg.story.event_index();
                    let jump = self.story.jump.as_mut().unwrap();
                    jump.ready = true;
                    self.story.last_jump_replayed_events =
                        cursor.saturating_sub(jump.start_cursor);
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
        if jump.fresh_entry {
            c.trim(&self.reading);
            self.sample_media_positions()?;
            return Ok(());
        }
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
            let edit = data.begin_apply(&mut self.vm, self.fg.root_owner, original, c.state)?;
            jump.pending_edit = Some(edit);
            return Ok(());
        }
        self.finish_replay_input(devices)
    }

    fn finish_replay_input(&mut self, devices: &mut MediaOutput) -> Result<()> {
        let c = self.fg.story.active.as_mut().ok_or(MISMATCH)?;
        let jump = self.story.jump.as_mut().unwrap();
        let save = &jump.save;
        let event = c.events.get(c.cursor);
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
            if jump.rollback
                && let Some(old) = jump.stash.rollback.as_ref()
                && let Some(offset) = old
                    .events
                    .iter_from(c.cursor)
                    .position(|e| matches!(e.outcome_or_err, Outcome::Selected(_)))
            {
                let first = self.reading.next_interaction.unwrap_or(u64::MAX);
                for &(id, index) in old.history.iter().filter(|(_, i)| *i > c.cursor + offset) {
                    let log = &jump.saved.reading.reading_data.history;
                    if let Some(at) = log.find_interaction(id) {
                        c.history
                            .push_back((self.reading.import_history(log[at].clone())?, index));
                    }
                }
                c.future = Some((
                    first..self.reading.next_interaction.unwrap_or(u64::MAX),
                    old.future_site.clone(),
                ));
            }
            c.trim(&self.reading);
        }
        self.sample_media_positions()?;
        Ok(())
    }

    /// Drop unaccepted work and resume the original scene and tasks from the off-heap snapshot.
    pub fn abort_jump(&mut self, devices: &mut MediaOutput) -> Result<()> {
        let Some(mut jump) = self.story.jump.take() else {
            return Ok(());
        };
        if let Some(edit) = jump.pending_edit.take() {
            edit.release(self.vm.heap_mut())?;
        }
        self.fg.media.discard_all(devices);
        let draft_owner = self.fg.root_owner;
        let saved_owner = jump.saved.session.root_owner();
        if draft_owner != saved_owner && draft_owner.0 != self.owner.owner_id().0 {
            self.reading.revoke_owner(OwnerHandle {
                identity: self.owner.identity,
                id: crate::OwnerId(draft_owner.0),
            })?;
        }
        self.vm.restore(&jump.saved.vm)?;
        match jump.saved.session {
            SavedSession::OffHeap(snap) => {
                self.fg = self.fg.restore_snapshot(&snap, self.vm.heap())?;
            }
            SavedSession::Live(old_fg) => {
                self.fg = *old_fg;
            }
        }
        let mut restored_reading = jump.saved.reading;
        self.reading.swap_foreground(&mut restored_reading);
        if self.reading.reading().delay() != jump.auto_delay {
            self.reading.set_auto_delay(jump.auto_delay);
            self.fg
                .narratives
                .sync_delay(self.vm.heap_mut(), jump.auto_delay)?;
        }
        unfreeze_collections(self.vm.heap_mut(), &jump.frozen_collections)?;
        self.fg.stage.invalidate_mounted_fields();
        Ok(())
    }

    /// Hand off the prepared chapter after the host accepts its frame.
    pub fn commit_jump(&mut self, devices: &mut MediaOutput) -> Result<()> {
        self.commit_jump_with_outcome(devices).map(drop)
    }

    /// Hand off the prepared chapter and return where replay landed.
    pub fn commit_jump_with_outcome(&mut self, devices: &mut MediaOutput) -> Result<ReloadOutcome> {
        if !self.jump_ready() {
            return Err(MISMATCH);
        }
        let mut jump = self.story.jump.take().unwrap();
        let old_chapter_id = jump.saved.session.chapter_id().map(str::to_owned);
        let new_chapter_id = self
            .fg
            .story
            .active
            .as_ref()
            .map(|c| c.play.chapter_id.clone());
        if let Some(c) = &mut self.fg.story.active
            && c.future.is_some()
            && let Some(rollback) = &mut jump.stash.rollback
        {
            swap(&mut c.events, &mut rollback.events);
        }
        self.requests.captures.discard_pending();
        self.requests.assets.cancel_pending();
        self.window.discard_pending();
        self.fg.media.handoff_from_stash(
            devices,
            &mut jump.stash.media,
            self.vm.heap_mut(),
        )?;
        let old_owner = jump.saved.session.root_owner();
        if old_owner != self.fg.root_owner && old_owner.0 != self.owner.owner_id().0 {
            self.reading.revoke_owner(OwnerHandle {
                identity: self.owner.identity,
                id: crate::OwnerId(old_owner.0),
            })?;
        }
        if jump.text_speed != self.game.text_speed {
            Arc::make_mut(&mut self.game).text_speed = jump.text_speed;
        }
        if old_chapter_id != new_chapter_id {
            self.story.checkpoints.clear();
        }
        Ok(jump.outcome)
    }

    pub(in crate::aside) fn close_chapter(&mut self, devices: &mut MediaOutput) -> Result<()> {
        self.abort_jump(devices)?;
        self.story.checkpoints.clear();
        if let Some(chapter) = self.fg.story.active.take() {
            if let Parent::Caller { task, .. } = chapter.play.parent {
                scheduler::retire_task(&mut self.vm, task)?;
            }
            self.release_chapter(chapter)?;
        }
        Ok(())
    }
}
