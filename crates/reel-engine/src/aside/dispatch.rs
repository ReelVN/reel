//! Native operation dispatch and source diagnostics.
mod routes;

use self::routes::Kind;
pub(super) use self::routes::{Route, resolve};
use super::*;
use smallvec::SmallVec;

type HostArgs = SmallVec<[Value; 16]>;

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
        let route = self.dispatch_routes[ticket.native.index()];
        let (kind, symbol) = match route {
            Route::Native(kind, contract) => (kind, contract.symbol.as_str()),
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
        if !matches!(kind, PlaybackPosition)
            && let Some(progress) = self.resume_reading_point(session, ticket, symbol, budget)?
        {
            return Ok(progress);
        }
        match kind {
            RunFlow => self.dispatch_run_flow(session, ticket, budget),
            Scrollbar => {
                if work < 5 {
                    return Ok(NativeDispatch::BudgetYield {
                        work: 0,
                        required_work: 5,
                    });
                }
                let args = HostArgs::from_slice(self.vm.host_arguments(ticket)?);
                let origin = self.stage_origin(ticket);
                let value = self.stage.dispatch(
                    &mut self.vm,
                    self.root_owner,
                    symbol,
                    &args,
                    self.read_limit,
                    origin,
                )?;
                self.vm.respond(ticket, HostResponse::Ready(value))?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work: 5 })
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
                self.vm.respond(ticket, HostResponse::Ready(value))?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            Pages => self.dispatch_pages(session, ticket, symbol, budget),
            GameStart => {
                let value = self.vm.host_arguments(ticket)?[0];
                let entry = self.vm.unbound_function(value)?;
                source::validate_entry(self.vm.program(), entry)
                    .map_err(|_| AdapterError::Input("game.start requires an ordinary function with no captures or required parameters"))?;
                self.vm.respond(ticket, HostResponse::Ready(Value::NULL))?;
                self.issued = None;
                self.start_requested = Some(entry);
                Ok(NativeDispatch::Ready { work: 1 })
            }
            Capture => {
                self.dispatch_capture(ticket)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            Transition => {
                self.dispatch_transition(session, ticket)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            InputHints => {
                self.dispatch_input_hints(ticket)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            Window => {
                self.dispatch_window(ticket, symbol)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            AssetRead => {
                self.dispatch_asset_read(ticket)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            AssetPrefetch => {
                self.dispatch_asset_prefetch(ticket)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            SaveAvailability => self.dispatch_save_availability(ticket, budget),
            HistorySave => self.dispatch_history_save(session, ticket, symbol),
            Save => self.dispatch_save(session, ticket, symbol, work),
            Persistent => self.dispatch_persistent(ticket, symbol, work),
            GameExit => {
                self.vm.respond(ticket, HostResponse::Ready(Value::NULL))?;
                self.issued = None;
                self.exit_requested = true;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            LinearGradient => {
                let args = HostArgs::from_slice(self.vm.host_arguments(ticket)?);
                let value = gradients::create(self.vm.heap_mut(), &args, self.read_limit)?;
                self.stage
                    .types
                    .mark(self.vm.heap_mut(), value, "reel::types::LinearGradient")?;
                self.vm.respond(ticket, HostResponse::Ready(value))?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            InteractionAppearance => {
                let args = HostArgs::from_slice(self.vm.host_arguments(ticket)?);
                let value = stage::interaction_appearance::create(
                    self.vm.heap_mut(),
                    &args,
                    self.read_limit,
                )?;
                self.stage
                    .types
                    .mark(self.vm.heap_mut(), value, "reel::types::Appearance")?;
                self.vm.respond(ticket, HostResponse::Ready(value))?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            ImageSkin => {
                let args = HostArgs::from_slice(self.vm.host_arguments(ticket)?);
                let value = stage::image_skin::create(&self.stage, self.vm.heap_mut(), &args)?;
                self.vm.respond(ticket, HostResponse::Ready(value))?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            Texture => {
                let path = self.vm.host_arguments(ticket)?[0];
                let value = effects::create_texture(self.vm.heap_mut(), path, self.read_limit)?;
                self.stage
                    .types
                    .mark(self.vm.heap_mut(), value, "reel::types::Texture")?;
                self.vm.respond(ticket, HostResponse::Ready(value))?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            TextureSampling => Err(AdapterError::Input(
                "texture sampling is evaluated inside a compiled effect",
            )),
            Effect => {
                let args = HostArgs::from_slice(self.vm.host_arguments(ticket)?);
                let function = self.vm.unbound_function(args[0])?;
                let definition =
                    self.stage
                        .effect_products
                        .get(function)
                        .ok_or(AdapterError::Input(
                            "effect function has no compiled definition",
                        ))?;
                let value = effects::create(self.vm.heap_mut(), function, definition, args[1])?;
                self.stage
                    .types
                    .mark(self.vm.heap_mut(), value, "reel::types::Effect")?;
                self.vm.respond(ticket, HostResponse::Ready(value))?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            FragmentSampling => Err(AdapterError::Input(
                "fragment sampling is evaluated inside a compiled effect",
            )),
            Mask => {
                let args = HostArgs::from_slice(self.vm.host_arguments(ticket)?);
                let value =
                    masks::create(self.vm.heap_mut(), &symbol[12..], &args, self.read_limit)?;
                self.stage
                    .types
                    .mark(self.vm.heap_mut(), value, "reel::types::Mask")?;
                self.vm.respond(ticket, HostResponse::Ready(value))?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work: 1 })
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
                self.vm.respond(ticket, response)?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            RichEscape => {
                let input = self.vm.host_arguments(ticket)?[0];
                let source = text::read_string(self.vm.heap(), input, self.read_limit)?;
                let value = text::alloc_string(
                    self.vm.heap_mut(),
                    &source.replace('[', "[["),
                    self.read_limit,
                )?;
                self.vm.respond(ticket, HostResponse::Ready(value))?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            Log => {
                use std::io::Write;
                let value = self.vm.host_arguments(ticket)?[0];
                let text = text::read_string(self.vm.heap(), value, self.read_limit)?;
                let _ = writeln!(std::io::stderr().lock(), "{text}");
                self.vm.respond(ticket, HostResponse::Ready(Value::NULL))?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            Localization => {
                if symbol != "reel::localization::locale" && symbol != "reel::tr" {
                    self.check_wait(session, ticket)?;
                }
                self.dispatch_localization(ticket, symbol)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            Media => {
                if symbol == "reel::audio::await" {
                    self.check_wait(session, ticket)?;
                }
                self.dispatch_media(session, ticket, symbol)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            Narrative => {
                self.dispatch_narrative(session, ticket, symbol)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            View => {
                self.dispatch_view(ticket)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            When => {
                self.dispatch_when(ticket)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            EvaluateWhen => {
                self.evaluate_condition(ticket)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            Result => {
                if symbol == "reel::completion::await" {
                    self.check_wait(session, ticket)?;
                }
                self.dispatch_result(session, ticket, symbol)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            ListScrollTo => {
                self.dispatch_list_scroll_to(ticket)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            Geometry => {
                self.dispatch_geometry(ticket)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            ScrollReveal => {
                self.dispatch_scroll_reveal(ticket)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            List => self.dispatch_list(ticket, budget),
            LayeredImage => {
                let work = self.dispatch_layered_image(ticket)?;
                Ok(NativeDispatch::Ready { work })
            }
            Derive => {
                self.vm.respond_derive(ticket)?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            Model => {
                let work = self.vm.respond_model(ticket, work)?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work })
            }
            GameConfigure => {
                self.configure_game(session, ticket)?;
                Ok(NativeDispatch::Ready { work: 4 })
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
                Ok(NativeDispatch::Ready { work })
            }
            Scope => {
                self.dispatch_scope(session, ticket, symbol)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            ScopeCancel => {
                self.dispatch_scope_exit(ticket, scopes::ScopeExit::Cancel)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            ScopeFinish => {
                self.dispatch_scope_exit(ticket, scopes::ScopeExit::Finish)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            ScopeWait => {
                self.dispatch_scope_wait(ticket)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            ScopeOverride => {
                self.dispatch_scope_override(ticket)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            ScopeOffset => {
                self.dispatch_scope_offset(ticket)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            ScopePrefetch => {
                self.dispatch_scope_prefetch(ticket)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            OverrideRemove => {
                self.dispatch_override_remove(ticket)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            ScopeAdd => {
                self.dispatch_scope_add(ticket)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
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
                if done {
                    self.issued = None;
                    Ok(NativeDispatch::Ready { work })
                } else {
                    Ok(NativeDispatch::Decoding { work })
                }
            }
            WarpField => {
                stage::warp::sample_field(&mut self.vm, ticket)?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            ActionConstruct => {
                let mut args = HostArgs::from_slice(self.vm.host_arguments(ticket)?);
                let mut work = 1;
                if symbol == "reel::tween" {
                    // The activity builder consumes all animation endpoints before 'from'.
                    let last = args.len() - 1;
                    args.swap(last - 1, last);
                }
                let value = match symbol {
                    "reel::delay" => activity::action::delay(self.vm.heap_mut(), args[0])?,
                    "reel::motion" | "reel::keyframes" | "reel::blend_pose" | "reel::spring" => {
                        work =
                            activity::action::motion::required_work(self.vm.heap(), symbol, &args)?;
                        if budget.with_minimum(work) < work {
                            return Ok(NativeDispatch::BudgetYield {
                                work: 0,
                                required_work: work,
                            });
                        }
                        activity::action::motion::build(
                            self.vm.heap_mut(),
                            &self.stage,
                            &args,
                            symbol,
                            self.read_limit,
                        )?
                    }
                    "reel::tween" => activity::action::tween(
                        self.vm.heap_mut(),
                        &self.stage,
                        &args,
                        self.read_limit,
                    )?,
                    "reel::repeat" => {
                        activity::action::repeat(self.vm.heap_mut(), args[0], args[1])?
                    }
                    _ => unreachable!("registered activity constructor"),
                };
                self.stage
                    .types
                    .mark(self.vm.heap_mut(), value, "reel::types::Action")?;
                self.vm.respond(ticket, HostResponse::Ready(value))?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work })
            }
            Emit => self.dispatch_emit(ticket, budget),
            ClockNext => {
                self.check_wait(session, ticket)?;
                self.activities.next_tick(&mut self.vm, ticket)?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            ActivityControl => {
                if results::kind(self.vm.heap(), self.vm.host_arguments(ticket)?[0]).ok()
                    == Some(results::Kind::Particle)
                {
                    self.control_particles(ticket, symbol)?;
                    return Ok(NativeDispatch::Ready { work: 1 });
                }
                if media::is_media(self.vm.heap(), self.vm.host_arguments(ticket)?[0]) {
                    self.dispatch_media(session, ticket, symbol)?;
                    return Ok(NativeDispatch::Ready { work: 1 });
                }
                let command = match symbol {
                    "reel::activity::pause" => activity::Command::Pause,
                    "reel::activity::resume" => activity::Command::Resume,
                    "reel::activity::stop" => activity::Command::Stop,
                    "reel::activity::finish" => activity::Command::Finish,
                    _ => {
                        self.check_wait(session, ticket)?;
                        activity::Command::Await
                    }
                };
                let (done, work) = self.activities.command(
                    &mut self.vm,
                    &self.stage,
                    self.root_owner,
                    ticket,
                    command,
                    work,
                )?;
                if done {
                    self.issued = None;
                    Ok(NativeDispatch::Ready { work })
                } else {
                    Ok(NativeDispatch::Decoding { work })
                }
            }
            Character => {
                if symbol == "reel::character" {
                    self.character(ticket)?;
                } else {
                    self.character_line(ticket)?;
                }
                Ok(NativeDispatch::Ready { work: 1 })
            }
            CharacterSpeak => self.character_speak(session, ticket, locale, budget),
            Speech => {
                let command = match symbol {
                    "reel::speech::append" => dialogue::SpeechCommand::Append,
                    "reel::speech::wait" => dialogue::SpeechCommand::Wait,
                    "reel::speech::note_history" => dialogue::SpeechCommand::NoteHistory,
                    _ => dialogue::SpeechCommand::Revealed,
                };
                self.dispatch_speech(session, ticket, command, budget)
            }
            Unbind => {
                let reference = self.vm.host_arguments(ticket)?[0];
                let value = self.vm.heap_mut().unbind_property(reference)?;
                self.vm.respond(ticket, HostResponse::Ready(value))?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            Say => self.dispatch_say(session, ticket, locale, budget),
            HistoryRecord => self.record_history(session, ticket, locale, budget),
            ReplayVoice => self.replay_dialogue_voice(ticket),
            Narrator => {
                self.check_story_wait_context(ticket)?;
                self.publish_narrator(session, ticket, locale, budget)
            }
            StageTree => {
                let invoke = match symbol {
                    stage::add::SYMBOL => stage::add::invoke,
                    stage::remove::SYMBOL => stage::remove::invoke,
                    stage::move_child::SYMBOL => stage::move_child::invoke,
                    stage::reparent::SYMBOL => stage::reparent::invoke,
                    _ => stage::clear::invoke,
                };
                invoke(&mut self.stage, &mut self.vm, ticket)?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            InputRead => {
                let invoke = if symbol == stage::input::binding::SYMBOL {
                    stage::input::binding::invoke
                } else {
                    stage::input::value::invoke
                };
                invoke(&mut self.stage, &mut self.vm, ticket)?;
                self.issued = None;
                Ok(NativeDispatch::Ready { work: 1 })
            }
            Choose => self.dispatch_choose(session, ticket, work),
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
                Ok(progress)
            }
            StageConstruct => {
                let mut arguments = HostArgs::from_slice(self.vm.host_arguments(ticket)?);
                if matches!(symbol, "reel::image" | "reel::video") {
                    // Stage fields group the two trailing warp arguments with image properties.
                    arguments[stage::appearance::ImageField::Warp.index()..].rotate_right(2);
                }
                let origin = self.stage_origin(ticket);
                let value = self.stage.dispatch(
                    &mut self.vm,
                    self.root_owner,
                    symbol,
                    &arguments,
                    self.read_limit,
                    origin,
                )?;
                self.vm.respond(ticket, HostResponse::Ready(value))?;
                self.issued = None;
                Ok(NativeDispatch::Ready {
                    work: arguments.len() as u32,
                })
            }
            PlaybackPosition => {
                self.dispatch_media(session, ticket, symbol)?;
                Ok(NativeDispatch::Ready { work: 1 })
            }
        }
    }

    pub(super) fn stage_origin(&self, ticket: HostTicket) -> Option<String> {
        let p = self.vm.program().package();
        ticket.location.source.map(|span| {
            let source = &p.sources[span.file.index()];
            let before = &source.text[..span.start as usize];
            let line = before.bytes().filter(|b| *b == b'\n').count() + 1;
            let column = before.rsplit('\n').next().unwrap().chars().count() + 1;
            format!("{}:{line}:{column}", p.symbols[source.path.index()])
        })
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
