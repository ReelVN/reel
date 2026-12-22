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
        if let Some(work) = self.standard.dispatch(&mut self.vm, ticket, work)? {
            self.issued = None;
            return Ok(NativeDispatch::Ready { work });
        }
        let route = self.natives.route(ticket);
        let (kind, symbol) = match route {
            Route::Native(kind, contract) => (kind, contract.symbol.as_str()),
            Route::Stage(invoke) => {
                invoke(&mut self.stage, &mut self.vm, ticket)?;
                self.issued = None;
                return Ok(NativeDispatch::Ready { work: 1 });
            }
            Route::Configure(schema) => {
                let progress = stage::configure::runtime::dispatch(
                    &self.stage,
                    &mut self.vm,
                    ticket,
                    schema,
                    budget,
                )?;
                self.issued = None;
                return Ok(match progress {
                    stage::configure::runtime::Progress::Complete { work } => {
                        NativeDispatch::Ready { work }
                    }
                    stage::configure::runtime::Progress::Continue {
                        work,
                        required_work,
                    } => NativeDispatch::BudgetYield {
                        work,
                        required_work,
                    },
                });
            }
            Route::Unregistered => {
                return Err(AdapterError::Input("unregistered session native"));
            }
        };
        use Kind::*;
        if let Some(binding) = route.reading_wait()
            && let Some(progress) = self.resume_reading_point(session, ticket, binding, budget)?
        {
            return Ok(progress);
        }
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
                self.stage
                    .types
                    .mark(heap, value, "reel::types::LinearGradient")?;
                self.respond_ready(ticket, value)?;
            }
            InteractionAppearance => {
                let (args, heap) = self.vm.host_arguments_and_heap(ticket)?;
                let value = stage::interaction_appearance::create(heap, args, self.read_limit)?;
                self.stage
                    .types
                    .mark(heap, value, "reel::types::Appearance")?;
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
                self.stage
                    .types
                    .mark(self.vm.heap_mut(), value, "reel::types::Texture")?;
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
                self.stage
                    .types
                    .mark(self.vm.heap_mut(), value, "reel::types::Effect")?;
                self.respond_ready(ticket, value)?;
            }
            FragmentSampling => {
                return Err(AdapterError::Input(
                    "fragment sampling is evaluated inside a compiled effect",
                ));
            }
            Mask => {
                let (args, heap) = self.vm.host_arguments_and_heap(ticket)?;
                let value = masks::create(heap, &symbol[12..], args, self.read_limit)?;
                self.stage.types.mark(heap, value, "reel::types::Mask")?;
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
            Derive => {
                self.vm.respond_derive(ticket)?;
                self.issued = None;
            }
            Model => {
                let work = self.vm.respond_model(ticket, work)?;
                self.issued = None;
                return Ok(NativeDispatch::Ready { work });
            }
            GameConfigure => {
                self.configure_game(session, ticket)?;
                return Ok(NativeDispatch::Ready { work: 4 });
            }
            ActionCompose => {
                let kind = if symbol == "reel::sequence" {
                    activity::action::Kind::Sequence
                } else {
                    activity::action::Kind::Parallel
                };
                let work =
                    activity::action::compose(&mut self.vm, &self.stage.types, ticket, kind, work)?;
                self.issued = None;
                return Ok(NativeDispatch::Ready { work });
            }
            Scope => self.dispatch_scope(session, ticket, symbol)?,
            ExitScope(exit) => self.dispatch_scope_exit(ticket, exit)?,
            ScopeWait => self.dispatch_scope_wait(ticket)?,
            ScopeOverride => self.dispatch_scope_override(ticket)?,
            ScopeOffset => self.dispatch_scope_offset(ticket)?,
            ScopePrefetch => self.dispatch_scope_prefetch(ticket)?,
            OverrideRemove => self.dispatch_override_remove(ticket)?,
            ScopeAdd => self.dispatch_scope_add(ticket)?,
            ActionStart => {
                let args = self.vm.host_arguments(ticket)?;
                let [action, owner, paused] = [args[0], args[1], args[2]];
                let skip = (symbol != "reel::clock").then(|| (args[3], session.reading_id));
                let owner = if owner.tag() == aside_vm::ValueTag::Null {
                    self.default_activity_owner(ticket.task)?
                } else {
                    owner
                };
                let launch = activity::Launch {
                    await_native: self.natives.activity_await,
                    describe: |heap: &mut aside_vm::Heap| match symbol {
                        "reel::action::run" => Ok(action),
                        "reel::clock" => activity::action::clock(heap, action),
                        _ => activity::action::delay(heap, action),
                    },
                    owner,
                    paused,
                    skip,
                };
                let (done, work) = self.activities.run(
                    &mut self.vm,
                    &self.stage,
                    self.root_owner,
                    ticket,
                    launch,
                    work,
                )?;
                if !done {
                    return Ok(NativeDispatch::Decoding { work });
                }
                self.issued = None;
                return Ok(NativeDispatch::Ready { work });
            }
            WarpField => {
                stage::warp::sample_field(&mut self.vm, ticket)?;
                self.issued = None;
            }
            ActionConstruct => {
                let (args, heap) = self.vm.host_arguments_and_heap(ticket)?;
                let mut work = 1;
                let value = match symbol {
                    "reel::delay" => activity::action::delay(heap, args[0])?,
                    "reel::motion" | "reel::keyframes" | "reel::blend_pose" | "reel::spring" => {
                        work = activity::action::motion::required_work(heap, symbol, args)?;
                        if budget.with_minimum(work) < work {
                            return Ok(NativeDispatch::BudgetYield {
                                work: 0,
                                required_work: work,
                            });
                        }
                        activity::action::motion::build(
                            heap,
                            &self.stage,
                            args,
                            symbol,
                            self.read_limit,
                        )?
                    }
                    "reel::tween" => {
                        activity::action::tween(heap, &self.stage, args, self.read_limit)?
                    }
                    "reel::repeat" => activity::action::repeat(heap, args[0], args[1])?,
                    _ => unreachable!("registered activity constructor"),
                };
                self.stage.types.mark(heap, value, "reel::types::Action")?;
                self.respond_ready(ticket, value)?;
                return Ok(NativeDispatch::Ready { work });
            }
            Emit => return self.dispatch_emit(ticket, budget),
            ClockNext => {
                Self::check_wait_context(ticket)?;
                self.activities.next_tick(&mut self.vm, ticket)?;
                self.issued = None;
            }
            ActivityControl(command) => {
                let target = self.vm.host_arguments(ticket)?[0];
                if results::kind(self.vm.heap(), target).ok() == Some(results::Kind::Particle) {
                    self.control_particles(ticket, target, command)?;
                } else if media::is_media(self.vm.heap(), target) {
                    self.control_media(ticket, target, command)?;
                } else {
                    if command == activity::Command::Await {
                        Self::check_wait_context(ticket)?;
                    }
                    let (done, work) = self.activities.command(
                        &mut self.vm,
                        &self.stage,
                        self.root_owner,
                        ticket,
                        command,
                        work,
                    )?;
                    if !done {
                        return Ok(NativeDispatch::Decoding { work });
                    }
                    self.issued = None;
                    return Ok(NativeDispatch::Ready { work });
                }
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
            TextInput => {
                let name = symbol.rsplit("::").next().unwrap();
                let (progress, change) = stage::text_input::dispatch(
                    &mut self.stage,
                    &mut self.vm,
                    ticket,
                    name,
                    budget,
                )?;
                self.issued = None;
                if let Some((node, target, closure, value)) = change {
                    self.start_text_callback(session, node, target, closure, value)?;
                }
                return Ok(progress);
            }
        }
        Ok(NativeDispatch::Ready { work: 1 })
    }

    pub(super) fn dispatch_choose(
        &mut self,
        session: &mut Session,
        ticket: HostTicket,
        budget: u32,
    ) -> Result<NativeDispatch, AdapterError> {
        self.check_story_wait(session, ticket)?;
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
        match reader.step(self.vm.heap_mut(), budget) {
            Ok((false, work)) => {
                self.choice_reader = Some(reader);
                Ok(NativeDispatch::Decoding { work })
            }
            Ok((true, work)) => {
                let result = self.publish_choice(session, ticket, &reader.rows);
                reader.release(self.vm.heap_mut())?;
                result.map(|interaction| NativeDispatch::Published { interaction, work })
            }
            Err(error) => {
                reader.release(self.vm.heap_mut())?;
                Err(error)
            }
        }
    }
}
