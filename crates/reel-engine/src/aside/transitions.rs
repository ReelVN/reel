//! Same-task stage transitions over frozen accepted drawings.
use super::activity::easing::Easing;
use super::queue::ChargedQueue;
use super::*;

pub(super) fn describe(api: &mut aside_host::source::Api) {
    use aside_compiler::semantic::TypeHint;
    use aside_host::source::{named, nullable, number};
    api.refine(
        "reel::stage::transition",
        TypeHint::Any,
        &[
            ("change", TypeHint::Closure),
            ("target", nullable(named("reel::types::Node"))),
            ("duration", number()),
            (
                "easing",
                TypeHint::Union(vec![TypeHint::String, named("std::math::Curve")]),
            ),
            (
                "mask",
                nullable(TypeHint::Union(vec![
                    TypeHint::String,
                    number(),
                    named("reel::types::Mask"),
                    named("reel::types::Effect"),
                ])),
            ),
            ("mask_softness", number()),
            ("mask_invert", TypeHint::Bool),
            ("mask_x", number()),
            ("mask_y", number()),
            ("skip", activity::skip_type()),
            ("owner", super::scopes::owner_type()),
        ],
    );
    api.native_mut("reel::stage::transition")
        .returns_callback("change");
}

use crate::reading::ReadingId;
use aside_vm::executor::FrameId;
use aside_vm::{Heap, HeapReservation, ValueTag};
use reel_ui::{
    frame::RetainedScene,
    stage::{MaskProgram, NodeId, NodeKind, effect::EffectInstance, particles::ParticleCurve},
};
use std::sync::Arc;

const OWNER: u32 = 0;
const CHANGE: u32 = 2;
const RETURNED: u32 = 3;

/// Identifies the one accepted drawing being copied for a session transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransitionId {
    session: SessionIdentity,
    serial: u64,
}

/// Current script and presentation phase, exposed for host diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransitionPhase {
    OldPending,
    Changing,
    NewPending,
    Playing,
    FinalPending,
}

/// A candidate's transition metadata. It owns no scene, image, or script state.
#[derive(Clone, Copy, Debug)]
pub struct TransitionReceipt {
    id: TransitionId,
    phase: TransitionPhase,
    old_request: Option<u64>,
}

/// What accepting this candidate did to the transition.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransitionAcceptance {
    /// No outstanding boundary matched this receipt.
    Ignored,
    /// Copy the accepted old picture and report its result using this ID.
    Retain(TransitionId),
    /// The first target frame started the playback clock.
    Started,
    /// The final target frame released the script and its input gate.
    Finished,
}

/// Program and parameters owned by the transition and borrowed through its view.
pub struct TransitionMask {
    /// The portable coverage program, which may use zero or more images.
    pub program: Arc<MaskProgram>,
    /// Softness of the shorthand image threshold.
    pub softness: f32,
    /// Whether to reverse the shorthand mask ranks.
    pub invert: bool,
    /// Horizontal and vertical offsets in mask coordinates.
    pub offset: [f32; 2],
    _charge: HeapReservation,
}

/// Borrow the current appearance. The receipt can outlive this view across host turns.
#[derive(Clone, Copy)]
pub struct TransitionView<'a> {
    session: SessionIdentity,
    state: &'a TransitionState,
    old_request: Option<u64>,
    /// Stage subtree, or the whole stage when absent.
    pub target: Option<NodeId>,
    /// Old drawing once its retention has completed.
    pub previous: Option<&'a RetainedScene>,
    /// Active mask, present only while an old drawing needs composition.
    pub mask: Option<&'a TransitionMask>,
    /// Active scalar effect mask, present only while an old drawing needs composition.
    pub mask_effect: Option<&'a Arc<EffectInstance>>,
}

impl TransitionView<'_> {
    /// The current phase, independent of the eased coverage value.
    pub fn phase(&self) -> TransitionPhase {
        self.state.phase
    }

    /// Sample coverage for drawing. Input gates and image demand only need the view.
    pub fn progress(&self) -> f64 {
        match self.state.phase {
            TransitionPhase::FinalPending => 1.,
            TransitionPhase::Playing => self
                .state
                .easing
                .sample(self.state.elapsed / self.state.duration)
                .clamp(0., 1.),
            _ => 0.,
        }
    }

    /// Bind this view to the presentation request actually recorded by the host.
    /// An older projection cannot provide a subsequently requested picture.
    pub fn receipt(&self, presentation_request: u64) -> TransitionReceipt {
        TransitionReceipt {
            id: TransitionId {
                session: self.session,
                serial: self.state.serial,
            },
            phase: self.state.phase,
            old_request: self
                .old_request
                .filter(|request| *request <= presentation_request),
        }
    }
}

enum OldDrawing {
    Absent,
    Requested(u64),
    Retaining,
    Ready(Arc<RetainedScene>),
}

enum TransitionEasing {
    Named(Easing),
    Curve(ParticleCurve),
}

impl TransitionEasing {
    fn read(heap: &Heap, value: Value) -> Result<Self, AdapterError> {
        if heap
            .info(value)
            .is_ok_and(|info| info.kind == aside_vm::ObjectKind::Host)
        {
            if aside_std::sample_curve(heap, value, 0.)? != 0.
                || aside_std::sample_curve(heap, value, 1.)? != 1.
            {
                return Err(AdapterError::Input(
                    "transition curve must sample to 0 at time 0 and 1 at time 1",
                ));
            }
            let count = aside_std::curve_key_count(heap, value)?;
            let mut keys = Vec::with_capacity(count as usize);
            for index in 0..count {
                keys.push(aside_std::curve_key(heap, value, index)?);
            }
            Ok(Self::Curve(ParticleCurve::new(keys)))
        } else {
            Ok(Self::Named(Easing::read(heap, value)?))
        }
    }

    fn sample(&self, t: f64) -> f64 {
        if t == 0. || t == 1. {
            return t;
        }
        match self {
            Self::Named(easing) => easing.sample(t),
            Self::Curve(curve) => curve.sample(t),
        }
    }
}

struct TransitionState {
    serial: u64,
    task: TaskId,
    frame: FrameId,
    root: RootToken,
    wait: Option<WaitId>,
    phase: TransitionPhase,
    duration: f64,
    easing: TransitionEasing,
    elapsed: f64,
    last_time: f64,
    finished: bool,
    skip_reading: Option<ReadingId>,
}

struct Transition {
    state: TransitionState,
    target: Option<NodeId>,
    old: OldDrawing,
    mask: Option<TransitionMask>,
    mask_effect: Option<Arc<EffectInstance>>,
}

#[derive(Default)]
pub(super) struct Transitions {
    serial: u64,
    revision: u64,
    live: ChargedQueue<Transition>,
    time: f64,
    round: Option<(f64, usize)>,
    skipping: Option<ReadingId>,
    finish: Option<(ReadingId, usize)>,
    checked_lifetimes: Option<LifetimeRevisions>,
}

impl Transitions {
    pub(super) fn clear(&mut self) {
        let had_live = !self.live.is_empty();
        self.live = Default::default();
        self.time = 0.;
        self.round = None;
        self.skipping = None;
        self.finish = None;
        self.checked_lifetimes = None;
        if had_live {
            self.changed();
        }
    }
    fn changed(&mut self) {
        self.revision += 1;
    }
    pub fn needs_time(&self) -> bool {
        self.live
            .iter()
            .any(|t| t.state.phase == TransitionPhase::Playing && !t.state.finished)
    }
    pub fn active(&self) -> bool {
        !self.live.is_empty()
    }
    pub fn pending(&self, time: f64) -> bool {
        self.finish.is_some() || self.time_pending(time)
    }
    fn time_pending(&self, time: f64) -> bool {
        self.round.is_some() || (self.needs_time() && time > self.time)
    }
    fn advance(&mut self, time: f64, work: u32) -> ActivityProgress {
        if !self.time_pending(time) {
            return ActivityProgress::default();
        }
        let (time, mut cursor) = self.round.unwrap_or((time, 0));
        let mut changed = false;
        let mut used = 0;
        while cursor < self.live.len() && used < work {
            let transition = &mut self.live[cursor];
            cursor += 1;
            used += 1;
            let state = &mut transition.state;
            if state.phase != TransitionPhase::Playing || state.finished {
                continue;
            }
            // Acceptance may be newer than the latest activity sample. Earlier
            // maintenance must neither consume preparation time nor rewind it.
            let time = time.max(state.last_time);
            let elapsed = (state.elapsed + (time - state.last_time)).min(state.duration);
            state.last_time = time;
            if state.elapsed != elapsed {
                state.elapsed = elapsed;
                changed = true;
            }
            if state.elapsed == state.duration {
                state.phase = TransitionPhase::FinalPending;
                changed = true;
            }
        }
        if changed {
            self.changed();
        }
        self.round = (cursor < self.live.len()).then_some((time, cursor));
        if self.round.is_none() {
            self.time = time;
        }
        ActivityProgress {
            work: used,
            pending: self.round.is_some(),
            woke: changed,
        }
    }
}

impl Session {
    fn transition_value(&self, index: usize, slot: u32) -> Result<Value, AdapterError> {
        let heap = self.vm.heap();
        Ok(heap.sequence_get(
            heap.root_value(self.fg.transitions.live[index].state.root)?,
            slot,
        )?)
    }

    fn transition_index(&self, id: TransitionId) -> Option<usize> {
        if !self.accepts(id.session) {
            return None;
        }
        // New serials append to the queue. Retirement preserves the surviving order.
        self.fg.transitions
            .live
            .items()
            .binary_search_by_key(&id.serial, |entry| entry.state.serial)
            .ok()
    }

    fn transition_owner_live(&self, index: usize) -> Result<bool, AdapterError> {
        let entry = &self.fg.transitions.live[index];
        if entry.state.finished {
            return Ok(true);
        }
        Ok(
            scopes::owner_live(self.vm.heap(), self.transition_value(index, OWNER)?)
                && entry
                    .target
                    .is_none_or(|target| self.fg.stage.scene.node(target).is_some()),
        )
    }

    pub(super) fn transitions_pending(&self) -> bool {
        if self.fg.transitions.checked_lifetimes == Some(self.lifetime_revisions()) {
            return false;
        }
        (0..self.fg.transitions.live.len()).any(|index| {
            !self
                .transition_owner_live(index)
                .expect("live transition root")
        })
    }

    fn close_transition(&mut self, index: usize) -> Result<(), AdapterError> {
        let transition = self.fg.transitions.live.remove(index).unwrap();
        self.vm.heap_mut().release_root(transition.state.root)?;
        self.fg.transitions.changed();
        if let Some((_, cursor)) = &mut self.fg.transitions.round
            && index < *cursor
        {
            *cursor -= 1;
        }
        if let Some((_, cursor)) = &mut self.fg.transitions.finish
            && index < *cursor
        {
            *cursor -= 1;
        }
        if self.fg.transitions.live.is_empty() {
            self.fg.transitions.live = Default::default();
            self.fg.transitions.round = None;
            self.fg.transitions.finish = None;
        }
        Ok(())
    }

    pub(super) fn cancel_task_transitions(
        &mut self,
        task: TaskId,
        after: Option<FrameId>,
    ) -> Result<(), AdapterError> {
        for index in (0..self.fg.transitions.live.len()).rev() {
            let state = &self.fg.transitions.live[index].state;
            if state.task == task && after.is_none_or(|frame| state.frame.0 > frame.0) {
                self.close_transition(index)?;
            }
        }
        Ok(())
    }

    pub(super) fn maintain_transitions(&mut self) -> Result<(), AdapterError> {
        let lifetimes = self.lifetime_revisions();
        if self.fg.transitions.checked_lifetimes == Some(lifetimes) {
            return Ok(());
        }
        let mut index = 0;
        while index < self.fg.transitions.live.len() {
            if self.transition_owner_live(index)? {
                index += 1;
                continue;
            }
            let state = &self.fg.transitions.live[index].state;
            let (task, frame) = (state.task, state.frame);
            self.cancel_native_region(task, frame)?;
            self.close_transition(index)?;
        }
        // Cancellation can retire another owner; observe that on the next turn.
        self.fg.transitions.checked_lifetimes = Some(lifetimes);
        Ok(())
    }

    pub fn transition_revision(&self) -> u64 {
        self.fg.transitions.revision
    }

    pub(super) fn sync_effect_reading(&mut self) {
        let skipping = self.reading.skipping_effects();
        self.fg.activities.set_skipping(skipping);
        if self.fg.transitions.skipping != skipping {
            self.fg.transitions.skipping = skipping;
            if let Some(reading) = skipping
                && self.fg.transitions.active()
            {
                self.fg.transitions.finish = Some((reading, 0));
            }
        }
    }

    pub(super) fn advance_transitions(
        &mut self,
        budget: u32,
    ) -> Result<ActivityProgress, AdapterError> {
        let mut used = 0;
        let mut changed = false;
        if let Some((reading, mut index)) = self.fg.transitions.finish {
            while index < self.fg.transitions.live.len() && used < budget {
                changed |= self.finish_transition(index, reading)?;
                used += 1;
                index += 1;
            }
            self.fg.transitions.finish =
                (index < self.fg.transitions.live.len()).then_some((reading, index));
            if changed {
                self.fg.transitions.changed();
            }
            if self.fg.transitions.finish.is_some() {
                return Ok(ActivityProgress {
                    work: used,
                    pending: true,
                    woke: changed,
                });
            }
        }
        let mut progress = self
            .fg.transitions
            .advance(self.fg.activities.time(), budget - used);
        progress.work += used;
        progress.woke |= changed;
        Ok(progress)
    }

    fn finish_transition(
        &mut self,
        index: usize,
        reading: ReadingId,
    ) -> Result<bool, AdapterError> {
        let state = &self.fg.transitions.live[index].state;
        if state.skip_reading != Some(reading)
            || state.duration == 0.
            || state.phase == TransitionPhase::FinalPending
            || !self.transition_owner_live(index)?
        {
            return Ok(false);
        }
        let entry = &mut self.fg.transitions.live[index];
        let state = &mut entry.state;
        state.duration = 0.;
        state.elapsed = 0.;
        entry.old = OldDrawing::Absent;
        entry.mask = None;
        state.phase = match state.phase {
            TransitionPhase::OldPending => {
                if let Some(wait) = state.wait.take()
                    && self.vm.wait_is_pending(wait)
                {
                    self.vm.complete(wait, VmCompletion::Ready(Value::NULL))?;
                }
                TransitionPhase::Changing
            }
            TransitionPhase::Changing => TransitionPhase::Changing,
            _ => TransitionPhase::FinalPending,
        };
        Ok(true)
    }

    /// Whether a requested old picture still needs an accepted candidate.
    pub fn transition_frame_pending(&self) -> bool {
        self.active()
            && self
                .fg.transitions
                .live
                .iter()
                .any(|entry| matches!(entry.old, OldDrawing::Requested(_)))
    }

    /// Project each unfinished transition for the current candidate.
    pub fn transition_views(&self) -> impl Iterator<Item = TransitionView<'_>> + Clone + '_ {
        self.fg.transitions.live.iter().filter_map(|entry| {
            if entry.state.finished {
                return None;
            }
            let (old_request, previous) = match &entry.old {
                OldDrawing::Requested(request) => (Some(*request), None),
                OldDrawing::Ready(drawing) => (None, Some(drawing.as_ref())),
                OldDrawing::Absent | OldDrawing::Retaining => (None, None),
            };
            Some(TransitionView {
                session: self.owner.identity,
                state: &entry.state,
                old_request,
                target: entry.target,
                previous,
                mask: previous.and(entry.mask.as_ref()),
                mask_effect: previous.and(entry.mask_effect.as_ref()),
            })
        })
    }

    fn pending_retention(&self, id: TransitionId) -> Result<Option<(usize, WaitId)>, AdapterError> {
        let Some(index) = self.transition_index(id) else {
            return Ok(None);
        };
        let transition = &self.fg.transitions.live[index];
        let Some(wait) = transition.state.wait else {
            return Ok(None);
        };
        if matches!(transition.old, OldDrawing::Retaining)
            && self.vm.wait_is_pending(wait)
            && self.transition_owner_live(index)?
        {
            Ok(Some((index, wait)))
        } else {
            Ok(None)
        }
    }

    /// Whether the host should keep copying this accepted picture.
    pub fn transition_request_pending(&self, id: TransitionId) -> Result<bool, AdapterError> {
        Ok(self.pending_retention(id)?.is_some())
    }

    /// Deliver the result of a previously accepted retention request.
    /// Cancellation and repeated completions leave the transition unchanged.
    pub(super) fn complete_transition_request(
        &mut self,
        id: TransitionId,
        result: Result<Arc<RetainedScene>, String>,
    ) -> Result<bool, AdapterError> {
        let Some((index, wait)) = self.pending_retention(id)? else {
            return Ok(false);
        };
        let (drawing, completion) = match result {
            Ok(previous) => (
                OldDrawing::Ready(previous),
                VmCompletion::Ready(Value::NULL),
            ),
            Err(message) => (
                OldDrawing::Absent,
                VmCompletion::Error(aside_vm::NewFault {
                    value: self.vm.heap_mut().alloc_string(&message)?,
                    code: aside_vm::FaultCode::core(FaultKind::InvalidState),
                    cause: None,
                }),
            ),
        };
        self.vm.complete(wait, completion)?;
        let transition = &mut self.fg.transitions.live[index];
        transition.old = drawing;
        transition.state.wait = None;
        self.fg.transitions.changed();
        Ok(true)
    }

    /// Confirm only the receipt carried by an accepted candidate. Multiple
    /// candidates may refer to the same old picture, but only one can claim it.
    /// The playback clock starts at acceptance in session-logical seconds.
    pub fn accept_transition(
        &mut self,
        receipt: TransitionReceipt,
        accepted_time: f64,
    ) -> Result<TransitionAcceptance, AdapterError> {
        use TransitionAcceptance::{Finished, Ignored, Retain, Started};

        if !accepted_time.is_finite() || accepted_time < 0. {
            return Err(AdapterError::Input("invalid transition presentation time"));
        }
        let Some(index) = self.transition_index(receipt.id) else {
            return Ok(Ignored);
        };
        if !self.transition_owner_live(index)? {
            return Ok(Ignored);
        }
        let entry = &mut self.fg.transitions.live[index];
        let state = &mut entry.state;
        if state.phase != receipt.phase || state.finished {
            return Ok(Ignored);
        }
        let accepted = match state.phase {
            TransitionPhase::OldPending => {
                let OldDrawing::Requested(request) = entry.old else {
                    return Ok(Ignored);
                };
                if receipt.old_request != Some(request)
                    || !state.wait.is_some_and(|wait| self.vm.wait_is_pending(wait))
                {
                    return Ok(Ignored);
                }
                entry.old = OldDrawing::Retaining;
                return Ok(Retain(receipt.id));
            }
            TransitionPhase::NewPending => {
                state.phase = TransitionPhase::Playing;
                state.last_time = accepted_time.max(self.fg.activities.time());
                Started
            }
            TransitionPhase::FinalPending => {
                let wait = state.wait.expect("final frame wait");
                self.vm.complete(wait, VmCompletion::Ready(Value::NULL))?;
                state.wait = None;
                state.finished = true;
                Finished
            }
            TransitionPhase::Changing | TransitionPhase::Playing => return Ok(Ignored),
        };
        self.fg.transitions.changed();
        Ok(accepted)
    }

    fn transition_target(&self, value: Value) -> Result<Option<NodeId>, AdapterError> {
        if value.tag() == ValueTag::Null {
            return Ok(None);
        }
        let target = self.fg.stage.id(self.vm.heap(), value)?;
        let mut ancestor = target;
        loop {
            let node = self.fg.stage.scene.node(ancestor).unwrap();
            if matches!(node.kind, NodeKind::Cursor) {
                return Err(AdapterError::Input(
                    "transition target must be in the stage body",
                ));
            }
            let Some(parent) = node.parent else {
                break;
            };
            ancestor = parent;
        }
        if Some(ancestor) != self.fg.stage.scene.root() {
            return Err(AdapterError::Input("transition target must be mounted"));
        }
        Ok(Some(target))
    }

    fn transition_targets_overlap(&self, a: Option<NodeId>, b: Option<NodeId>) -> bool {
        let (Some(a), Some(b)) = (a, b) else {
            return true;
        };
        let contains = |ancestor, mut current| {
            loop {
                if ancestor == current {
                    return true;
                }
                let Some(node) = self.fg.stage.scene.node(current) else {
                    return false;
                };
                if matches!(node.kind, NodeKind::Popup(_)) {
                    return false;
                }
                let Some(parent) = node.parent else {
                    return false;
                };
                current = parent;
            }
        };
        contains(a, b) || contains(b, a)
    }

    /// Apply the author's scene change once without capturing a blend during seeking.
    pub(super) fn apply_change(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        match ticket.input {
            NativeInput::Entry => {
                self.call_script(ticket, self.vm.host_arguments(ticket)?[0], &[], 0, &[])
            }
            NativeInput::CallbackReturned => {
                self.respond_ready(ticket, self.vm.host_resume_value(ticket)?)
            }
            NativeInput::CallbackFault => self.respond(
                ticket,
                HostResponse::ForwardFault(self.vm.host_callback_fault(ticket)?.unwrap().id),
            ),
            _ => Err(AdapterError::Input("transition change cancelled")),
        }
    }
    pub(super) fn dispatch_transition(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        if ticket.input == NativeInput::Entry {
            if ticket.context.no_wait || ticket.context.init || ticket.context.derived {
                return Err(VmError::Effect.into());
            }
            let args = self.vm.host_arguments(ticket)?;
            let change = args[0];
            let target_value = args[1];
            let target = self.transition_target(target_value)?;
            let duration = stage::nonnegative(self.vm.heap(), args[2])?;
            let skip_reading = activity::skip_finishes(self.vm.heap(), args[9])?
                .then_some(self.reading.fg.reading_id);
            let duration =
                if skip_reading.is_some() && self.reading.skipping_effects() == skip_reading {
                    0.
                } else {
                    duration
                };
            let easing = TransitionEasing::read(self.vm.heap(), args[3])?;
            let mask_value = args[4];
            stage::validate_mask(self.vm.heap(), mask_value)?;
            let mut mask = None;
            let mut mask_effect = None;
            if mask_value.tag() != ValueTag::Null {
                if effects::mask_effect(self.vm.heap(), mask_value)? {
                    let instance = self
                        .fg
                        .stage
                        .project_mask_effect(self.vm.heap(), mask_value)?;
                    if duration > 0. {
                        mask_effect = Some(instance);
                    }
                } else {
                    let program = masks::project(self.vm.heap(), mask_value)?;
                    if duration > 0. {
                        mask = Some(program);
                    }
                }
            }
            let mask_softness = stage::nonnegative(self.vm.heap(), args[5])?;
            let mask_invert = args[6]
                .as_bool()
                .ok_or(AdapterError::Input("mask_invert requires bool"))?;
            let mask_x = stage::mask_offset(self.vm.heap(), args[7])?;
            let mask_y = stage::mask_offset(self.vm.heap(), args[8])?;
            let owner = self.activity_owner(ticket.task, args[10])?;
            if self.vm.callable_has_parameters(change)? {
                return Err(AdapterError::Input(
                    "transition change requires a zero-argument callback",
                ));
            }
            if self.fg.transitions.live.iter().any(|entry| {
                !entry.state.finished && self.transition_targets_overlap(target, entry.target)
            }) {
                return Err(AdapterError::Input(
                    "transition target overlaps an active transition",
                ));
            }
            let serial = self
                .fg.transitions
                .serial
                .checked_add(1)
                .ok_or(AdapterError::Input("transition identity exhausted"))?;
            // The projected program owns its data. Charge it for the lifetime of the
            // transition instead of rooting the author's expression graph.
            let mask = if let Some(program) = mask {
                let charge = self
                    .vm
                    .heap()
                    .budget_usage()
                    .reserve(program.storage_bytes() as u64)?;
                Some(TransitionMask {
                    program,
                    softness: mask_softness.min(f32::MAX as f64) as f32,
                    invert: mask_invert,
                    offset: [mask_x as f32, mask_y as f32],
                    _charge: charge,
                })
            } else {
                None
            };
            self.fg.transitions.live.reserve_one(self.vm.heap())?;
            let heap = self.vm.heap_mut();
            let state = heap.alloc_array(&[owner, target_value, change, Value::NULL])?;
            let root = heap.add_root(self.fg.root_owner, RootKind::Host, state)?;
            if let Err(error) = self.continue_at(ticket, 0, &[state]) {
                self.vm.heap_mut().release_root(root)?;
                return Err(error);
            }
            self.fg.transitions.serial = serial;
            self.fg.transitions.checked_lifetimes = None;
            self.fg.transitions.live.push_reserved(Transition {
                state: TransitionState {
                    serial,
                    task: ticket.task,
                    frame: ticket.frame,
                    root,
                    wait: None,
                    phase: if duration == 0. {
                        TransitionPhase::Changing
                    } else {
                        TransitionPhase::OldPending
                    },
                    duration,
                    easing,
                    elapsed: 0.,
                    last_time: self.fg.activities.time(),
                    finished: false,
                    skip_reading,
                },
                target,
                old: OldDrawing::Absent,
                mask,
                mask_effect,
            });
            self.fg.transitions.changed();
        } else if ticket.input == NativeInput::CallbackCancelled {
            let value = self.vm.heap_mut().alloc_string("TransitionCancelled")?;
            self.respond(
                ticket,
                HostResponse::Error(aside_vm::NewFault {
                    value,
                    code: aside_vm::FaultCode::core(FaultKind::Cancelled),
                    cause: None,
                }),
            )?;
        } else {
            let index = self
                .fg.transitions
                .live
                .iter()
                .position(|entry| {
                    entry.state.task == ticket.task && entry.state.frame == ticket.frame
                })
                .ok_or(AdapterError::Input("transition continuation is missing"))?;
            match ticket.input {
                NativeInput::CallbackFault | NativeInput::WaitingFault => {
                    let fault = self.vm.host_callback_fault(ticket)?.unwrap().id;
                    self.close_transition(index)?;
                    self.respond(ticket, HostResponse::ForwardFault(fault))?;
                }
                NativeInput::CallbackReturned => {
                    let result = self.vm.host_resume_value(ticket)?;
                    let state = self
                        .vm
                        .heap()
                        .root_value(self.fg.transitions.live[index].state.root)?;
                    self.vm.heap_mut().set_field(state, RETURNED, result)?;
                    let entry = &mut self.fg.transitions.live[index];
                    entry.state.phase = if entry.state.duration == 0. {
                        TransitionPhase::FinalPending
                    } else {
                        TransitionPhase::NewPending
                    };
                    self.wait_for_transition(ticket, index)?;
                }
                NativeInput::WaitingReturned
                    if self.fg.transitions.live[index].state.phase
                        == TransitionPhase::FinalPending =>
                {
                    let value = self.transition_value(index, RETURNED)?;
                    self.close_transition(index)?;
                    self.respond_ready(ticket, value)?;
                }
                NativeInput::Continue { .. } | NativeInput::WaitingReturned => {
                    let phase = self.fg.transitions.live[index].state.phase;
                    if phase == TransitionPhase::OldPending
                        && matches!(self.fg.transitions.live[index].old, OldDrawing::Absent)
                    {
                        let request = self.fg.results.request_presentation()?;
                        self.fg.transitions.live[index].old = OldDrawing::Requested(request);
                        self.wait_for_transition(ticket, index)?;
                    } else {
                        let closure = self.transition_value(index, CHANGE)?;
                        let value = self
                            .vm
                            .heap()
                            .root_value(self.fg.transitions.live[index].state.root)?;
                        self.fg.transitions.live[index].state.phase = TransitionPhase::Changing;
                        self.call_script(ticket, closure, &[], 1, &[value])?;
                        self.fg.transitions.changed();
                    }
                }
                _ => return Err(AdapterError::Input("unexpected transition continuation")),
            }
        }
        Ok(())
    }

    fn wait_for_transition(
        &mut self,
        ticket: HostTicket,
        index: usize,
    ) -> Result<(), AdapterError> {
        let wait = ticket.wait_id();
        self.fg.transitions.live[index].state.wait = Some(wait);
        self.respond(ticket, HostResponse::Pending(wait))?;
        self.fg.transitions.changed();
        Ok(())
    }

    pub(super) fn reject_transition(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        if let Some(index) =
            self.fg.transitions.live.iter().position(|entry| {
                entry.state.task == ticket.task && entry.state.frame == ticket.frame
            })
        {
            self.close_transition(index)?;
        }
        Ok(())
    }
}
