//! Session boundary. A synchronous native result never leaves this layer.
use super::*;
use crate::SessionStatus;
use reel_ui::stage::NodeEvent;

/// One admitted input to the engine. The player owns platform work and frame validation.
pub enum Step<'a> {
    /// Run a bounded slice, including synchronous host calls.
    Run {
        devices: &'a mut MediaOutput,
        budget: SliceBudget,
        host_work: u32,
        locale: &'a str,
    },
    /// Sample the logical clock and update authored tracks.
    Time { seconds: f64, work: u32 },
    /// Events routed against the most recently accepted stage.
    Input(&'a [NodeEvent]),
    /// An admitted reading gesture from the player.
    Read {
        owner: OwnerHandle,
        action: crate::InputAction,
    },
    /// Automatic or fast-forward advance after a complete frame.
    Playback(InteractionId),
    /// Advance the visible text according to elapsed playback time.
    Reveal {
        id: InteractionId,
        elapsed: std::time::Duration,
        speed: f64,
    },
    /// A matching candidate has been accepted on the current surface.
    Presented {
        request: u64,
        devices: &'a mut MediaOutput,
    },
    /// Storage completion for the originating request.
    Saved(saves::SaveRequestId, saves::SaveResult),
    /// Frame readback or a capture failure.
    Captured(
        capture::CaptureId,
        Result<reel_core::budget::OwnedBytes, String>,
    ),
    /// Capture the accepted drawing for a transition, or report why it failed.
    Retained(
        transitions::TransitionId,
        Result<std::sync::Arc<reel_ui::frame::RetainedScene>, String>,
    ),
    /// Native window operation or a platform error.
    Window(window::WindowRequestId, Result<window::WindowReply, String>),
}

/// Observable outcome of the session's latest step.
#[derive(Debug)]
pub enum Progress {
    /// No scheduled task has work.
    Idle,
    /// Continue within the current turn if time remains.
    Continue,
    /// A synchronous call needs more decoding or host work.
    Pending,
    /// The initializer returned and the game entry is ready.
    Initialized,
    /// An author-facing wait is now visible.
    Interaction(InteractionId),
    /// The current interaction accepted a reading gesture.
    Read(crate::InputOutcome),
    /// Work and wakeups from one bounded time sample.
    Time(ActivityProgress),
    /// Script or input published a stage change.
    Stage,
    /// Work is available through the session's typed request queues.
    Requests,
    /// A completion or presentation may have woken a task.
    Wake,
    /// An active task needs an event or a host result.
    Waiting,
    /// The current task could not obtain a physical resource.
    ResourceBlocked(ResourceBlocked),
    /// The fault remains available until cancellation.
    Faulted(DeliveryId),
    /// The game returned with no remaining live work.
    Finished,
    /// The session has been cancelled.
    Cancelled,
    /// The game requested shutdown.
    ExitRequested,
    /// The game requested a fresh run at this entry.
    StartRequested(source::StoryFunction),
}

/// Script lifetime, independent of native window and device availability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StoryState {
    /// Executing or awaiting input.
    Running,
    /// A terminal fault retained by the VM.
    Faulted(DeliveryId),
    /// The script finished normally.
    Finished,
    /// The owner cancelled this run.
    Cancelled,
}

impl Session {
    /// Load validated products and start the module initializer once.
    pub fn open(
        reading: Reading,
        story: source::CompiledStory,
        limits: VmLimits,
    ) -> Result<Self, AdapterError> {
        let (initializer, entry) = (story.initializer, story.entry);
        let mut run = Self::load_story(reading, story, limits)?;
        run.entry = Some(entry);
        run.start(initializer)?;
        Ok(run)
    }

    /// Read the current script lifetime without consuming the fault delivery.
    pub fn state(&self) -> StoryState {
        match self.reading.status() {
            SessionStatus::Cancelled => StoryState::Cancelled,
            SessionStatus::Ended => StoryState::Finished,
            SessionStatus::Running => self.fault.map_or(StoryState::Running, StoryState::Faulted),
        }
    }

    /// Inspect a fault while its delivery remains owned by the VM.
    pub fn fault(&self) -> Result<Option<FaultInfo>, AdapterError> {
        let StoryState::Faulted(id) = self.state() else {
            return Ok(None);
        };
        Ok(self.vm.delivery_fault(id)?)
    }

    /// Apply one time sample, batch of admitted events, receipt, result or script slice.
    pub fn step(
        &mut self,
        input: Step<'_>,
        now: impl FnMut() -> u64,
    ) -> Result<Progress, AdapterError> {
        match self.state() {
            StoryState::Running => {}
            StoryState::Finished => return Ok(Progress::Finished),
            StoryState::Cancelled => return Ok(Progress::Cancelled),
            StoryState::Faulted(id) => return Ok(Progress::Faulted(id)),
        }
        let wake = match input {
            Step::Run {
                devices,
                budget,
                host_work,
                locale,
            } => return self.run_script(devices, budget, host_work, locale, now),
            Step::Read { owner, action } => match self.reading.handle_local_input(owner, action) {
                Ok(outcome) => {
                    self.stop_skip();
                    self.reading.set_auto_reading(false, None);
                    return Ok(Progress::Read(outcome));
                }
                Err(crate::InputRejection::SequenceExhausted) => {
                    return Err(AdapterError::Input("input sequence exhausted"));
                }
                Err(_) => false,
            },
            Step::Playback(id) => {
                let outcome = self
                    .reading
                    .handle_playback_input(self.owner, crate::InputAction::Advance(id))
                    .map_err(|_| AdapterError::Input("playback advance rejected"))?;
                return Ok(Progress::Read(outcome));
            }
            Step::Reveal { id, elapsed, speed } => {
                if self
                    .reading
                    .advance_reveal(self.owner, id, elapsed, speed)?
                {
                    return Ok(Progress::Stage);
                }
                false
            }
            Step::Input(events) => return self.input(events),
            Step::Time { seconds, work } => {
                let mut progress = self.advance_time(seconds, work)?;
                progress.woke |=
                    progress.work != 0 && self.task().is_none() && !self.has_live_work();
                return Ok(Progress::Time(progress));
            }
            Step::Presented { request, devices } => {
                self.accept_presentation(request)?;
                if self.jump_ready() {
                    self.commit_jump(devices)?;
                }
                self.has_runnable_tasks()
            }
            Step::Retained(id, result) => self.complete_transition_request(id, result)?,
            Step::Saved(id, result) => self.complete_save_request(id, result)?,
            Step::Captured(id, result) => self.complete_capture_request(id, result)?,
            Step::Window(id, result) => self.complete_window_request(id, result)?,
        };
        Ok(if wake { Progress::Wake } else { Progress::Idle })
    }

    fn input(&mut self, events: &[NodeEvent]) -> Result<Progress, AdapterError> {
        self.sync_reading()?;
        let mut changed = self.interactions(events)?;
        for event in events {
            match event {
                NodeEvent::Link(link) => {
                    self.text_link(link)?;
                }
                NodeEvent::Click(click) => {
                    self.click(click.node)?;
                }
                NodeEvent::PopupDismiss(event) => {
                    self.dismiss_popup(event)?;
                }
                NodeEvent::Change(value) => changed |= self.change(value)?,
                NodeEvent::Text(input) => changed |= self.text_input(input)?,
                NodeEvent::Key(input) => changed |= self.input_key(input)?,
                NodeEvent::Action(action) => {
                    self.input_action(action)?;
                }
                NodeEvent::Pointer(input) => {
                    self.input_pointer(input)?;
                }
                NodeEvent::Wheel(input) => {
                    self.input_wheel(input)?;
                }
                NodeEvent::Interaction(_) | NodeEvent::Scroll(_) | NodeEvent::VirtualList(_) => {}
            }
        }
        Ok(if changed {
            Progress::Stage
        } else if self.has_runnable_tasks() {
            Progress::Wake
        } else {
            Progress::Idle
        })
    }

    fn run_script(
        &mut self,
        devices: &mut MediaOutput,
        budget: SliceBudget,
        host_work: u32,
        locale: &str,
        now: impl FnMut() -> u64,
    ) -> Result<Progress, AdapterError> {
        let outcome = self.run_slice(devices, SessionBudget::RetryMinimum(budget), now)?;
        let returned = matches!(&outcome, SessionStep::Vm(RunOutcome::Returned(_)));
        match outcome {
            SessionStep::Idle if self.entry.is_some() || self.task().is_some() => {
                return Ok(Progress::Idle);
            }
            SessionStep::Progress => return Ok(Progress::Continue),
            SessionStep::Vm(RunOutcome::Returned(_)) => {
                self.discard_delivery()?;
                if let Some(entry) = self.entry.take() {
                    if let Err(error) = self.start(entry) {
                        self.revoke(devices)?;
                        return Err(error);
                    }
                    return Ok(Progress::Initialized);
                }
            }
            SessionStep::Idle => {}
            SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                let status = match self.dispatch(
                    devices,
                    ticket,
                    locale,
                    NativeBudget::RetryMinimum(host_work),
                ) {
                    Ok(NativeDispatch::Published { interaction, .. }) => {
                        Progress::Interaction(interaction)
                    }
                    Ok(NativeDispatch::Ready { .. }) if self.exit_requested() => {
                        Progress::ExitRequested
                    }
                    Ok(NativeDispatch::Ready { .. }) => {
                        if let Some(entry) = self.start_requested() {
                            Progress::StartRequested(entry)
                        } else if self.has_save_requests()
                            || self.has_capture_requests()
                            || self.has_window_requests()
                        {
                            Progress::Requests
                        } else {
                            Progress::Continue
                        }
                    }
                    Ok(_) => return Ok(Progress::Pending),
                    Err(AdapterError::AwaitRange) => Progress::ResourceBlocked(ResourceBlocked {
                        resource: aside_vm::executor::BlockedResource::Program,
                        task: ticket.task,
                        current: 0,
                        required: 1,
                        progressed: false,
                    }),
                    Err(error) => {
                        self.reject_native(ticket, error)?;
                        Progress::Continue
                    }
                };
                return Ok(status);
            }
            SessionStep::Vm(RunOutcome::Fault(id)) => {
                self.fault = Some(id);
                return Ok(Progress::Faulted(id));
            }
            SessionStep::Vm(RunOutcome::Waiting(_)) => return Ok(Progress::Waiting),
            SessionStep::Vm(RunOutcome::ResourceBlocked(blocked)) => {
                return Ok(Progress::ResourceBlocked(blocked));
            }
            SessionStep::Vm(RunOutcome::BudgetYield(_)) => return Ok(Progress::Continue),
        }
        self.sync_stage()?;
        if self.has_live_work() {
            return Ok(if returned || self.has_runnable_tasks() {
                Progress::Continue
            } else {
                Progress::Idle
            });
        }
        self.finish(devices)?;
        Ok(Progress::Finished)
    }
}
