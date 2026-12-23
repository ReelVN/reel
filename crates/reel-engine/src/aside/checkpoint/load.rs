//! Bounded loading into a fresh session using the current initializer and Root.
use super::{
    CheckpointDataRestore, CheckpointError, CheckpointRecord, CheckpointResumeCursor, FramePlan,
    RestoredCheckpoint, flow::FlowPreparation, interaction::RestoredInput,
};
use crate::{
    Session,
    aside::{
        AdapterError, CollectionRetry, HostTicket, NativeBudget, NativeDispatch, RunOutcome,
        SessionBudget, SessionStep, SessionVm, SliceBudget, narrative::ReadingProjection,
        results::AwaitContext,
    },
    reading::checkpoint::{DisplayPage, ReadingInstall},
};
use aside_vm::{
    GcBudget, GcPhase, HeapReservation,
    executor::NativeInput,
    resume::{ContinuationDescriptor, ResumeProgress},
};
#[cfg(test)]
mod tests;

enum Phase {
    Initialize(Box<CheckpointRecord>),
    Registry(Box<CheckpointRecord>),
    Data(CheckpointDataRestore),
    Restored {
        graph: RestoredCheckpoint,
        step: RestoreStep,
    },
    Complete,
    Failed,
}

// The candidate needs only one cursor at a time. Frame binding, reading
// installation and projection share the same charged space across yields.
#[expect(
    clippy::large_enum_variant,
    reason = "One reusable cursor per isolated load"
)]
enum RestoreStep {
    Resources(FramePlan),
    Bootstrap(FramePlan),
    Frames(CheckpointResumeCursor),
    InstallReading,
    Rebase(ReadingInstall),
    Display(DisplayPage),
    Projection(ReadingProjection),
    Operation(OperationProof),
    Adopt,
    Failed,
}

impl RestoreStep {
    fn take_plan(&mut self) -> FramePlan {
        match std::mem::replace(self, Self::Failed) {
            Self::Resources(plan) | Self::Bootstrap(plan) => plan,
            _ => unreachable!(),
        }
    }

    fn advance_reading(
        &mut self,
        candidate: &mut SessionVm,
        session: &mut Session,
        work: u32,
        chunk: usize,
    ) -> Result<(), CheckpointError> {
        for _ in 0..work {
            match self {
                Self::Rebase(install) => {
                    if install.step(1)? {
                        let Self::Rebase(install) = std::mem::replace(self, Self::Failed) else {
                            unreachable!()
                        };
                        *self = Self::Display(install.finish(session)?);
                    }
                }
                Self::Display(_) | Self::Projection(_) if chunk == 0 => {
                    return Err(
                        AdapterError::Input("reading projection chunk must be nonzero").into(),
                    );
                }
                Self::Display(page) => {
                    let heap = candidate.vm.heap_mut();
                    let model = candidate
                        .narratives
                        .ensure_current(heap, candidate.root_owner)?;
                    model.page = std::mem::take(page);
                    *self = Self::Projection(ReadingProjection::begin(model, heap)?);
                }
                Self::Projection(projection) => {
                    let model = candidate.narratives.current.as_mut().unwrap();
                    if projection.step(model, candidate.vm.heap_mut(), session, chunk)? {
                        *self = Self::Operation(OperationProof {
                            reading: RestoredInput::pending(session)?,
                            checked: None,
                        });
                        return Ok(());
                    }
                }
                _ => unreachable!(),
            }
        }
        Ok(())
    }
}

/// A movable cursor for one isolated candidate. The host retains the candidate
/// session and adapter until loading finishes or the candidate is discarded.
pub struct CheckpointLoad {
    candidate: (aside_vm::HeapId, aside_vm::SessionEpoch),
    phase: Phase,
    next_native_work: u32,
    charge: HeapReservation,
}

impl CheckpointLoad {
    /// Begin after loading and starting the current program's initializer.
    pub fn new(record: CheckpointRecord, candidate: &SessionVm) -> Result<Self, CheckpointError> {
        let charge = candidate
            .vm
            .heap()
            .budget_usage()
            .reserve(record.retained_bytes() + size_of::<Self>() as u64)?;
        Ok(Self {
            candidate: (candidate.vm.heap().id(), candidate.vm.heap().epoch()),
            phase: Phase::Initialize(Box::new(record)),
            next_native_work: 1,
            charge,
        })
    }

    /// Minimum native work to retry the current load operation. An exact
    /// caller can grant this amount after a yield. It does not change the
    /// budget of another task, ticket or VM slice.
    pub fn required_work(&self) -> u32 {
        self.next_native_work
    }

    /// Whether another step can run without an external wake.
    pub fn ready(&self, candidate: &SessionVm) -> bool {
        match &self.phase {
            Phase::Complete
            | Phase::Failed
            | Phase::Restored {
                step: RestoreStep::Failed,
                ..
            } => false,
            Phase::Initialize(_)
            | Phase::Restored {
                step: RestoreStep::Bootstrap(_) | RestoreStep::Operation(_),
                ..
            } => candidate.vm.heap().phase() != GcPhase::Idle || candidate.has_runnable_tasks(),
            _ => true,
        }
    }

    fn step_vm(
        candidate: &mut SessionVm,
        session: &mut Session,
        budget: SessionBudget,
        now: impl FnMut() -> u64,
    ) -> Result<SessionStep, CheckpointError> {
        let step = candidate.step(session, budget, now)?;
        if let SessionStep::Vm(RunOutcome::ResourceBlocked(blocked)) = step {
            return match candidate.begin_collection_for_block(blocked)? {
                CollectionRetry::Collecting => Ok(SessionStep::Idle),
                CollectionRetry::Exhausted => Err(CheckpointError::ResourceBlocked(blocked)),
            };
        }
        Ok(step)
    }

    /// Advance one bounded host turn with the candidate passed to `new`.
    /// The VM uses [`SessionBudget::RetryMinimum`] for both script execution and
    /// frame reconstruction. Each retries its own work and allocation request
    /// without raising the instruction limit, deadline or hard heap limits.
    /// [`NativeBudget::Exact`] separately caps native work. Use
    /// [`Self::required_work`] to grant the next native minimum after a yield.
    ///
    /// On `Ok(false)`, service its asset, localization, media and persistent-data
    /// requests between turns. On `Ok(true)`, drop this cursor and adopt the candidate.
    ///
    /// If loading that candidate fails or is abandoned, discard both together.
    /// Revoke the candidate with [`SessionVm::revoke`] and drive
    /// [`SessionVm::cleanup_step`] to retire its tasks, roots and media. Dropping
    /// this cursor alone releases only its host-side storage.
    #[expect(
        clippy::too_many_arguments,
        reason = "The host supplies separate native, data and VM slice budgets for this turn"
    )]
    pub fn step(
        &mut self,
        candidate: &mut SessionVm,
        session: &mut Session,
        locale: &str,
        native_budget: NativeBudget,
        chunk: usize,
        budget: SliceBudget,
        now: impl FnMut() -> u64,
    ) -> Result<bool, CheckpointError> {
        let heap = candidate.vm.heap();
        if self.candidate != (heap.id(), heap.epoch()) {
            return Err(CheckpointError::Contract(
                "checkpoint load belongs to another candidate",
            ));
        }
        candidate.live(session)?;
        if candidate.vm.heap().phase() != GcPhase::Idle {
            candidate.gc_step(GcBudget::default())?;
            return Ok(false);
        }
        let budget = SessionBudget::RetryMinimum(budget);
        let work = native_budget.with_minimum(1);
        match &mut self.phase {
            Phase::Complete => return Ok(true),
            Phase::Failed => {
                return Err(CheckpointError::Contract("checkpoint handoff failed"));
            }
            // A zero grant cannot consume an outstanding minimum. GC above
            // uses its own budget and likewise leaves the hint intact.
            _ if work == 0 => return Ok(false),
            Phase::Initialize(_) => match Self::step_vm(candidate, session, budget, now)? {
                SessionStep::Vm(RunOutcome::Returned(_)) => candidate.discard_delivery(session)?,
                SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                    let progress = candidate.dispatch(session, ticket, locale, native_budget)?;
                    self.next_native_work = next_work(progress);
                    return Ok(false);
                }
                SessionStep::Vm(RunOutcome::Fault(_)) => {
                    return Err(CheckpointError::Contract(
                        "current module initializer failed while loading",
                    ));
                }
                _ => return Ok(false),
            },
            Phase::Registry(_) => {
                if !matches!(
                    candidate.prepare_flow_registry(NativeBudget::Exact(work))?,
                    NativeDispatch::Ready { .. }
                ) {
                    return Ok(false);
                }
            }
            Phase::Data(data) => {
                if !data.step(candidate, work, chunk)? {
                    return Ok(false);
                }
            }
            Phase::Restored { graph, step } => match step {
                RestoreStep::Resources(_) => {
                    if candidate.prepare_checkpoint_resources(work)? {
                        if let Some(reading) = graph.record.reading() {
                            session.reserve_interaction_generations(reading)?;
                        }
                        let state = graph.root_state(&candidate.vm)?;
                        candidate.start_root(session, Some(state))?;
                        *step = RestoreStep::Bootstrap(step.take_plan());
                    }
                    return Ok(false);
                }
                RestoreStep::Bootstrap(_) => {
                    match Self::step_vm(candidate, session, budget, now)? {
                        SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                            let route = candidate.natives.route(ticket);
                            if route.is_run_flow() && ticket.input == NativeInput::Entry {
                                match candidate.prepare_flow_entry(
                                    session,
                                    ticket,
                                    native_budget,
                                )? {
                                    FlowPreparation::Ready(_) => {
                                        *step = RestoreStep::Frames(
                                            candidate.resume_checkpoint_begin(
                                                ticket,
                                                graph,
                                                step.take_plan(),
                                            )?,
                                        );
                                        self.next_native_work = 1;
                                    }
                                    FlowPreparation::Pending(progress) => {
                                        self.next_native_work = next_work(progress);
                                    }
                                }
                            } else if route.is_result_await()
                                && candidate.task() == Some(ticket.task)
                            {
                                candidate.check_ticket(session, ticket)?;
                                candidate.await_result(ticket, AwaitContext::RestoreRoot)?;
                                self.next_native_work = 1;
                            } else {
                                let progress =
                                    candidate.dispatch(session, ticket, locale, native_budget)?;
                                self.next_native_work = next_work(progress);
                            }
                        }
                        SessionStep::Vm(RunOutcome::Returned(_) | RunOutcome::Fault(_)) => {
                            return Err(CheckpointError::Contract(
                                "current Root ended before entering the saved business flow",
                            ));
                        }
                        _ => {}
                    }
                    return Ok(false);
                }
                RestoreStep::Frames(frames) => {
                    if matches!(
                        frames.step(candidate, graph, work, budget, now)?,
                        ResumeProgress::Complete(_)
                    ) {
                        *step = RestoreStep::InstallReading;
                    }
                    return Ok(false);
                }
                RestoreStep::InstallReading => {
                    *step = if let Some(reading) = graph.record.take_reading() {
                        if candidate.scheduler.interaction().is_some() {
                            return Err(CheckpointError::Contract(
                                "reading restoration is already prepared",
                            ));
                        }
                        RestoreStep::Rebase(reading.install_begin(candidate.owner.identity))
                    } else {
                        RestoreStep::Operation(OperationProof::default())
                    };
                    if !graph.voices.is_empty() {
                        candidate.publish_dialogue_voices(&graph.voices)?;
                    }
                    return Ok(false);
                }
                RestoreStep::Rebase(_) | RestoreStep::Display(_) | RestoreStep::Projection(_) => {
                    step.advance_reading(candidate, session, work, chunk)?;
                    return Ok(false);
                }
                RestoreStep::Operation(proof) => {
                    match Self::step_vm(candidate, session, budget, now)? {
                        SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                            match proof.reconnect(
                                candidate,
                                session,
                                ticket,
                                graph.record.continuation(),
                                locale,
                                native_budget,
                            )? {
                                Reconnection::Pending(required) => self.next_native_work = required,
                                Reconnection::Connected => {
                                    self.next_native_work = 1;
                                    *step = RestoreStep::Adopt;
                                }
                            }
                        }
                        SessionStep::Vm(RunOutcome::Fault(_) | RunOutcome::Returned(_)) => {
                            return Err(CheckpointError::Contract(
                                "saved business point failed before reconnecting its operation",
                            ));
                        }
                        _ => {}
                    }
                    return Ok(false);
                }
                RestoreStep::Failed => {
                    return Err(CheckpointError::Contract("checkpoint frame handoff failed"));
                }
                RestoreStep::Adopt => {
                    if !candidate.adopt_checkpoint_resources(session, work)? {
                        return Ok(false);
                    }
                }
            },
        }

        // Ownership changes only at a completed phase boundary. A failed
        // handoff consumes its input and cannot be continued on this candidate.
        self.phase = match std::mem::replace(&mut self.phase, Phase::Failed) {
            Phase::Initialize(record) => Phase::Registry(record),
            Phase::Registry(record) => {
                // Data takes over the record's reservation through adoption.
                self.charge.resize(size_of::<Self>() as u64)?;
                Phase::Data(candidate.restore_checkpoint_data_begin(record)?)
            }
            Phase::Data(data) => {
                let (graph, plan) = data.finish(candidate)?;
                Phase::Restored {
                    graph,
                    step: RestoreStep::Resources(plan),
                }
            }
            Phase::Restored { graph, .. } => {
                graph.release(&mut candidate.vm)?;
                Phase::Complete
            }
            Phase::Complete | Phase::Failed => unreachable!(),
        };
        Ok(matches!(self.phase, Phase::Complete))
    }
}

fn next_work(progress: NativeDispatch) -> u32 {
    match progress {
        NativeDispatch::BudgetYield { required_work, .. } => required_work,
        _ => 1,
    }
}

enum Reconnection {
    Pending(u32),
    Connected,
}

#[derive(Default)]
struct OperationProof {
    reading: Option<RestoredInput>,
    // An unrelated native may itself need several slices before the flow
    // reaches the saved point. Cache both matches and misses by exact ticket.
    checked: Option<(HostTicket, bool)>,
}

impl OperationProof {
    fn reconnect(
        &mut self,
        candidate: &mut SessionVm,
        session: &mut Session,
        ticket: HostTicket,
        expected: &ContinuationDescriptor,
        locale: &str,
        native_budget: NativeBudget,
    ) -> Result<Reconnection, CheckpointError> {
        let binding = self
            .reading
            .and_then(|_| candidate.natives.route(ticket).reading_wait());
        let boundary = candidate.flow_boundary().filter(|&(task, _)| {
            ticket.task == task && (ticket.input == NativeInput::Entry || binding.is_some())
        });
        if boundary.is_some() && binding.is_some() {
            candidate.check_story_wait(session, ticket)?;
        }
        let mut remaining = native_budget.with_minimum(1);
        let at_point = match (boundary, self.checked) {
            (None, _) => false,
            (Some(_), Some((proved, at_point))) if proved == ticket => at_point,
            (Some(_), Some((_, true))) if self.reading.is_some() => {
                return Err(AdapterError::Input(
                    "restored reading ticket changed during preparation",
                )
                .into());
            }
            (Some((_, boundary)), _) => {
                let bound = match candidate
                    .vm
                    .resume_descriptor_bound(&candidate.resume, ticket)
                {
                    Err(_) if binding.is_some() => {
                        return Err(AdapterError::Input(
                            "restored reading requires a declared interaction point",
                        )
                        .into());
                    }
                    result => result?,
                };
                let required =
                    u32::try_from(bound.work.saturating_add(bound.key_bytes)).map_err(|_| {
                        if binding.is_some() {
                            CheckpointError::from(AdapterError::Input(
                                "reading point exceeds native work capacity",
                            ))
                        } else {
                            CheckpointError::Contract(
                                "saved operation proof exceeds native work capacity",
                            )
                        }
                    })?;
                let Some(unused) = native_budget
                    .with_minimum(required.max(1))
                    .checked_sub(required)
                else {
                    return Ok(Reconnection::Pending(required));
                };
                let at_point = match candidate.vm.resume_descriptor(
                    &candidate.resume,
                    ticket,
                    boundary,
                    aside_vm::resume::ResumeLimits {
                        work: bound.work,
                        ..Default::default()
                    },
                ) {
                    Err(_) if binding.is_some() => {
                        return Err(AdapterError::Input(
                            "restored reading point has a different current call chain",
                        )
                        .into());
                    }
                    Err(_) => false,
                    Ok(descriptor) => descriptor.matches(expected),
                };
                if binding.is_some() && !at_point {
                    return Err(AdapterError::Input(
                        "restored reading point differs from the saved continuation",
                    )
                    .into());
                }
                self.checked = Some((ticket, at_point));
                // Ordinary dispatch keeps its own grant and retry policy.
                // Reading can consume the unused units in this same turn.
                if binding.is_none() || unused == 0 {
                    return Ok(Reconnection::Pending(1));
                }
                remaining = unused;
                at_point
            }
        };
        if at_point && let Some(input) = self.reading {
            let binding = binding.ok_or(CheckpointError::Contract(
                "current point operation differs from the saved reading interaction",
            ))?;
            if !input.bind(candidate, session, ticket, binding, remaining)? {
                return Ok(Reconnection::Pending(1));
            }
        } else {
            let dispatched = candidate.dispatch(session, ticket, locale, native_budget)?;
            if !at_point
                || !matches!(
                    dispatched,
                    NativeDispatch::Ready { .. } | NativeDispatch::Published { .. }
                )
            {
                return Ok(Reconnection::Pending(next_work(dispatched)));
            }
        }
        // Implicit native waits have no await activation. A ready result must
        // also leave its successor paused at the restored presentation boundary.
        candidate
            .scheduler
            .reconnect_main_wait(&candidate.vm, ticket);
        if !candidate.scheduler.batch_closed() {
            candidate.finish_script_batch(session, ticket.task, true)?;
        }
        Ok(Reconnection::Connected)
    }
}
