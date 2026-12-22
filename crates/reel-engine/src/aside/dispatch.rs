//! Native operation dispatch and source diagnostics.
mod routes;

use self::routes::Route;
pub(super) use self::routes::{Bindings, Kind, ReadingWait, resolve, story_call};
use super::*;

aside_host::native_documentation! {
    pub(super) fn documentation {
        /// Write a line to the host's diagnostic console, when available.
        /// Use string interpolation to include values, such as `log(f"score={score}")`.
        "reel::log";
    }
}

impl SessionVm {
    pub fn dispatch(
        &mut self,
        session: &mut Session,
        ticket: HostTicket,
        locale: &str,
        budget: NativeBudget,
    ) -> Result<NativeDispatch, AdapterError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::HostCall);
        let work = budget.work();
        self.check_ticket(session, ticket)?;
        let route = self.natives.route(ticket);
        if let Some(binding) = route.reading_wait()
            && let Some(progress) = self.resume_reading_point(session, ticket, binding, budget)?
        {
            return Ok(progress);
        }
        let call = NativeCall {
            vm: &mut self.vm,
            ticket,
            issued: &mut self.issued,
        };
        let (kind, symbol) = match route {
            Route::Native(kind, contract) => (kind, contract.symbol.as_str()),
            Route::Stage(invoke) => {
                call.deliver(|vm, ticket| invoke(&mut self.stage, vm, ticket))?;
                return Ok(NativeDispatch::Ready { work: 1 });
            }
            Route::Configure(schema) => {
                return call.deliver(|vm, ticket| {
                    stage::configure::runtime::dispatch(&self.stage, vm, ticket, schema, budget)
                });
            }
            Route::Standard => {
                let work = call.deliver(|vm, ticket| {
                    self.standard
                        .dispatch(vm, ticket, work)?
                        .ok_or(AdapterError::Input("unregistered session native"))
                })?;
                return Ok(NativeDispatch::Ready { work });
            }
        };
        use Kind::*;
        // Multi-step and variable-cost operations return their own progress.
        match kind {
            RunFlow => return self.dispatch_run_flow(session, ticket, budget),
            Scrollbar | StageConstruct => {
                let scrollbar = matches!(kind, Scrollbar);
                if scrollbar && work < 5 {
                    return Ok(NativeDispatch::BudgetYield {
                        work: 0,
                        required_work: 5,
                    });
                }
                let origin = self.stage_origin(ticket);
                let (args, heap) = self.vm.host_arguments_and_heap(ticket)?;
                let work = if scrollbar { 5 } else { args.len() as u32 };
                let value = self.stage.dispatch(
                    heap,
                    self.root_owner,
                    symbol,
                    args,
                    self.read_limit,
                    origin,
                )?;
                self.respond_ready(ticket, value)?;
                return Ok(NativeDispatch::Ready { work });
            }
            ScrollbarOffset => {
                let args = self.vm.host_arguments(ticket)?;
                let (bar, amount) = (args[0], stage::number(args[1])?);
                let value = self.stage.scrollbar_offset(
                    self.vm.heap_mut(),
                    bar,
                    amount,
                    symbol.ends_with("scroll_by"),
                )?;
                self.respond_ready(ticket, value)?;
            }
            Pages => return self.dispatch_pages(session, ticket, symbol, budget),
            GameStart => {
                let value = self.vm.host_arguments(ticket)?[0];
                let entry = self.vm.unbound_function(value)?;
                source::validate_entry(self.vm.program(), entry)
                    .map_err(|_| AdapterError::Input("game.start requires an ordinary function with no captures or required parameters"))?;
                self.respond_ready(ticket, Value::NULL)?;
                self.start_requested = Some(entry);
            }
            Capture => self.dispatch_capture(ticket)?,
            Transition => self.dispatch_transition(session, ticket)?,
            InputHints => self.dispatch_input_hints(ticket)?,
            Window => self.dispatch_window(ticket, symbol)?,
            AssetRead => self.dispatch_asset_read(ticket)?,
            AssetPrefetch => self.dispatch_asset_prefetch(ticket)?,
            SaveAvailability => return self.dispatch_save_availability(ticket, budget),
            HistorySave => return self.dispatch_history_save(session, ticket, symbol),
            Save => return self.dispatch_save(session, ticket, symbol, work),
            Persistent => return self.dispatch_persistent(ticket, symbol, work),
            GameExit => {
                self.respond_ready(ticket, Value::NULL)?;
                self.exit_requested = true;
            }
            LinearGradient => {
                let (args, heap) = self.vm.host_arguments_and_heap(ticket)?;
                let value = gradients::create(heap, args, self.read_limit)?;
                set_host_type(heap, value, "reel::types::LinearGradient")?;
                self.respond_ready(ticket, value)?;
            }
            InteractionAppearance => {
                let (args, heap) = self.vm.host_arguments_and_heap(ticket)?;
                let value = stage::interaction_appearance::create(heap, args, self.read_limit)?;
                set_host_type(heap, value, "reel::types::Appearance")?;
                self.respond_ready(ticket, value)?;
            }
            ImageSkin => {
                let (args, heap) = self.vm.host_arguments_and_heap(ticket)?;
                let value = stage::image_skin::create(&self.stage, heap, args)?;
                self.respond_ready(ticket, value)?;
            }
            Texture => {
                let path = self.vm.host_arguments(ticket)?[0];
                let value = effects::create_texture(self.vm.heap_mut(), path, self.read_limit)?;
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
                    self.stage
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
                let value = masks::create(heap, constructor, args, self.read_limit)?;
                set_host_type(heap, value, "reel::types::Mask")?;
                self.respond_ready(ticket, value)?;
            }
            Rich => {
                let args = self.vm.host_arguments(ticket)?;
                let left = args[0];
                let created = if symbol == "reel::rich_concat" {
                    let right = args[1];
                    rich_text::concat(self.vm.heap_mut(), [left, right], self.read_limit)
                } else {
                    rich_text::create(self.vm.heap_mut(), left, self.read_limit)
                };
                let response = match created {
                    Ok(value) => HostResponse::Ready(value),
                    Err(AdapterError::Markup(error)) => {
                        let value = text::alloc_string(
                            self.vm.heap_mut(),
                            &error.to_string(),
                            self.read_limit,
                        )?;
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
                let source = text::read_string(self.vm.heap(), input, self.read_limit)?;
                let value = text::alloc_string(
                    self.vm.heap_mut(),
                    &source.replace('[', "[["),
                    self.read_limit,
                )?;
                self.respond_ready(ticket, value)?;
            }
            Log => {
                use std::io::Write;
                let value = self.vm.host_arguments(ticket)?[0];
                let text = text::read_string(self.vm.heap(), value, self.read_limit)?;
                let _ = writeln!(std::io::stderr().lock(), "{text}");
                self.respond_ready(ticket, Value::NULL)?;
            }
            Localization => {
                if symbol != "reel::localization::locale" && symbol != "reel::tr" {
                    Self::check_wait_context(ticket)?;
                }
                self.dispatch_localization(ticket, symbol)?;
            }
            AudioPlay => self.play_audio(session, ticket)?,
            VideoPlay => self.play_video(ticket)?,
            AudioDuck => self.duck_audio(ticket)?,
            AudioGroupVolume => self.audio_group_volume(ticket)?,
            PlaybackLevel => self.playback_level(ticket)?,
            Playback(call) => self.dispatch_playback(ticket, call)?,
            Narrative => self.dispatch_narrative(session, ticket, symbol)?,
            View => self.dispatch_view(ticket)?,
            When => self.dispatch_when(ticket)?,
            EvaluateWhen => self.evaluate_condition(ticket)?,
            Result(command) => self.dispatch_result(session, ticket, command)?,
            ListScrollTo => self.dispatch_list_scroll_to(ticket)?,
            Geometry => self.dispatch_geometry(ticket)?,
            ScrollReveal => self.dispatch_scroll_reveal(ticket)?,
            List => return self.dispatch_list(ticket, budget),
            LayeredImage => {
                let work = self.dispatch_layered_image(ticket)?;
                return Ok(NativeDispatch::Ready { work });
            }
            Derive => call.deliver(Vm::respond_derive)?,
            Model => {
                let work = call.deliver(|vm, ticket| vm.respond_model(ticket, work))?;
                return Ok(NativeDispatch::Ready { work });
            }
            GameConfigure => {
                self.configure_game(session, ticket)?;
                return Ok(NativeDispatch::Ready { work: 4 });
            }
            Scope => self.dispatch_scope(session, ticket, symbol)?,
            ExitScope(exit) => self.dispatch_scope_exit(ticket, exit)?,
            ScopeWait => self.dispatch_scope_wait(ticket)?,
            ScopeOverride => self.dispatch_scope_override(ticket)?,
            ScopeOffset => self.dispatch_scope_offset(ticket)?,
            ScopePrefetch => self.dispatch_scope_prefetch(ticket)?,
            OverrideRemove => self.dispatch_override_remove(ticket)?,
            ScopeAdd => self.dispatch_scope_add(ticket)?,
            Activity(request) => return self.dispatch_activity(session, ticket, request, work),
            WarpField => call.deliver(stage::warp::sample_field)?,
            ActionCompose(kind) => {
                let work =
                    call.deliver(|vm, ticket| activity::action::compose(vm, ticket, kind, work))?;
                return Ok(NativeDispatch::Ready { work });
            }
            ActionConstruct(constructor) => {
                return activity::action::construct(
                    call,
                    &self.stage,
                    constructor,
                    symbol,
                    self.read_limit,
                    budget,
                );
            }
            Emit => return self.dispatch_emit(ticket, budget),
            ClockNext => {
                Self::check_wait_context(ticket)?;
                call.deliver(|vm, ticket| self.activities.next_tick(vm, ticket))?;
            }
            Character => self.character(ticket)?,
            CharacterLine => self.character_line(ticket)?,
            CharacterSpeak => return self.character_speak(session, ticket, locale, budget),
            Speech(command) => return self.dispatch_speech(session, ticket, command, budget),
            Unbind => {
                let reference = self.vm.host_arguments(ticket)?[0];
                let value = self.vm.heap_mut().unbind_property(reference)?;
                self.respond_ready(ticket, value)?;
            }
            Say => return self.dispatch_say(session, ticket, locale, budget),
            HistoryRecord => return self.record_history(session, ticket, locale, budget),
            ReplayVoice => return self.replay_dialogue_voice(ticket),
            Narrator => {
                self.check_story_wait_context(ticket)?;
                return self.publish_narrator(session, ticket, locale, budget);
            }
            Choose => return self.dispatch_choose(session, ticket, work),
            TextInput(command) => {
                let (progress, change) =
                    stage::text_input::dispatch(&mut self.stage, call, command, budget)?;
                if let Some((node, target, closure, value)) = change {
                    self.start_text_callback(session, node, target, closure, value)?;
                }
                return Ok(progress);
            }
        }
        Ok(NativeDispatch::Ready { work: 1 })
    }

    fn dispatch_activity(
        &mut self,
        session: &Session,
        ticket: HostTicket,
        request: activity::Request,
        work: u32,
    ) -> Result<NativeDispatch, AdapterError> {
        if !self.activities.native_pending() {
            let args = self.vm.host_arguments(ticket)?;
            match request {
                activity::Request::Start(start) => {
                    let [source, owner, paused] = [args[0], args[1], args[2]];
                    let skip = (!matches!(start, activity::Start::Clock))
                        .then(|| (args[3], session.reading_id));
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
                        await_native: self.natives.activity_await,
                    };
                    self.activities.begin_run(
                        &mut self.vm,
                        &self.stage,
                        self.root_owner,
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
                        self.control_media(ticket, target, command)?;
                        return Ok(NativeDispatch::Ready { work: 1 });
                    }
                    if command == activity::Command::Await {
                        Self::check_wait_context(ticket)?;
                    }
                    self.activities.begin_command(
                        &mut self.vm,
                        self.root_owner,
                        ticket.task,
                        target,
                        command,
                    )?;
                }
            }
        }
        let call = NativeCall {
            vm: &mut self.vm,
            ticket,
            issued: &mut self.issued,
        };
        self.activities
            .advance_native(call, &self.stage, self.root_owner, work)
    }

    fn dispatch_choose(
        &mut self,
        session: &mut Session,
        ticket: HostTicket,
        budget: u32,
    ) -> Result<NativeDispatch, AdapterError> {
        self.check_story_wait_context(ticket)?;
        let mut reader = if let Some(reader) = self.choice_reader.take() {
            reader
        } else {
            let args = self.vm.host_arguments(ticket)?;
            let [options] = args else {
                return Err(AdapterError::Input("choose arity"));
            };
            let options = *options; // end the VM argument borrow before root insertion
            choice::ChoiceReader::new(self.vm.heap_mut(), options, self.root_owner)?
        };
        let result = match reader.step(self.vm.heap_mut(), budget) {
            Ok((false, work)) => {
                self.choice_reader = Some(reader);
                return Ok(NativeDispatch::Decoding { work });
            }
            Ok((true, work)) => self
                .publish_choice(session, ticket, &reader.rows)
                .map(|interaction| NativeDispatch::Published { interaction, work }),
            Err(error) => Err(error),
        };
        reader.release(self.vm.heap_mut())?;
        result
    }
}
