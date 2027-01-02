//! Native operation dispatch and source diagnostics.
mod routes;

pub(super) use self::routes::{Bindings, Kind, Route, resolve};
use super::*;

impl Session {
    /// Execute one native operation or report its next indivisible grant.
    /// Retry a budget yield through the ticket returned by the next VM step.
    pub(super) fn dispatch(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
        locale: &str,
        budget: NativeBudget,
    ) -> Result<NativeDispatch, AdapterError> {
        let result = self.dispatch_inner(devices, ticket, locale, budget)?;
        if matches!(result, NativeDispatch::Published { .. }) && !self.jumping() {
            self.maybe_capture_checkpoint();
        }
        Ok(result)
    }

    fn dispatch_inner(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
        locale: &str,
        budget: NativeBudget,
    ) -> Result<NativeDispatch, AdapterError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::HostCall);
        let work = budget.with_minimum(1);
        let argument_count = self.check_ticket(ticket)?.len() as u32;
        let binding = self.natives.binding(ticket);
        if self.gate_story_call(devices, ticket, binding)? {
            return Ok(NativeDispatch::Ready { work: 1 });
        }
        let mut call = self.fg.scheduler.native_call(&mut self.vm, ticket);
        let (kind, symbol) = match binding.invoke {
            Route::Native(kind) => (kind, binding.contract.symbol.as_str()),
            Route::Configure(schema) => {
                return call.deliver(|vm, ticket| {
                    stage::configure::runtime::dispatch(&self.fg.stage, vm, ticket, schema, budget)
                });
            }
            _ if work == 0 => return Ok(NativeDispatch::need_work(1)),
            Route::Stage(_) | Route::Standard(_) => {
                let (work, response) = match binding.invoke {
                    Route::Stage(invoke) => (
                        1,
                        invoke(&mut self.fg.stage, call.vm, ticket)?.map(HostResponse::Ready),
                    ),
                    Route::Standard(handler) => handler.invoke(call.vm, ticket, work)?,
                    _ => unreachable!(),
                };
                if let Some(response) = response {
                    self.respond(ticket, response)?;
                } else {
                    call.deliver(|_, _| Ok::<_, VmError>(()))?;
                }
                return Ok(NativeDispatch::Ready { work });
            }
        };
        use Kind::*;
        match kind {
            // These handlers determine admission from their own continuation.
            StoryPlay | StoryConfigure | StoryRecord | StorySite | AllowSave | AllowRollback => {
                return self.dispatch_story(ticket, kind);
            }
            Pages(command) => return self.dispatch_pages(ticket, command, budget),
            SaveAvailability => return self.dispatch_save_availability(ticket, budget),
            List => return self.dispatch_list(ticket, budget),
            ActionConstruct(constructor) => {
                return activity::action::construct(call, &self.fg.stage, constructor, budget);
            }
            Emit => return self.dispatch_emit(ticket, budget),
            CharacterSpeak => return self.character_speak(devices, ticket, locale, budget),
            Speech(command) => return self.dispatch_speech(devices, ticket, command, budget),
            Say => return self.dispatch_say(devices, ticket, locale, budget),
            HistoryRecord => return self.record_history(ticket, locale, budget),
            Narrator => {
                self.check_story_wait_context(ticket)?;
                return self.publish_narrator(devices, ticket, locale, budget);
            }
            TextInput(command) => {
                let (progress, change) =
                    stage::text_input::dispatch(&mut self.fg.stage, call, command, budget)?;
                if let Some((node, target, closure, value)) = change {
                    self.start_text_callback(node, target, closure, value)?;
                }
                return Ok(progress);
            }
            StageConstruct(shape) => {
                let cost = match shape {
                    stage::shape::Shape::ScrollBar => 5,
                    stage::shape::Shape::ImageStrip => {
                        let sources = self.vm.host_arguments(ticket)?[0];
                        argument_count.saturating_add(self.vm.heap().info(sources)?.len)
                    }
                    _ => argument_count,
                };
                return budget.run_atomic(cost, || {
                    let origin = self.stage_origin(ticket);
                    let (args, heap) = self.vm.host_arguments_and_heap(ticket)?;
                    let value = if shape == stage::shape::Shape::ScrollBar {
                        self.fg.stage.create_scrollbar(heap, args, origin)?
                    } else {
                        self.fg.stage.create(heap, shape, args, origin)?
                    };
                    self.respond_ready(ticket, value)
                });
            }
            GameConfigure => return budget.run_atomic(4, || self.configure_game(ticket)),
            LayeredImage => return self.dispatch_layered_image(ticket, budget),
            // Require a positive grant for the remaining handlers before
            // creating readers, issuing resources or consuming the ticket.
            _ if work == 0 => return Ok(NativeDispatch::need_work(1)),
            Unbind => {
                let reference = self.vm.host_arguments(ticket)?[0];
                let value = self.vm.heap_mut().unbind_property(reference)?;
                self.respond_ready(ticket, value)?;
            }
            StageReplace => {
                let node = self.vm.host_arguments(ticket)?[0];
                self.fg.stage
                    .replace(self.vm.heap_mut(), self.fg.root_owner, node)?;
                self.respond_ready(ticket, Value::NULL)?;
            }
            ScrollbarOffset { relative } => {
                let args = self.vm.host_arguments(ticket)?;
                let (bar, amount) = (args[0], stage::number(self.vm.heap(), args[1])?);
                let value =
                    self.fg.stage
                        .scrollbar_offset(self.vm.heap_mut(), bar, amount, relative)?;
                self.respond_ready(ticket, value)?;
            }
            GameStart => {
                let value = self.vm.host_arguments(ticket)?[0];
                let entry = self.vm.unbound_function(value)?;
                source::validate_entry(self.vm.program(), entry)
                    .map_err(|_| AdapterError::Input("game.start requires an ordinary function with no captures or required parameters"))?;
                self.fg.scheduler.request_command(
                    &mut self.vm,
                    ticket,
                    scheduler::Command::Start(entry),
                )?;
            }
            Capture => self.dispatch_capture(ticket)?,
            Transition => self.dispatch_transition(ticket)?,
            InputHints => self.dispatch_input_hints(ticket)?,
            Window => self.dispatch_window(ticket, symbol)?,
            AssetRead => self.dispatch_asset_read(ticket)?,
            HistorySave => return self.dispatch_history_save(ticket, symbol),
            Save => return self.dispatch_save(ticket, symbol, work),
            Persistent => return self.dispatch_persistent(ticket, symbol, work),
            GameExit => {
                self.fg.scheduler
                    .request_command(&mut self.vm, ticket, scheduler::Command::Exit)?
            }
            LinearGradient => {
                let (args, heap) = self.vm.host_arguments_and_heap(ticket)?;
                let value = gradients::create(heap, args)?;
                set_host_type(heap, value, "reel::types::LinearGradient")?;
                self.respond_ready(ticket, value)?;
            }
            InteractionAppearance => {
                let (args, heap) = self.vm.host_arguments_and_heap(ticket)?;
                let value = stage::interaction_appearance::create(heap, args)?;
                set_host_type(heap, value, "reel::types::Appearance")?;
                self.respond_ready(ticket, value)?;
            }
            ImageSkin => {
                let (args, heap) = self.vm.host_arguments_and_heap(ticket)?;
                let value = stage::image_skin::create(&self.fg.stage, heap, args)?;
                self.respond_ready(ticket, value)?;
            }
            Texture => {
                let path = self.vm.host_arguments(ticket)?[0];
                let value = effects::create_texture(self.vm.heap_mut(), path)?;
                set_host_type(self.vm.heap_mut(), value, "reel::types::Texture")?;
                self.respond_ready(ticket, value)?;
            }
            TextureSampling => {
                return Err(AdapterError::Input(
                    "texture sampling is evaluated inside a compiled effect",
                ));
            }
            Effect => {
                let args = self.vm.host_arguments(ticket)?;
                let function = self.vm.unbound_function(args[0])?;
                let parameters = args[1];
                let definition =
                    self.fg.stage
                        .effect_products
                        .get(function)
                        .ok_or(AdapterError::Input(
                            "effect function has no compiled definition",
                        ))?;
                let value = effects::create(self.vm.heap_mut(), function, definition, parameters)?;
                set_host_type(self.vm.heap_mut(), value, "reel::types::Effect")?;
                self.respond_ready(ticket, value)?;
            }
            FragmentSampling => {
                return Err(AdapterError::Input(
                    "fragment sampling is evaluated inside a compiled effect",
                ));
            }
            Mask(constructor) => {
                let (args, heap) = self.vm.host_arguments_and_heap(ticket)?;
                let value = masks::create(heap, constructor, args)?;
                set_host_type(heap, value, "reel::types::Mask")?;
                self.respond_ready(ticket, value)?;
            }
            Rich => {
                let args = self.vm.host_arguments(ticket)?;
                let left = args[0];
                let created = if symbol == "reel::rich_concat" {
                    let right = args[1];
                    rich_text::concat(self.vm.heap_mut(), [left, right])
                } else {
                    rich_text::create(self.vm.heap_mut(), left)
                };
                let response = match created {
                    Ok(value) => HostResponse::Ready(value),
                    Err(AdapterError::Markup(error)) => {
                        let value = self.vm.heap_mut().alloc_string(&error.to_string())?;
                        HostResponse::Error(aside_vm::NewFault {
                            value,
                            code: aside_vm::FaultCode::core(FaultKind::Type),
                            cause: None,
                        })
                    }
                    Err(error) => return Err(error),
                };
                self.respond(ticket, response)?;
            }
            RichEscape => {
                let input = self.vm.host_arguments(ticket)?[0];
                let source = text::read_string(self.vm.heap(), input)?;
                let value = self
                    .vm
                    .heap_mut()
                    .alloc_string(&source.replace('[', "[["))?;
                self.respond_ready(ticket, value)?;
            }
            Log => {
                use std::io::Write;
                let value = self.vm.host_arguments(ticket)?[0];
                let text = text::read_string(self.vm.heap(), value)?;
                let _ = writeln!(std::io::stderr().lock(), "{text}");
                self.respond_ready(ticket, Value::NULL)?;
            }
            Localization => self.dispatch_localization(ticket)?,
            AudioPlay => self.play_audio(devices, ticket)?,
            VideoPlay => self.play_video(devices, ticket)?,
            AudioDuck => self.duck_audio(devices, ticket)?,
            AudioGroupVolume => self.audio_group_volume(devices, ticket)?,
            PlaybackLevel => self.playback_level(devices, ticket)?,
            Playback(call) => self.dispatch_playback(devices, ticket, call)?,
            Narrative(command) => self.dispatch_narrative(ticket, command)?,
            View => self.dispatch_view(ticket)?,
            When => self.dispatch_when(ticket)?,
            EvaluateWhen => self.evaluate_condition(ticket)?,
            Result(command) => self.dispatch_result(ticket, command)?,
            ListScrollTo => self.dispatch_list_scroll_to(ticket)?,
            Geometry => self.dispatch_geometry(ticket)?,
            ScrollReveal => self.dispatch_scroll_reveal(ticket)?,
            Derive => {
                let work = call.deliver(Vm::respond_derive)?;
                return Ok(NativeDispatch::Ready { work });
            }
            Model => {
                let work = call.deliver(|vm, ticket| vm.respond_model(ticket, work))?;
                return Ok(NativeDispatch::Ready { work });
            }
            Scope => self.dispatch_scope(ticket, symbol)?,
            ExitScope(exit) => self.dispatch_scope_exit(ticket, exit)?,
            ScopeWait => self.dispatch_scope_wait(ticket)?,
            ScopeOverride => self.dispatch_scope_override(ticket)?,
            ScopeOffset => self.dispatch_scope_offset(ticket)?,
            OverrideRemove => self.dispatch_override_remove(ticket)?,
            ScopeAdd => self.dispatch_scope_add(ticket)?,
            Activity(request) => return self.dispatch_activity(devices, ticket, request, work),
            WarpField => call.deliver(stage::warp::sample_field)?,
            ActionCompose(kind) => {
                let work =
                    call.deliver(|vm, ticket| activity::action::compose(vm, ticket, kind, work))?;
                return Ok(NativeDispatch::Ready { work });
            }
            ClockNext => {
                Self::check_wait_context(ticket)?;
                let response = self.fg.activities.next_tick(&self.vm, ticket)?;
                self.respond(ticket, response)?;
            }
            Character => self.character(ticket)?,
            CharacterLine => self.character_line(ticket)?,
            ReplayVoice => return self.replay_dialogue_voice(devices, ticket),
            Choose => return self.dispatch_choose(devices, ticket, work),
        }
        Ok(NativeDispatch::Ready { work: 1 })
    }

    fn dispatch_activity(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
        request: activity::Request,
        work: u32,
    ) -> Result<NativeDispatch, AdapterError> {
        if !self.fg.activities.native_pending() {
            let args = self.vm.host_arguments(ticket)?;
            match request {
                activity::Request::Start(start) => {
                    let [source, owner, paused] = [args[0], args[1], args[2]];
                    let skip = (!matches!(start, activity::Start::Clock))
                        .then(|| (args[3], self.reading.fg.reading_id));
                    let owner = if owner.tag() == aside_vm::ValueTag::Null {
                        self.default_activity_owner(ticket.task)?
                    } else {
                        owner
                    };
                    let launch = activity::Launch {
                        start,
                        source,
                        owner,
                        paused,
                        skip,
                        force_finish: self.fg.story.replaying_past(self.jumping()),
                    };
                    self.fg.activities.begin_run(
                        self.vm.heap_mut(),
                        &self.fg.stage,
                        self.fg.root_owner,
                        ticket.task,
                        launch,
                    )?;
                }
                activity::Request::Control(command) => {
                    let target = args[0];
                    if results::kind(self.vm.heap(), target).ok() == Some(results::Kind::Particle) {
                        self.control_particles(ticket, target, command)?;
                        return Ok(NativeDispatch::Ready { work: 1 });
                    }
                    if media::is_media(self.vm.heap(), target) {
                        self.control_media(devices, ticket, target, command)?;
                        return Ok(NativeDispatch::Ready { work: 1 });
                    }
                    if command == activity::Command::Await {
                        Self::check_wait_context(ticket)?;
                    }
                    let seeking = self.story.jump_in_progress();
                    let replay = if self.fg.story.replaying_past(seeking) {
                        activity::ReplayMode::ReplayingPast
                    } else if seeking {
                        activity::ReplayMode::Seeking
                    } else {
                        activity::ReplayMode::Live
                    };
                    self.fg.activities.begin_command(
                        self.vm.heap_mut(),
                        self.fg.root_owner,
                        ticket.task,
                        target,
                        command,
                        replay,
                    )?;
                }
            }
        }
        let call = self.fg.scheduler.native_call(&mut self.vm, ticket);
        self.fg.activities
            .advance_native(call, &self.fg.stage, self.fg.root_owner, work)
    }
}
