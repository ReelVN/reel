//! Session-level media dispatch, cue sampling, and playback lifecycle.
use super::*;

impl Session {
    /// Earliest logical cue, terminal or device notification.
    pub fn media_poll_after(&self, devices: &MediaOutput) -> Option<Duration> {
        let backend = devices.as_deref().and_then(MediaBackend::poll_after);
        if self.fg.media.cue_remaining != 0
            || self.fg.media.pending_terminals != 0
            || self.fg.media.owner_scan_remaining != 0
        {
            Some(Duration::ZERO)
        } else {
            backend
                .or_else(|| (!self.fg.media.waits.is_empty()).then_some(Duration::from_millis(10)))
        }
    }
    /// Reset elapsed device time when the platform resumes.
    pub fn resume_media(&mut self) {
        self.fg.media.last_time = self.logical_time();
    }
    /// Collect transport progress and request a reactive sampling turn when a
    /// frame, cue, waiter or unpublished terminal result needs delivery.
    pub fn maintain_media(&mut self, devices: &mut MediaOutput) -> Result<bool, AdapterError> {
        if !self.active() {
            return Ok(false);
        }
        // An activity must not accept startup after its owner retired while
        // the initial queue was still preparing.
        if !self
            .fg
            .media
            .retire_unowned(devices, self.vm.heap_mut(), &self.fg.stage)?
        {
            return Ok(true);
        }
        let now = self.logical_time();
        let elapsed = std::time::Duration::from_secs_f64((now - self.fg.media.last_time).max(0.));
        self.fg.media.last_time = now;
        let mut changed = false;
        if let Some(backend) = devices.as_deref_mut() {
            backend.maintain(elapsed);
            for _ in 0..self.fg.media.live.len().min(64) {
                if self.fg.media.cursor >= self.fg.media.live.len() {
                    self.fg.media.cursor = 0;
                }
                let live = &mut self.fg.media.live[self.fg.media.cursor];
                self.fg.media.cursor += 1;
                match &mut live.transport {
                    Transport::Ended { .. } => continue,
                    Transport::Audio { .. } => {
                        let object = self.vm.heap().root_value(live.root)?;
                        changed |= startup::observe(self.vm.heap_mut(), object, backend, live.id)?;
                    }
                    Transport::Video {
                        target, has_frame, ..
                    } => {
                        if let Some(frame) = backend.take_video_frame(live.id) {
                            self.fg.stage.set_video_frame(
                                *target,
                                reel_ui::stage::ImageSource::resource(frame),
                            )?;
                            *has_frame = true;
                            changed = true;
                        }
                    }
                }
                if live.collect(backend, false)? {
                    self.fg.media.pending_terminals += 1;
                } else {
                    live.latest_position = backend
                        .position(live.id)
                        .ok_or(AdapterError::Input("media transport missing"))?;
                }
            }
        } else if !self.fg.media.live.is_empty() {
            return Err(AdapterError::Input("live media backend missing"));
        }
        self.fg.media.retire_ducks(devices)?;
        // Terminal delivery happens at the reactive sampling boundary. Request
        // that turn even for sounds with no waiter; an immediate poll alone
        // would keep waking the host without advancing the pending result.
        Ok(changed
            | self.settle_media_cues()?
            | self.complete_media_waits()?
            | (self.fg.media.pending_terminals != 0))
    }
    fn complete_media_waits(&mut self) -> Result<bool, AdapterError> {
        let mut woke = false;
        for _ in 0..self.fg.media.waits.len().min(64) {
            let (wait, value) = self.fg.media.waits[0];
            if self.vm.wait_is_pending(wait) {
                let Some(result) = response(self.vm.heap(), value)? else {
                    self.fg.media.waits.rotate_front();
                    continue;
                };
                self.fg
                    .story
                    .record_completion(self.vm.heap(), wait, &result)?;
                self.vm.complete(wait, result)?;
                woke = true;
            }
            self.fg.media.waits.pop_front();
        }
        Ok(woke)
    }
    /// Called with the activity clock at the shared reactive sampling boundary.
    pub(in crate::aside) fn sample_media_positions(&mut self) -> Result<bool, AdapterError> {
        if self.fg.media.cue_remaining != 0 || self.fg.media.owner_scan_remaining != 0 {
            return Ok(false);
        }
        for _ in 0..self.fg.media.live.len().min(64) {
            if self.fg.media.position_cursor >= self.fg.media.live.len() {
                self.fg.media.position_cursor = 0;
            }
            let live = &mut self.fg.media.live[self.fg.media.position_cursor];
            let value = self.vm.heap().root_value(live.root)?;
            if let Transport::Ended { result, .. } = &live.transport {
                complete_value(self.vm.heap_mut(), value, result, live.latest_position)?;
                self.vm.heap_mut().release_root(live.root)?;
                self.fg
                    .media
                    .live
                    .swap_remove(self.fg.media.position_cursor);
                self.fg.media.pending_terminals -= 1;
            } else {
                publish_position(self.vm.heap_mut(), value, live.latest_position)?;
                self.fg.media.position_cursor += 1;
            }
        }
        self.fg.media.sample_ended_virtual(self.vm.heap_mut())?;
        self.fg.media.cue_remaining = self.fg.media.cues.len();
        Ok(self.settle_media_cues()?
            | self.complete_media_waits()?
            | self.vm.heap().derived_pending())
    }
    fn settle_media_cues(&mut self) -> Result<bool, AdapterError> {
        let batch = self.fg.media.cue_remaining != 0;
        let count = if batch {
            self.fg.media.cue_remaining
        } else {
            self.fg.media.cues.len()
        };
        let mut changed = false;
        for _ in 0..count.min(64) {
            let root = self.fg.media.cues[0];
            let value = self.vm.heap().root_value(root)?;
            if settle_cue(self.vm.heap_mut(), value)? {
                self.vm.heap_mut().release_root(root)?;
                self.fg.media.cues.pop_front();
                changed = true;
            } else {
                self.fg.media.cues.rotate_front();
            }
            if batch {
                self.fg.media.cue_remaining -= 1;
            }
        }
        Ok(changed)
    }
    fn settle_source_cues(&mut self, source: Value) -> Result<(), AdapterError> {
        for root in self.fg.media.cues.items() {
            let value = self.vm.heap().root_value(*root)?;
            if self
                .vm
                .heap()
                .host_payload(value, Slot::Id as u32)?
                .same_bits(source)
            {
                settle_cue(self.vm.heap_mut(), value)?;
            }
        }
        Ok(())
    }

    pub(in crate::aside) fn playback_level(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
    ) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let level = match active_audio(
            &self.fg.media.live,
            &self.fg.media.virtual_live,
            self.vm.heap(),
            args[0],
        )? {
            Some(id) if !virtualize::is_virtual(id) => {
                devices.as_deref().expect("live media backend").level(id)
            }
            _ => 0.,
        };
        self.respond_ready(ticket, Value::float(f64::from(level)))
    }

    pub(in crate::aside) fn audio_group_volume(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
    ) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let group = if text::matches_string(self.vm.heap(), args[0], MASTER_GROUP)? {
            None
        } else {
            Some(group(self.vm.heap(), args[0])?)
        };
        let duration = duration(self.vm.heap(), args[2])?;
        let result = if args[1].tag() == ValueTag::Null {
            if !duration.is_zero() {
                return Err(AdapterError::Input(
                    "audio group volume duration needs a value",
                ));
            }
            devices
                .as_deref()
                .ok_or("media output is not installed")
                .and_then(|backend| backend.group_volume_target(group))
                .map(Value::float)
                .map_err(str::to_owned)
        } else {
            let value = volume(self.vm.heap(), args[1])?;
            devices
                .as_deref_mut()
                .ok_or_else(|| "media output is not installed".to_owned())
                .and_then(|backend| backend.group_volume(group, value, duration))
                .map(|()| Value::NULL)
        };
        match result {
            Ok(value) => self.respond_ready(ticket, value),
            Err(error) => self.media_error(ticket, &error),
        }
    }

    pub(in crate::aside) fn play_audio(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
    ) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let volume = volume(self.vm.heap(), args[2])?;
        let owner = self.activity_owner(ticket.task, args[3])?;
        let group = group(self.vm.heap(), args[4])?;
        let pan = pan(self.vm.heap(), args[5])?;
        let fade_in = duration(self.vm.heap(), args[6])?;
        let start_position = duration(self.vm.heap(), args[7])?;
        let end_position = audio_end(self.vm.heap(), start_position, args[8])?;
        let loop_region = audio_loop(self.vm.heap(), args[1], args[9], args[10])?;
        let paused = args[11]
            .as_bool()
            .ok_or(AdapterError::Input("paused must be bool"))?;
        let rate = crate::audio::AudioRate::constant(rate(self.vm.heap(), args[12])?.into());
        let omit = omit_during_skip(self.vm.heap(), args[13])?;
        if omit && group != AudioGroup::Voice {
            return self.media_error(ticket, "audio skip omit requires group voice");
        }
        let omit = omit
            && self.reading.skipping_effects().is_some()
            && matches!(
                &self.reading.fg.reading_data.active,
                Some(Interaction::Dialogue(_))
            );
        if omit {
            if self.vm.heap().info(args[0])?.kind != aside_vm::ObjectKind::String {
                return Err(AdapterError::Input("expected immutable string"));
            }
            let stopped = self.vm.heap_mut().alloc_string("Stopped")?;
            let value = self.playback_value(start_position, Value::NULL, Value::NULL, stopped)?;
            return self.respond_ready(ticket, value);
        }
        let continuous = if args[14].tag() == ValueTag::Null {
            None
        } else {
            let slot = text::read_string(self.vm.heap(), args[14])?;
            if group != AudioGroup::Music || slot.is_empty() {
                return self.media_error(ticket, "continuous requires a nonempty music slot");
            }
            Some(slot)
        };
        let request = AudioRequest {
            source: text::read_string(self.vm.heap(), args[0])?,
            loop_region,
            volume,
            rate,
            group,
            pan,
            fade_in,
            start_position,
            end_position,
        };
        self.start_media(
            devices,
            ticket,
            StartRequest::Audio(request, continuous),
            owner,
            paused,
        )
    }

    pub(in crate::aside) fn play_video(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
    ) -> Result<(), AdapterError> {
        let args = self.vm.host_arguments(ticket)?;
        let (target, source) = self
            .fg
            .stage
            .video_playback_source(self.vm.heap(), args[0])?;
        let source = text::read_string(self.vm.heap(), source)?;
        let looping = args[1]
            .as_bool()
            .ok_or(AdapterError::Input("looping must be bool"))?;
        let volume = volume(self.vm.heap(), args[2])?;
        let start_position = duration(self.vm.heap(), args[3])?;
        let end_position = if args[4].tag() == ValueTag::Null {
            None
        } else {
            Some(duration(self.vm.heap(), args[4])?)
        };
        if end_position.is_some_and(|end| end <= start_position) {
            return Err(AdapterError::Input("video end must follow start"));
        }
        let owner = self.activity_owner(ticket.task, args[5])?;
        let paused = args[6]
            .as_bool()
            .ok_or(AdapterError::Input("paused must be bool"))?;
        let request = VideoRequest {
            source,
            looping,
            volume,
            rate: rate(self.vm.heap(), args[7])?,
            start_position,
            end_position,
        };
        let node = args[0];
        let cover = self.jumping() && args[8].tag() != ValueTag::Null;
        if cover {
            self.fg
                .stage
                .set_video_frame(target, stage::read_source(self.vm.heap(), args[8])?)?;
        }
        self.start_media(
            devices,
            ticket,
            StartRequest::Video {
                request,
                target,
                node,
                cover,
            },
            owner,
            paused,
        )
    }

    pub(in crate::aside) fn dispatch_playback(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
        call: PlaybackCall,
    ) -> Result<(), AdapterError> {
        if call == PlaybackCall::Await {
            Self::check_wait_context(ticket)?;
        }
        let args = self.vm.host_arguments(ticket)?;
        let value = args[0];
        if !(is_media(self.vm.heap(), value)
            || call == PlaybackCall::Await && is_cue(self.vm.heap(), value))
        {
            return Err(AdapterError::Input("expected media activity"));
        }
        let command = match call {
            PlaybackCall::Position => {
                let record = self.vm.heap().host_payload(value, Slot::Position as u32)?;
                self.vm.heap_mut().observe_read(record, Some(0))?;
                let position = position(self.vm.heap(), value)?;
                return self.respond_ready(ticket, position);
            }
            PlaybackCall::Started => {
                startup::validate(devices, self, value)?;
                return self.start_media_cue(ticket, value, Value::float(0.), true);
            }
            PlaybackCall::At => return self.start_media_cue(ticket, value, args[1], false),
            PlaybackCall::Await => return self.await_media(ticket, value),
            PlaybackCall::Queue => {
                let source = text::read_string(self.vm.heap(), args[1])?;
                let start_position = duration(self.vm.heap(), args[2])?;
                let item = crate::audio::AudioQueueItem {
                    source,
                    start_position,
                    end_position: audio_end(self.vm.heap(), start_position, args[3])?,
                    loop_region: audio_loop(self.vm.heap(), args[4], args[5], args[6])?,
                };
                return self.queue_audio(devices, ticket, value, item);
            }
            PlaybackCall::Seek => MediaCommand::Seek(duration(self.vm.heap(), args[1])?),
            PlaybackCall::Volume => MediaCommand::Volume {
                value: volume(self.vm.heap(), args[1])?,
                duration: duration(self.vm.heap(), args[2])?,
            },
            PlaybackCall::Pan => MediaCommand::Pan {
                value: pan(self.vm.heap(), args[1])?,
                duration: duration(self.vm.heap(), args[2])?,
            },
            PlaybackCall::Rate => MediaCommand::Rate {
                value: rate(self.vm.heap(), args[1])?,
                duration: duration(self.vm.heap(), args[2])?,
            },
            PlaybackCall::Stop => {
                let fade = duration(self.vm.heap(), args[1])?;
                if fade.is_zero() {
                    MediaCommand::Stop
                } else {
                    MediaCommand::FadeOut(fade)
                }
            }
        };
        self.apply_media_command(devices, ticket, value, command)
    }

    fn queue_audio(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
        playback: Value,
        item: crate::audio::AudioQueueItem,
    ) -> Result<(), AdapterError> {
        let Some(id) = active_audio(
            &self.fg.media.live,
            &self.fg.media.virtual_live,
            self.vm.heap(),
            playback,
        )? else {
            let reason = if response(self.vm.heap(), playback)?.is_some() {
                "audio has ended"
            } else {
                "queue requires a live audio activity"
            };
            return self.media_error(ticket, reason);
        };
        let Some(backend) = devices.as_deref_mut() else {
            return self.media_error(ticket, "media output is not installed");
        };
        if virtualize::is_virtual(id) {
            return match self.fg.media.queue_virtual_audio(backend, id, item) {
                Ok(()) => self.respond_ready(ticket, Value::NULL),
                Err(error) => self.media_error(ticket, &error),
            };
        }
        match backend.queue_audio(id, item) {
            Ok(()) => self.respond_ready(ticket, Value::NULL),
            Err(error) => self.media_error(ticket, &error),
        }
    }

    fn await_media(&mut self, ticket: HostTicket, value: Value) -> Result<(), AdapterError> {
        if let Some(result) = response(self.vm.heap(), value)? {
            return match result {
                Completion::Ready(value) => self.respond_ready(ticket, value),
                Completion::Error(error) => self.respond(ticket, HostResponse::Error(error)),
                Completion::ForwardFault(_) => unreachable!("media results store value or error"),
            };
        }
        self.fg.media.waits.reserve_one(self.vm.heap())?;
        let wait = ticket.wait_id();
        self.respond(ticket, HostResponse::Pending(wait))?;
        self.fg.media.waits.push_reserved((wait, value));
        Ok(())
    }

    pub(in crate::aside) fn control_media(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
        value: Value,
        command: crate::aside::activity::Command,
    ) -> Result<(), AdapterError> {
        use crate::aside::activity::Command;
        let command = match command {
            Command::Pause => MediaCommand::Pause,
            Command::Resume => MediaCommand::Resume,
            Command::Stop => MediaCommand::Stop,
            Command::Finish => MediaCommand::Finish,
            Command::Await => {
                return Err(AdapterError::Input(
                    "audio has no forced endpoint; use stop",
                ));
            }
        };
        self.apply_media_command(devices, ticket, value, command)
    }

    fn apply_media_command(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
        value: Value,
        command: MediaCommand,
    ) -> Result<(), AdapterError> {
        let seek = matches!(command, MediaCommand::Seek(_));
        if response(self.vm.heap(), value)?.is_none() {
            let id = playback_id(self.vm.heap(), value)?;
            if virtualize::is_virtual(id) {
                if self.fg.media.pending_terminals != 0
                    && self
                        .fg
                        .media
                        .virtual_live
                        .find(id)
                        .is_some_and(virtualize::VirtualLive::ended)
                {
                    return self.respond_ready(ticket, if seek { Value::NULL } else { value });
                }
                match self.fg.media.command_virtual(devices, id, command) {
                    Ok(Some(position)) => {
                        self.settle_source_cues(value)?;
                        publish_position(self.vm.heap_mut(), value, position)?;
                        self.settle_source_cues(value)?;
                    }
                    Ok(None) => (),
                    Err(error) => return self.media_error(ticket, &error),
                }
                return self.respond_ready(ticket, if seek { Value::NULL } else { value });
            }
            if self.fg.media.pending_terminals != 0
                && self
                    .fg
                    .media
                    .live
                    .iter()
                    .any(|live| live.id == id && live.ended())
            {
                return self.respond_ready(ticket, if seek { Value::NULL } else { value });
            }
            let backend = devices.as_deref_mut().expect("live media backend");
            let command = if self.story.jump_in_progress()
                && let Some(Live {
                    transport: Transport::Video { resume, .. },
                    ..
                }) = self.fg.media.live.iter_mut().find(|l| l.id == id)
                && matches!(command, MediaCommand::Resume | MediaCommand::Pause)
            {
                *resume = matches!(command, MediaCommand::Resume);
                MediaCommand::Pause
            } else {
                command
            };
            let stopping = matches!(command, MediaCommand::Stop | MediaCommand::FadeOut(_));
            if let Err(error) = backend.command(id, command) {
                return self.media_error(ticket, &error);
            }
            // A script can replace many sounds in a single turn. Release a
            // finished slot now and publish the result at the usual sample.
            if stopping
                && let Some(live) = self.fg.media.live.iter_mut().find(|l| l.id == id)
                && matches!(live.transport, Transport::Audio { .. })
            {
                startup::observe(self.vm.heap_mut(), value, backend, id)?;
                if live.collect(backend, self.story.jump_in_progress())? {
                    self.fg.media.pending_terminals += 1;
                    self.fg.media.retire_ducks(devices)?;
                }
            }
            if seek {
                self.settle_source_cues(value)?;
                let position = devices
                    .as_deref()
                    .expect("live media backend")
                    .position(id)
                    .ok_or(AdapterError::Input("media transport missing"))?;
                publish_position(self.vm.heap_mut(), value, position)?;
                if let Some(live) = self.fg.media.live.iter_mut().find(|live| live.id == id) {
                    live.latest_position = position;
                }
                self.settle_source_cues(value)?;
            }
        }
        self.respond_ready(ticket, if seek { Value::NULL } else { value })
    }

    fn start_media_cue(
        &mut self,
        ticket: HostTicket,
        source: Value,
        seconds: Value,
        started: bool,
    ) -> Result<(), AdapterError> {
        let seconds = seconds
            .as_float()
            .or_else(|| self.vm.heap().as_int(seconds).map(|value| value as f64))
            .filter(|value| value.is_finite() && *value >= 0.)
            .ok_or(AdapterError::Input(
                "media position target must be finite and nonnegative",
            ))?;
        let owner = self.activity_owner(ticket.task, Value::NULL)?;
        let heap = self.vm.heap_mut();
        let fields = heap.alloc_dict()?;
        let value = heap.alloc_host(
            fields,
            &[
                Value::int(if started { START_CUE_TAG } else { CUE_TAG }),
                source,
                Value::NULL,
                Value::int(0),
                Value::float(seconds),
                Value::NULL,
                owner,
            ],
            Some(&READONLY),
        )?;
        set_host_type(heap, value, "reel::types::MediaCue")?;
        if !settle_cue(heap, value)? {
            self.fg.media.cues.reserve_one(heap)?;
            let root = heap.add_root(self.fg.root_owner, RootKind::Host, value)?;
            self.fg.media.cues.push_reserved(root);
        }
        self.respond_ready(ticket, value)
    }
    fn playback_value(
        &mut self,
        position: Duration,
        owner_value: Value,
        target_value: Value,
        result: Value,
    ) -> Result<Value, AdapterError> {
        let heap = self.vm.heap_mut();
        let position = self.fg.media.keys.record(
            heap,
            &[("position", Value::float(position.as_secs_f64()))],
            &[],
        )?;
        let fields = heap.alloc_dict()?;
        let value = heap.alloc_host(
            fields,
            &[
                Value::int(TAG),
                Value::NULL,
                result,
                Value::int(0),
                position,
                target_value,
                owner_value,
                if target_value.tag() == ValueTag::Null {
                    Value::bool(false)
                } else {
                    Value::NULL
                },
            ],
            Some(&READONLY),
        )?;
        let playback_type = if target_value.tag() == ValueTag::Null {
            "reel::types::AudioPlayback"
        } else {
            "reel::types::Playback"
        };
        set_host_type(heap, value, playback_type)?;
        Ok(value)
    }
    fn start_media(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
        request: StartRequest,
        owner_value: Value,
        paused: bool,
    ) -> Result<(), AdapterError> {
        match self.admit_media(devices, ticket.task, request, owner_value, paused) {
            Ok(value) => self.respond_ready(ticket, value),
            Err(AdapterError::Asset(error)) => self.media_error(ticket, &error),
            Err(error) => Err(error),
        }
    }

    pub(in crate::aside) fn start_dialogue_voice(
        &mut self,
        devices: &mut MediaOutput,
        task: TaskId,
        owner: Value,
        request: AudioRequest,
    ) -> Result<Value, AdapterError> {
        if self.fg.story.replaying_past(self.jumping()) {
            let stopped = self.vm.heap_mut().alloc_string("Stopped")?;
            return self.playback_value(Duration::ZERO, Value::NULL, Value::NULL, stopped);
        }
        match self.admit_media(
            devices,
            task,
            StartRequest::Audio(request, None),
            owner,
            false,
        ) {
            Err(AdapterError::Asset(error)) => {
                let message = self.vm.heap_mut().alloc_string(&error)?;
                let value =
                    self.playback_value(Duration::ZERO, Value::NULL, Value::NULL, message)?;
                self.vm
                    .heap_mut()
                    .set_host_payload(value, Slot::Error as u32, Value::int(1))?;
                Ok(value)
            }
            admitted => admitted,
        }
    }

    pub(in crate::aside) fn stop_dialogue_voice(
        &mut self,
        devices: &mut MediaOutput,
        value: Value,
    ) -> Result<(), AdapterError> {
        if value.tag() == ValueTag::Null {
            return Ok(());
        }
        let id = self
            .vm
            .heap()
            .host_payload(value, Slot::Id as u32)?
            .as_int()
            .map(|id| MediaId(id as u64));
        if let Some(id) = id {
            if virtualize::is_virtual(id) {
                let _ = self.fg.media.command_virtual(devices, id, MediaCommand::Stop);
            } else if self
                .fg
                .media
                .live
                .iter()
                .any(|live| live.id == id && !live.ended())
            {
                devices
                    .as_deref_mut()
                    .expect("live media backend")
                    .command(id, MediaCommand::Stop)
                    .map_err(AdapterError::Asset)?;
            }
        }
        Ok(())
    }

    fn admit_media(
        &mut self,
        devices: &mut MediaOutput,
        task: TaskId,
        request: StartRequest,
        owner_value: Value,
        paused: bool,
    ) -> Result<Value, AdapterError> {
        let (start, target, group) = match &request {
            StartRequest::Audio(audio, _) => (audio.start_position, Value::NULL, Some(audio.group)),
            StartRequest::Video { request, node, .. } => (request.start_position, *node, None),
        };
        let value = self.playback_value(start, owner_value, target, Value::NULL)?;
        let seeking = self.jumping();
        let one_shot = matches!(&request,StartRequest::Audio(a,_) if a.group!=AudioGroup::Music && a.loop_region.is_none());
        let spec = LiveSpec {
            owner: self.fg.root_owner,
            value,
            latest_position: start,
            playback: self.fg.story.next_playback(group),
            one_shot,
        };
        if self.fg.story.replaying_past(seeking) {
            self.fg
                .media
                .start_virtual(devices, self.vm.heap_mut(), task, spec, request, paused)?;
            return Ok(value);
        }
        self.fg.media.start_live(
            devices,
            self.vm.heap_mut(),
            spec,
            |media, devices, heap| media.open(devices, heap, task, request, paused, seeking),
        )?;
        Ok(value)
    }
    pub(super) fn media_error(
        &mut self,
        ticket: HostTicket,
        error: &str,
    ) -> Result<(), AdapterError> {
        let value = self.vm.heap_mut().alloc_string(error)?;
        self.respond(
            ticket,
            HostResponse::Error(aside_vm::NewFault {
                value,
                code: aside_vm::FaultCode::core(crate::aside::FaultKind::InvalidState),
                cause: None,
            }),
        )
    }
}
