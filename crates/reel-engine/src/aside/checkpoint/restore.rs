//! One load pipeline: current data, current bootstrap, then its native business callback.
use super::context::{ContextSlots, Lookup};
use super::{CheckpointBinding, CheckpointError, CheckpointRecord, flow_continuation};
use crate::aside::{
    AdapterError, SessionBudget, SessionVm, budget::SliceMinimum, data::TypedRestore,
    stage::resources::SceneRestore,
};
use aside_vm::{
    HeapReservation, ObjectKind, RootKind, RootOwner, RootToken, Value,
    executor::{HostTicket, SliceUsage, Vm},
    resume::{
        ResumeFrameValues, ResumeProgress, ResumeRestoreCursor, ResumeValue, VerifiedResumePlan,
    },
};

/// The restored shared graph, kept alive while the current Root builds its view.
pub(super) struct RestoredCheckpoint {
    pub(super) record: Box<CheckpointRecord>,
    root: RootToken,
    pub(super) voices: Vec<Value>,
    _charge: HeapReservation,
}
impl RestoredCheckpoint {
    /// Root State is independent of the live business bindings.
    pub(super) fn root_state(&self, vm: &Vm) -> Result<Value, CheckpointError> {
        Ok(vm
            .heap()
            .sequence_get(vm.heap().root_value(self.root)?, 0)?)
    }
    /// Release after adoption or cancellation in the same candidate heap.
    pub(super) fn release(self, vm: &mut Vm) -> Result<(), CheckpointError> {
        vm.heap_mut().release_root(self.root)?;
        Ok(())
    }
}

/// The plan and its storage follow the saved frames until the VM installs them.
pub(super) struct FramePlan {
    verified: VerifiedResumePlan,
    charge: HeapReservation,
}

/// Data preparation finishes before the current Root function is started.
pub(super) struct CheckpointDataRestore {
    owner: RootOwner,
    record: Box<CheckpointRecord>,
    graph: TypedRestore,
    frames: FramePlan,
    charge: HeapReservation,
}
impl SessionVm {
    /// Assign launch order to restored activities and prepare paused media before bootstrap.
    /// The two phases share a single work budget.
    /// Discard the candidate on error. Its backend may already own part of a playback queue.
    pub(in crate::aside) fn prepare_checkpoint_resources(
        &mut self,
        work: u32,
    ) -> Result<bool, AdapterError> {
        let heap = self.vm.heap_mut();
        let remaining = self.activities.assign_restored_serials(heap, work)?;
        if remaining == 0 {
            return Ok(false);
        }
        self.media
            .prepare_restored_step(heap, &self.stage, self.root_owner, remaining)
    }

    /// Rebase restored activity progress at candidate adoption. Resources stay
    /// frozen while the current bootstrap rebuilds its views.
    pub(in crate::aside) fn adopt_checkpoint_resources(
        &mut self,
        session: &crate::Session,
        work: u32,
    ) -> Result<bool, AdapterError> {
        let (task, _) = self.flow_boundary().ok_or(AdapterError::Input(
            "restored resources require the current business flow",
        ))?;
        let owner = self.default_activity_owner(task)?;
        self.activities.set_restored_default_owner(owner);
        if !self
            .activities
            .adopt_restored_step(self.vm.heap_mut(), session.reading_id, work)?
        {
            return Ok(false);
        }
        self.media
            .adopt_restored_step(self.vm.heap_mut(), owner, work)
    }

    /// Restore data after module initialization and automatic State registration.
    pub(super) fn restore_checkpoint_data_begin(
        &mut self,
        record: Box<CheckpointRecord>,
    ) -> Result<CheckpointDataRestore, CheckpointError> {
        if self.scheduler.main_occupied() {
            return Err(CheckpointError::Contract(
                "restore checkpoint data before starting the current Root",
            ));
        }
        if self.resume.table().root.as_ref().map(|root| &root.key) != Some(record.root()) {
            return Err(CheckpointError::Contract(
                "saved Root key differs from the current declaration",
            ));
        }
        let verified = self.resume.verify_plan(record.continuation())?;
        let frames = FramePlan {
            charge: self
                .vm
                .heap()
                .budget_usage()
                .reserve(verified.allocated_bytes() as u64)?,
            verified,
        };
        self.flow
            .registry
            .as_ref()
            .ok_or(CheckpointError::Contract(
                "prepare current State types before restoring a checkpoint",
            ))?;
        let charge = self
            .vm
            .heap()
            .budget_usage()
            .reserve(record.retained_bytes() - record.values().retained_bytes())?;
        let graph =
            TypedRestore::embedded(self.vm.heap_mut(), self.root_owner, record.values().clone())?;
        Ok(CheckpointDataRestore {
            owner: self.root_owner,
            record,
            graph,
            frames,
            charge,
        })
    }
}
impl CheckpointDataRestore {
    /// Match classes, allocate objects, connect edges and apply defaults in bounded units.
    pub(super) fn step(
        &mut self,
        candidate: &mut SessionVm,
        work: u32,
        chunk: usize,
    ) -> Result<bool, CheckpointError> {
        let mut references = SceneRestore {
            stage: &mut candidate.stage,
            activities: &mut candidate.activities,
            media: &mut candidate.media,
            owner: candidate.root_owner,
        };
        Ok(self.graph.step(
            candidate.vm.heap_mut(),
            candidate.flow.registry.as_ref().unwrap(),
            &mut references,
            work,
            chunk,
        )?)
    }
    /// Transfer one rooted graph to bootstrap without retaining a VM or Registry borrow.
    pub(super) fn finish(
        mut self,
        candidate: &mut SessionVm,
    ) -> Result<(RestoredCheckpoint, FramePlan), CheckpointError> {
        let heap = candidate.vm.heap_mut();
        // Release the graph's temporary root even if creating the result root fails.
        let root = self.graph.value_root(heap, self.owner);
        let released = self.graph.release(heap);
        let root = root?;
        let restored = (|| {
            released?;
            let array = heap.root_value(root)?;
            let info = heap.info(array)?;
            let count = 1 + self
                .record
                .bindings()
                .iter()
                .flatten()
                .filter(|binding| matches!(binding, CheckpointBinding::Data(_)))
                .count();
            if info.kind != ObjectKind::Array || !(count..=count + 1).contains(&(info.len as usize))
            {
                return Err(CheckpointError::Contract(
                    "checkpoint root array differs from its binding contract",
                ));
            }
            let mut voices = Vec::new();
            if info.len as usize == count + 1 {
                let value = heap.sequence_get(array, count as u32)?;
                if crate::aside::media::is_media(heap, value) {
                    voices.push(value);
                } else {
                    let len = heap.sequence_len(value)?;
                    if len > 8 {
                        return Err(CheckpointError::Contract(
                            "too many restored dialogue tracks",
                        ));
                    }
                    for index in 0..len {
                        let track = heap.sequence_get(value, index)?;
                        if !crate::aside::media::is_media(heap, track) {
                            return Err(CheckpointError::Contract(
                                "invalid restored dialogue voice",
                            ));
                        }
                        voices.push(track);
                    }
                }
            }
            // The record reservation keeps covering the saved reading when it
            // moves to the installer, until the candidate is adopted.
            self.charge.resize(
                self.record.retained_bytes() + (voices.capacity() * size_of::<Value>()) as u64,
            )?;
            Ok((
                RestoredCheckpoint {
                    record: self.record,
                    root,
                    voices,
                    _charge: self.charge,
                },
                self.frames,
            ))
        })();
        if restored.is_err() {
            heap.release_root(root)?;
        }
        restored
    }
}

/// Frame construction at the current run_flow ticket. The input graph remains
/// owned by the caller until this cursor finishes or is cancelled.
pub(super) struct CheckpointResumeCursor {
    ticket: HostTicket,
    phase: FramePhase,
    roots: Vec<RootToken>,
    charge: HeapReservation,
}

enum FramePhase {
    Bindings(FrameBindings),
    Vm {
        cursor: ResumeRestoreCursor,
        minimum: SliceMinimum,
    },
    Retired,
}

struct FrameBindings {
    plan: VerifiedResumePlan,
    context: ContextSlots,
    values: Vec<ResumeFrameValues>,
    frame: usize,
    binding: usize,
    offset: u32,
    lookup: Lookup,
}

impl SessionVm {
    /// Connect restored business values to the freshly constructed native context.
    pub(super) fn resume_checkpoint_begin(
        &mut self,
        ticket: HostTicket,
        restored: &RestoredCheckpoint,
        frames: FramePlan,
    ) -> Result<CheckpointResumeCursor, CheckpointError> {
        if self.scheduler.ticket() != Some(ticket)
            || self.flow_boundary() != Some((ticket.task, ticket.frame))
        {
            return Err(CheckpointError::Contract(
                "checkpoint resume requires the current business ticket",
            ));
        }
        let state = restored.root_state(&self.vm)?;
        let active = self
            .flow_root_state()
            .map_err(|e| CheckpointError::Data(e.into()))?;
        if !active.is_some_and(|value| value.same_bits(state)) {
            return Err(CheckpointError::Contract(
                "run_flow must receive the restored Root State instance",
            ));
        }
        let FramePlan {
            verified: plan,
            charge,
        } = frames;
        let args = self.vm.host_arguments(ticket)?;
        if self.vm.unbound_function(args[0])? != plan.entry_function() {
            return Err(CheckpointError::Contract(
                "current run_flow entry differs from the saved flow",
            ));
        }
        Ok(CheckpointResumeCursor {
            ticket,
            roots: Vec::new(),
            charge,
            phase: FramePhase::Bindings(FrameBindings {
                plan,
                context: ContextSlots::new(self.vm.heap(), args[2])?,
                values: Vec::new(),
                frame: 0,
                binding: 0,
                offset: 1,
                lookup: Lookup::default(),
            }),
        })
    }
}
impl CheckpointResumeCursor {
    /// The issued ticket remains in the host slot until the current frames
    /// own the binding values or their construction is cancelled.
    pub(super) fn step(
        &mut self,
        candidate: &mut SessionVm,
        restored: &RestoredCheckpoint,
        work: u32,
        budget: SessionBudget,
        now: impl FnMut() -> u64,
    ) -> Result<ResumeProgress, CheckpointError> {
        if candidate.scheduler.ticket() != Some(self.ticket) {
            return Err(CheckpointError::Contract(
                "checkpoint frame ticket is no longer current",
            ));
        }
        let result = self.advance(&mut candidate.vm, restored, work, budget, now);
        if matches!(result, Ok(ResumeProgress::BudgetYield(_))) {
            return result;
        }
        if result.is_err() && !matches!(self.phase, FramePhase::Vm { .. }) {
            // After the VM takes the ticket, its cursor cancels a failed build.
            let _ = candidate.vm.cancel_task(self.ticket.task);
        }
        self.phase = FramePhase::Retired;
        candidate
            .scheduler
            .retire_issued(candidate.vm.heap_mut(), self.ticket.task)?;
        for root in std::mem::take(&mut self.roots) {
            candidate.vm.heap_mut().release_root(root)?;
        }
        self.charge.resize(0)?;
        result
    }
    fn advance(
        &mut self,
        vm: &mut Vm,
        restored: &RestoredCheckpoint,
        work: u32,
        budget: SessionBudget,
        now: impl FnMut() -> u64,
    ) -> Result<ResumeProgress, CheckpointError> {
        let input = match &mut self.phase {
            FramePhase::Bindings(input) => input,
            FramePhase::Vm { cursor, minimum } => {
                let progress = cursor.step(vm, minimum.grant(budget), now)?;
                if let ResumeProgress::BudgetYield(usage) = progress {
                    minimum.record(usage);
                }
                return Ok(progress);
            }
            FramePhase::Retired => {
                return Err(CheckpointError::Contract(
                    "checkpoint frames already retired",
                ));
            }
        };
        let array = vm.heap().root_value(restored.root)?;
        for _ in 0..work {
            if !input.context.complete() {
                input.context.step(vm.heap())?;
                continue;
            }
            if input.frame == restored.record.bindings().len() {
                let state = restored.root_state(vm)?;
                let context = vm.host_arguments(self.ticket)?[2];
                let FramePhase::Bindings(FrameBindings { plan, values, .. }) =
                    std::mem::replace(&mut self.phase, FramePhase::Retired)
                else {
                    unreachable!()
                };
                self.phase = FramePhase::Vm {
                    cursor: vm.restore_resume_cursor(
                        self.ticket,
                        plan,
                        values,
                        flow_continuation(&[state, context]),
                    )?,
                    minimum: SliceMinimum::default(),
                };
                return Ok(pending());
            }
            if input.values.len() == input.frame {
                let before = input.values.capacity();
                input.values.push(ResumeFrameValues::default());
                let bytes = (input.values.capacity() - before) * size_of::<ResumeFrameValues>();
                self.charge.resize(self.charge.bytes() + bytes as u64)?;
                continue;
            }
            let keys = &restored.record.bindings()[input.frame];
            if input.binding == keys.len() {
                input.frame += 1;
                input.binding = 0;
                continue;
            }
            let binding = &keys[input.binding];
            let value = match binding {
                CheckpointBinding::Data(_) => {
                    let value = vm.heap().sequence_get(array, input.offset)?;
                    input.offset += 1;
                    value
                }
                CheckpointBinding::CurrentContext(_) => {
                    let value = vm.host_arguments(self.ticket)?[2];
                    if value.tag() == aside_vm::ValueTag::Null {
                        return Err(CheckpointError::Contract(
                            "saved flow requires the current Root context",
                        ));
                    }
                    value
                }
                CheckpointBinding::CurrentContextMember { member, .. } => {
                    let Some(value) =
                        input
                            .context
                            .lookup_step(vm.heap(), member, &mut input.lookup, 1)?
                    else {
                        continue;
                    };
                    input.lookup = Lookup::default();
                    value
                }
            };
            let key = binding.key().clone();
            let key_bytes = key.0.capacity();
            let root = vm
                .heap_mut()
                .add_root(self.ticket.owner, RootKind::Host, value)?;
            let before = self.roots.capacity();
            self.roots.push(root);
            let root_bytes = (self.roots.capacity() - before) * size_of::<RootToken>();
            let bindings = &mut input.values[input.frame].bindings;
            let before = bindings.capacity();
            bindings.push(ResumeValue { key, root });
            let bytes =
                (bindings.capacity() - before) * size_of::<ResumeValue>() + key_bytes + root_bytes;
            self.charge.resize(self.charge.bytes() + bytes as u64)?;
            input.binding += 1;
        }
        Ok(pending())
    }
}
fn pending() -> ResumeProgress {
    ResumeProgress::BudgetYield(SliceUsage {
        required_work: 1,
        ..Default::default()
    })
}
