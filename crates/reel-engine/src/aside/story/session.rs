//! Session-level chapter entry, save capture, history rollback, and event recording.
use super::*;

impl Session {
    /// Capture a pending story interaction without saving the caller or retaining VM handles.
    pub fn story_save(&mut self, devices: &MediaOutput) -> Result<StorySave> {
        self.live()?;
        self.fg.story.settle(self.vm.heap_mut())?;
        if !self.fg.story.can_save(self.jumping()) {
            return Err(AdapterError::Input("story is not at a saveable input"));
        }
        let mut save =
            self.fg
                .story
                .active
                .as_ref()
                .unwrap()
                .save(self.vm.heap(), &self.reading, None)?;
        save.positions = self.fg.media.positions(devices);
        Ok(save)
    }

    /// Return to a retained history group using its completed event prefix.
    pub fn history_jump(&mut self, devices: &mut MediaOutput, group: u64) -> Result<()> {
        if !self.fg.story.can_jump(self.jumping(), group) {
            return Err(AdapterError::Input("rollback is unavailable"));
        }
        let save = self.fg.story.active.as_ref().unwrap().save(
            self.vm.heap(),
            &self.reading,
            Some(group),
        )?;
        self.begin_jump(devices, save)?;
        self.story.jump.as_mut().unwrap().rollback = true;
        Ok(())
    }

    pub(super) fn start_chapter(
        &mut self,
        play: Play,
        entry: Data,
        owner: RootOwner,
    ) -> Result<(Chapter, TaskId)> {
        let value = entry.materialize(&mut self.vm, owner, true, std::collections::BTreeMap::new())?;
        let state = self.vm.heap_mut().add_root(owner, RootKind::Host, value)?;
        let target_fn = play.context.unwrap_or(play.function);
        let task = match self.vm.start(
            target_fn,
            &[value],
            RootOwner(self.owner.owner_id().0),
            Context::Ordinary,
        ) {
            Ok(task) => task,
            Err(err) => {
                self.vm.heap_mut().release_root(state)?;
                return Err(err.into());
            }
        };
        let setup_task = play.context.map(|_| task);
        let chapter = Chapter {
            play,
            entry,
            state,
            setup_task,
            original: None,
            events: EventLog::new(),
            cursor: 0,
            playback_counts: Default::default(),
            future: None,
            occurrences: HashMap::new(),
            next_site: None,
            pending: None,
            issuing: None,
            recording: None,
            operations: vec![],
            allow_save: true,
            allow_rollback: true,
            history: VecDeque::new(),
            chapter_start: 0,
            #[cfg(test)]
            state_hashes: 0,
        };
        Ok((chapter, task))
    }
    pub(in crate::aside) fn dispatch_story(
        &mut self,
        ticket: HostTicket,
        kind: Kind,
    ) -> Result<NativeDispatch> {
        if self.task() != Some(ticket.task) {
            return Err(AdapterError::Input(
                "story commands require the foreground task",
            ));
        }
        let args = self.vm.host_arguments(ticket)?;
        match kind {
            Kind::StoryConfigure => {
                if self.fg.story.active.is_some() {
                    return Err(AdapterError::Input(
                        "story.configure must be called outside an active chapter",
                    ));
                }
                let module = self.vm.program().package().functions
                    [ticket.location.code.function.index()]
                .module;
                let game_id = if args[0].same_bits(Value::NULL) {
                    let p = self.vm.program().package();
                    p.symbols[p.modules[module.index()].path.index()].clone()
                } else {
                    text::read_string(self.vm.heap(), args[0])?
                };
                let story_ver = self
                    .vm
                    .heap()
                    .as_int(args[1])
                    .ok_or(AdapterError::Input("expected an integer story version"))?;
                let context = if args[2].same_bits(Value::NULL) {
                    None
                } else {
                    let f = self.vm.unbound_function(args[2])?;
                    validate_unary_handler(self.vm.program(), f, "story context builder")?;
                    Some(f)
                };
                let resume = if args[3].same_bits(Value::NULL) {
                    None
                } else {
                    let f = self.vm.unbound_function(args[3])?;
                    validate_unary_handler(self.vm.program(), f, "story resume handler")?;
                    Some(f)
                };
                self.story.config = Some(StoryConfig {
                    game_id,
                    story_ver,
                    context,
                    resume,
                });
                self.respond_ready(ticket, Value::NULL)?;
            }
            Kind::StoryPlay => {
                Self::check_wait_context(ticket)?;
                if self.fg.story.active.is_some() {
                    return Err(AdapterError::Input("a chapter is already active"));
                }
                let name = text::read_string(self.vm.heap(), args[0])?;
                let story_ver = if args[2].same_bits(Value::NULL) {
                    self.story.config.as_ref().map_or(1, |c| c.story_ver)
                } else {
                    self.vm
                        .heap()
                        .as_int(args[2])
                        .ok_or(AdapterError::Input("expected an integer story version"))?
                };
                let module = self.vm.program().package().functions
                    [ticket.location.code.function.index()]
                .module;
                let game_id = if args[3].same_bits(Value::NULL) {
                    if let Some(cfg) = &self.story.config {
                        cfg.game_id.clone()
                    } else {
                        let p = self.vm.program().package();
                        p.symbols[p.modules[module.index()].path.index()].clone()
                    }
                } else {
                    text::read_string(self.vm.heap(), args[3])?
                };
                let context = self.story.config.as_ref().and_then(|c| c.context);
                let chapter_id = if name.contains("::") {
                    name
                } else {
                    let p = self.vm.program().package();
                    format!(
                        "{}::{name}",
                        p.symbols[p.modules[module.index()].path.index()]
                    )
                };
                let entry = DataDocument::capture(self.vm.heap(), args[1])?;
                let (function, frozen_collections) =
                    chapter_function(&mut self.vm, &chapter_id, context, &entry)?;
                let wait = ticket.wait_id();
                let play = Play {
                    parent: Parent::Caller {
                        task: ticket.task,
                        wait,
                    },
                    function,
                    context,
                    game_id,
                    story_ver,
                    chapter_id,
                };
                if let Err(error) = self.respond(ticket, HostResponse::Pending(wait)) {
                    let _ = unfreeze_collections(self.vm.heap_mut(), &frozen_collections);
                    return Err(error);
                }
                match self.start_chapter(play, entry, self.fg.root_owner) {
                    Ok((mut chapter, task)) => {
                        chapter.chapter_start = self.reading.next_interaction.unwrap_or(u64::MAX);
                        self.fg.scheduler.set_main(Some(task));
                        self.fg.story.active = Some(chapter);
                    }
                    Err(error) => {
                        unfreeze_collections(self.vm.heap_mut(), &frozen_collections)?;
                        let value = self.vm.heap_mut().alloc_string(&format!("{error:?}"))?;
                        self.vm
                            .complete(wait, VmCompletion::Error(NewFault::thrown(value)))?;
                    }
                }
            }
            Kind::StoryRecord => self.dispatch_scope(ticket, "reel::story::record")?,
            _ => {
                let c = self.fg.story.active.as_mut().ok_or(MISMATCH)?;
                if c.recording.is_some() || c.setup_task.is_some() {
                    return Err(AdapterError::Input(
                        "chapter directives are unavailable inside story.record or context setup",
                    ));
                }
                match kind {
                    Kind::AllowSave => c.allow_save = args[0].as_bool().unwrap(),
                    Kind::AllowRollback => c.allow_rollback = args[0].as_bool().unwrap(),
                    Kind::StorySite => {
                        c.next_site = Some(text::read_string(self.vm.heap(), args[0])?)
                    }
                    _ => unreachable!(),
                }
                self.respond_ready(ticket, Value::NULL)?;
            }
        }
        Ok(NativeDispatch::Ready { work: 1 })
    }

    pub(in crate::aside) fn return_chapter(&mut self, delivery: DeliveryId) -> Result<bool> {
        let Some(mut chapter) = self.fg.story.active.take() else {
            return Ok(false);
        };
        let fault = self.vm.delivery_fault(delivery)?;
        if chapter.setup_task == Some(delivery.task()) && fault.is_none() {
            let ctx = self.vm.delivery_value(delivery)?;
            let state = self.vm.heap().root_value(chapter.state)?;
            let task = match self.vm.start(
                chapter.play.function,
                &[state, ctx],
                RootOwner(self.owner.owner_id().0),
                Context::Ordinary,
            ) {
                Ok(task) => task,
                Err(error) => {
                    self.fg.story.active = Some(chapter);
                    return Err(error.into());
                }
            };
            self.vm.discard_delivery(delivery)?;
            chapter.setup_task = None;
            self.fg.scheduler.set_main(Some(task));
            self.fg.story.active = Some(chapter);
            return Ok(true);
        }
        if self.story.jump.is_some() {
            self.fg.story.active = Some(chapter);
            return Err(match fault {
                Some(fault) => AdapterError::Replay(self.describe_fault(fault)?),
                None => AdapterError::Input("chapter ended before reaching the saved interaction"),
            });
        }
        self.story.checkpoints.clear();
        match chapter.play.parent {
            Parent::Caller { task, wait } => {
                let result = if let Some(fault) = fault {
                    // The parked native owns neither the setup nor the chapter
                    // task's fault. Preserve it as the cause at the call site.
                    VmCompletion::Error(NewFault {
                        value: self.vm.heap().fault_value(fault.id)?,
                        code: fault.code,
                        cause: Some(fault.id),
                    })
                } else {
                    VmCompletion::Ready(self.vm.delivery_value(delivery)?)
                };
                self.vm.complete(wait, result)?;
                self.vm.discard_delivery(delivery)?;
                self.fg.scheduler.set_main(Some(task));
                self.release_chapter(chapter)?;
                Ok(true)
            }
            Parent::Resume(resume_fn) => {
                if fault.is_some() {
                    self.release_chapter(chapter)?;
                    return Ok(false);
                }
                let value = self.vm.delivery_value(delivery)?;
                let task = self.vm.start(
                    resume_fn,
                    &[value],
                    RootOwner(self.owner.owner_id().0),
                    Context::Ordinary,
                )?;
                self.vm.discard_delivery(delivery)?;
                self.fg.scheduler.set_main(Some(task));
                self.release_chapter(chapter)?;
                Ok(true)
            }
        }
    }

    pub(super) fn release_chapter(&mut self, chapter: Chapter) -> Result<()> {
        self.vm.heap_mut().release_root(chapter.state)?;
        for (_, root) in chapter.operations {
            self.vm.heap_mut().release_root(root)?;
        }
        Ok(())
    }
    pub(in crate::aside) fn gate_story_call(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
        binding: &registry::Binding,
    ) -> Result<bool> {
        let foreground = self.task() == Some(ticket.task);
        let Some(c) = &mut self.fg.story.active else {
            return Ok(false);
        };
        let is_seeking = self.story.jump.is_some();
        let fresh_entry = self.story.jump.as_ref().is_some_and(|j| j.fresh_entry);
        let symbol = binding.contract.symbol.as_str();
        let args = self.vm.host_arguments(ticket)?;
        let arg = args.first().copied();
        let op = match binding.invoke {
            Route::Native(kind) => Some(kind),
            _ => None,
        };
        // A speed override belongs to the line being replayed. All other
        // game settings affect the live host and remain forbidden.
        if let Some(jump) = &mut self.story.jump
            && matches!(op, Some(Kind::GameConfigure))
            && args
                .iter()
                .enumerate()
                .all(|(i, v)| i == 4 || v.same_bits(Value::NULL))
        {
            if !args[4].same_bits(Value::NULL) {
                jump.text_speed = game::text_speed(self.vm.heap(), args[4])?;
            }
            self.respond_ready(ticket, Value::NULL)?;
            return Ok(true);
        }
        if c.setup_task.is_some() {
            // Storage handles read-only setup requests in dispatch_save.
            // Window, locale and mixer settings belong to the live session.
            if is_seeking
                && ((matches!(binding.replay, ReplayPolicy::Forbidden)
                    && !matches!(op, Some(Kind::Save)))
                    || (matches!(op, Some(Kind::AudioGroupVolume))
                        && !args[1].same_bits(Value::NULL)))
            {
                return Err(AdapterError::Replay(format!(
                    "{}: {symbol} is forbidden during story setup",
                    self.location_text(ticket.location)
                )));
            }
            return Ok(false);
        }
        if !is_seeking && (!foreground || c.recording.is_some()) {
            return Ok(false);
        }
        match binding.replay {
            ReplayPolicy::Pure => return Ok(false),
            ReplayPolicy::Forbidden if is_seeking => {
                return Err(AdapterError::Replay(format!(
                    "{}: {symbol} is forbidden during story replay",
                    self.location_text(ticket.location)
                )));
            }
            ReplayPolicy::LiveOnly if is_seeking => {
                let value = match op {
                    Some(Kind::Activity(_) | Kind::Speech(_)) => return Ok(false),
                    Some(Kind::Transition) => {
                        self.apply_change(ticket)?;
                        return Ok(true);
                    }
                    Some(Kind::Result(results::Command::Presented)) => {
                        self.replay_presentation(None)?
                    }
                    _ => Value::NULL,
                };
                self.respond_ready(ticket, value)?;
                return Ok(true);
            }
            ReplayPolicy::Recorded if !matches!(op, Some(Kind::Choose)) => (),
            _ => return Ok(false),
        }
        if !foreground {
            // Background tasks wait on their own draft sources, outside the log.
            return if matches!(
                op,
                Some(Kind::ClockNext | Kind::Playback(media::PlaybackCall::Await))
            ) {
                Ok(false)
            } else {
                Err(AdapterError::Replay(format!(
                    "{}: background call to {symbol} during story replay",
                    self.location_text(ticket.location)
                )))
            };
        }
        if ticket.input != NativeInput::Entry || c.issuing.is_some() {
            return Ok(false);
        }
        let key = if matches!(
            op,
            Some(Kind::StoryRecord | Kind::Persistent | Kind::AssetRead)
        ) {
            text::read_string(self.vm.heap(), args[0])?
        } else {
            String::new()
        };
        let skip_state_hash = self
            .story
            .jump
            .as_ref()
            .is_some_and(|j| j.rollback)
            && c.setup_task.is_none()
            && c.cursor < c.events.len();
        let site = c.site(&self.vm, ticket, symbol, &key, skip_state_hash)?;
        if is_seeking && !fresh_entry {
            let event = c.events.get(c.cursor);
            let Some(event) = event.filter(|e| {
                if skip_state_hash {
                    e.site.matches_without_state(&site)
                } else {
                    e.site == site
                }
            }) else {
                return Err(site.mismatch(c.cursor, event.map(|e| &e.site)));
            };
            let owner = self.fg.root_owner;
            let response = match &event.outcome_or_err {
                Outcome::Returned(data) => HostResponse::Ready(data.restore(&mut self.vm, owner)?),
                Outcome::Random(seed) => HostResponse::Ready(aside_std::allocate_random_resource(
                    self.vm.heap_mut(),
                    *seed,
                )?),
                Outcome::Error(kind, data) => HostResponse::Error(NewFault {
                    value: data.restore(&mut self.vm, owner)?,
                    code: aside_vm::FaultCode::core(*kind),
                    cause: None,
                }),
                Outcome::Geometry(result) if matches!(op, Some(Kind::Geometry)) => {
                    let result = result.clone();
                    HostResponse::Ready(self.replay_presentation(Some(&result))?)
                }
                Outcome::Operation(result) => {
                    let value = match result {
                        Ok(data) => Ok(data.restore(&mut self.vm, owner)?),
                        Err(data) => Err(data.restore(&mut self.vm, owner)?),
                    };
                    HostResponse::Ready(self.completed_operation(value)?)
                }
                _ => return Err(MISMATCH),
            };
            if let (Some(Kind::ClockNext), HostResponse::Ready(ticks)) = (op, &response) {
                self.fg
                    .activities
                    .replay_tick(self.vm.heap_mut(), arg.unwrap(), *ticks)?;
            }
            if matches!(op, Some(Kind::Playback(media::PlaybackCall::Await))) {
                self.fg
                    .media
                    .consumed(devices, self.vm.heap_mut(), arg.unwrap(), &response)?;
            }
            self.respond(ticket, response)?;
            self.fg.story.active.as_mut().unwrap().advance();
            return Ok(true);
        }
        if matches!(op, Some(Kind::StoryRecord)) {
            c.recording = Some((ticket.frame, site));
        } else {
            c.issuing = Some((ticket.wait_id(), site));
        }
        Ok(false)
    }

    pub(in crate::aside) fn record_response(
        &mut self,
        ticket: HostTicket,
        response: &mut HostResponse<'_>,
    ) -> Result<()> {
        if self.story.jump.as_ref().is_some_and(|j| !j.fresh_entry)
            || self.task() != Some(ticket.task)
        {
            return Ok(());
        }
        let Some(c) = &mut self.fg.story.active else {
            return Ok(());
        };
        if c.setup_task.is_some() {
            return Ok(());
        }
        if matches!(
            response,
            HostResponse::CallScript { .. } | HostResponse::Continue(_) | HostResponse::Pending(_)
        ) {
            return Ok(());
        }
        let binding = self.natives.binding(ticket);
        let record = matches!(binding.invoke, Route::Native(Kind::StoryRecord));
        let Some(site) = (if record {
            c.recording
                .take_if(|(frame, _)| *frame == ticket.frame)
                .map(|p| p.1)
        } else {
            c.issuing.take().map(|p| p.1)
        }) else {
            return Ok(());
        };
        if record && c.edits(self.vm.heap(), &site)?.is_some() {
            return Err(AdapterError::Input(
                "change chapter state after story.record returns",
            ));
        }
        let heap = self.vm.heap_mut();
        let outcome_or_err = match *response {
            HostResponse::Ready(v) if binding.contract.symbol == "std::random" => {
                Outcome::Random(aside_std::random_resource_state(heap, v)?)
            }
            HostResponse::Ready(v) if !record && results::kind(heap, v).is_ok() => {
                let root = heap.add_root(self.fg.root_owner, RootKind::Host, v)?;
                c.operations.push((c.cursor, root));
                Outcome::Advance
            }
            HostResponse::Ready(v) => Outcome::Returned(DataDocument::capture(heap, v)?),
            HostResponse::Error(e) => {
                Outcome::Error(e.code.kind, DataDocument::capture(heap, e.value)?)
            }
            HostResponse::ForwardFault(id) => Outcome::Error(
                heap.fault_info(id)?.kind,
                DataDocument::capture(heap, heap.fault_value(id)?)?,
            ),
            _ => unreachable!(),
        };
        // A callback can return (or throw) an alias of live chapter data.
        // Give the caller the same detached result it will see after a load.
        if record {
            match &outcome_or_err {
                Outcome::Returned(data)
                    if matches!(response, HostResponse::Ready(v)
                    if v.tag() == aside_vm::ValueTag::Object) =>
                {
                    *response =
                        HostResponse::Ready(data.restore(&mut self.vm, self.fg.root_owner)?);
                }
                Outcome::Error(kind, data) => {
                    *response = HostResponse::Error(NewFault {
                        value: data.restore(&mut self.vm, self.fg.root_owner)?,
                        code: aside_vm::FaultCode::core(*kind),
                        cause: None,
                    });
                }
                _ => (),
            }
        }
        c.push(site, outcome_or_err, None);
        Ok(())
    }

    pub(in crate::aside) fn mark_input(
        &mut self,
        ticket: HostTicket,
        interaction: InteractionId,
        input: &story_wait::StoryInput,
    ) -> Result<()> {
        let Some(c) = &mut self.fg.story.active else {
            return Ok(());
        };
        if c.recording.is_some() || c.setup_task.is_some() {
            return Ok(());
        }
        let key = match input {
            story_wait::StoryInput::Advance(_) => String::new(),
            story_wait::StoryInput::Choice(keys) => {
                let mut ids = keys.entries.iter().map(|e| &e.key).collect::<Vec<_>>();
                ids.sort_unstable();
                format!("{ids:?}")
            }
        };
        let skip_state_hash = self
            .story
            .jump
            .as_ref()
            .is_some_and(|j| j.rollback)
            && c.cursor < c.events.len();
        let site = c.site(
            &self.vm,
            ticket,
            &self.natives.binding(ticket).contract.symbol,
            &key,
            skip_state_hash,
        )?;
        if self.fg.story.track_history && matches!(input, story_wait::StoryInput::Advance(_)) {
            c.history.push_back((interaction.generation(), c.cursor));
        }
        c.pending = Some(site);
        Ok(())
    }
}
