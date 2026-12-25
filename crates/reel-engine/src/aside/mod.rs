//! Bounded session/VM coordination with trusted native admission.
//!
//! A player drives one bounded slice per turn and dispatches the returned native
//! ticket through its trusted registry. The adapter owns the main TaskId, each
//! wait association and all independently retained result/key roots. It never
//! interprets bytecode or assumes a dict's private storage layout.
mod activity;
mod assets;
mod media;
pub use activity::ActivityProgress;
mod budget;
mod cadence;
mod callbacks;
mod scheduler;
pub use budget::{CollectionRetry, NativeBudget, SessionBudget};
use scheduler::{CallReader, CallbackTarget, NativeCall};
pub mod capture;
pub mod checkpoint;
mod game;
mod host_tag;
mod input_hints;
pub use game::GameSettings;
mod choice;
mod content_identity;
pub mod data;
mod dialogue;
mod keys;
mod layered_image;
mod lifecycle;
mod lists;
mod localization;
mod location;
mod model;
mod narrative;
mod observable;
mod pages;
mod particles;
mod queue;
mod registry;
mod results;
mod scopes;
pub mod transitions;
pub use results::geometry::{
    GeometryQuery, GeometryReplies, GeometryReply, NodeGeometry, RevealProjection,
};
mod conditions;
mod effects;
mod gradients;
mod masks;
mod rich_text;
pub mod saves;
pub mod source;
mod stage;
mod story_wait;
#[cfg(test)]
mod tests;
mod text;
mod views;
pub mod window;

use crate::{
    DialogueLineInput, InteractionId, OwnerHandle, OwnerRetirementRequirements, Session,
    SessionError, SessionIdentity,
};
pub use aside_vm::executor::{
    DeliveryId, FaultKind, HostTicket, ResourceBlocked, RunOutcome, SliceBudget, TaskId, VmError,
    VmLimits,
};
pub use aside_vm::{FaultInfo, GcBudget, GcProgress};
use aside_vm::{
    HeapError, RootKind, RootOwner, RootToken, SessionEpoch, Value,
    bytecode::{Context, Effects, FunctionId, VerifiedProgram},
    executor::{
        Completion as VmCompletion, Continuation, FaultRetention, HostResponse, NativeInput, Vm,
        WaitId,
    },
};

mod error;
pub use error::AdapterError;

// Reel continuations keep the active fault chain across script calls and work slices.
fn native_continuation(stage: u64, values: &[Value]) -> Continuation<'_> {
    Continuation {
        version: 1,
        stage,
        values,
        faults: FaultRetention::Preserve,
    }
}

// Vm::load has already validated and indexed every registered type in this heap.
fn set_host_type(heap: &mut aside_vm::Heap, value: Value, name: &str) -> Result<(), HeapError> {
    heap.set_host_type(value, heap.host_type(name)?)
}

/// Outcome of one native slice. After `Decoding` or `BudgetYield`, resume
/// through [`SessionVm::step`] and dispatch the ticket it returns. The native
/// may keep the current ticket or install a VM continuation with a new one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeDispatch {
    Ready {
        work: u32,
    },
    Decoding {
        work: u32,
    },
    /// The next indivisible step needs at least `required_work` units.
    BudgetYield {
        work: u32,
        required_work: u32,
    },
    Published {
        interaction: InteractionId,
        work: u32,
    },
}

impl NativeDispatch {
    fn need_work(required_work: u32) -> Self {
        Self::BudgetYield {
            work: 0,
            required_work,
        }
    }
}

#[derive(Debug)]
pub enum SessionStep {
    Vm(RunOutcome),
    Progress,
    Idle,
}

/// Owns the story and node callback tasks, their waits and retirement obligations.
/// Native tickets must belong to an admitted live task; dispatch never selects
/// work by the VM's most recently active task.
pub struct SessionVm {
    // Loading and replacing a session moves its owner through several layers.
    // Keep the VM and its inline caches off those callers' stacks.
    vm: Box<Vm>,
    natives: dispatch::Bindings,
    origins: Vec<location::Origin>,
    resume: aside_vm::resume::VerifiedResumeTable,
    flow: checkpoint::FlowRuntime,
    phase: lifecycle::Phase,
    owner: OwnerHandle,
    root_owner: RootOwner,
    scheduler: scheduler::Scheduler,
    scopes: scopes::Scopes,
    transitions: transitions::Transitions,
    // Constructed speech handles and their VM objects, without production counters.
    #[cfg(test)]
    speech_costs: [usize; 2],
    stage: stage::StageBinding,
    activities: activity::Activities,
    results: results::Results,
    requests: Requests,
    // A replacement can adopt history only after the old requests are closed.
    history: Option<saves::HistoryWindow>,
    window: window::Window,
    particles: particles::Particles,
    media: media::Media,
    translations: localization::Translations,
    game: std::sync::Arc<GameSettings>,
    narratives: narrative::Contexts,
}

// Every pending producer keeps the session alive after main returns, and
// drops its local queue when publication closes. Host-claimed writes outlive
// these response slots. The root scan releases their VM handles separately.
#[derive(Default)]
struct Requests {
    saves: saves::Saves,
    captures: capture::Captures,
    assets: assets::AssetReads,
}

impl Requests {
    fn active(&self) -> bool {
        self.saves.active() || self.captures.active() || self.assets.active()
    }

    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct LifetimeRevisions {
    pub(super) host: u64,
    pub(super) stage: u64,
}

mod dispatch;

impl SessionVm {
    /// Bounds only accepted input waiting for an asynchronous editor operation.
    /// Ordinary typing/paste retain their usual text capacity. Existing accepted
    /// queues keep their admission limits until drained; new queues use this value.
    pub fn set_text_input_editing_limits(
        &mut self,
        limits: reel_ui::widgets::TextInputEditingLimits,
    ) {
        self.stage.editing_limits = limits;
    }
    /// Admit a source compilation with its generated locale catalogs through
    /// one loading boundary. Catalog text is shared, parsed only when requested,
    /// and remains available when the host selects another asset loader.
    pub fn load_story(
        session: &Session,
        story: source::CompiledStory,
        limits: VmLimits,
    ) -> Result<Self, AdapterError> {
        story.validate()?;
        let mut vm =
            Self::load_program(session, story.program, story.resume, story.catalogs, limits)?;
        vm.stage.set_effect_products(vm.vm.heap(), story.effects)?;
        Ok(vm)
    }
    /// Share the current compilation with a fresh session. The host selects
    /// both entry points, checked by [`Self::load_story`] before execution.
    pub fn story_for_entry(
        &self,
        initializer: source::StoryFunction,
        entry: source::StoryFunction,
    ) -> source::CompiledStory {
        source::CompiledStory {
            program: self.vm.program().clone(),
            resume: self.resume.clone(),
            initializer,
            entry,
            catalogs: self.translations.products(),
            effects: self.stage.effect_products.clone(),
        }
    }
    /// Share current-code continuation metadata when starting or restoring this story.
    pub fn resume_table(&self) -> &aside_vm::resume::VerifiedResumeTable {
        &self.resume
    }
    /// Start a bare program without story continuation metadata.
    pub fn load(
        session: &Session,
        program: VerifiedProgram,
        limits: VmLimits,
    ) -> Result<Self, AdapterError> {
        let resume = program
            .verify_resume(Default::default(), source::types(), Default::default())
            .expect("the empty continuation table is valid for every verified program");
        Self::load_program(session, program, resume, Default::default(), limits)
    }
    fn load_program(
        session: &Session,
        program: VerifiedProgram,
        resume: aside_vm::resume::VerifiedResumeTable,
        catalogs: std::sync::Arc<source::CatalogProducts>,
        limits: VmLimits,
    ) -> Result<Self, AdapterError> {
        let support = aside_host::runtime_support(
            &program,
            source::contracts(),
            source::types(),
            &registry::capabilities(),
        )?;
        let owner = session.root_owner();
        if !session.is_owner_live(owner) {
            return Err(AdapterError::Input("owner revoked"));
        }
        let vm = Box::new(Vm::load(
            program,
            support,
            limits,
            SessionEpoch(owner.identity.epoch.0),
        )?);
        let stage = stage::StageBinding::new(vm.heap())?;
        let natives = dispatch::resolve(vm.program())?;
        Ok(Self {
            vm,
            natives,
            origins: Vec::new(),
            resume,
            flow: checkpoint::FlowRuntime::default(),
            phase: lifecycle::Phase::Active,
            owner,
            root_owner: RootOwner(owner.owner_id().0),
            scheduler: scheduler::Scheduler::default(),
            scopes: scopes::Scopes::default(),
            transitions: transitions::Transitions::default(),
            #[cfg(test)]
            speech_costs: [0; 2],
            stage,
            activities: activity::Activities::default(),
            results: results::Results::default(),
            requests: Requests::default(),
            history: None,
            window: window::Window::default(),
            particles: particles::Particles::default(),
            media: media::Media::default(),
            translations: localization::Translations::new(catalogs),
            game: std::sync::Arc::new(GameSettings::default()),
            narratives: narrative::Contexts::default(),
        })
    }

    pub fn vm(&self) -> &Vm {
        &self.vm
    }
    pub fn logical_time(&self) -> f64 {
        self.activities.time()
    }

    /// Format a still-rooted fault's author value without traversing object graphs.
    pub fn format_fault_value(&self, fault: FaultInfo) -> Result<String, AdapterError> {
        use aside_vm::{ObjectKind, ValueTag};

        let heap = self.vm.heap();
        let value = heap.fault_value(fault.id)?;
        Ok(match value.tag() {
            ValueTag::Null => "null".into(),
            ValueTag::Bool => value.as_bool().unwrap().to_string(),
            ValueTag::Int => heap
                .as_int(value)
                .ok_or(aside_vm::HeapError::InvalidHandle)?
                .to_string(),
            ValueTag::Float => value.as_float().unwrap().to_string(),
            ValueTag::Object => {
                let info = heap.info(value)?;
                if info.kind == ObjectKind::String {
                    text::read_string(heap, value)?
                } else if info.kind == ObjectKind::CoreError {
                    let error = heap.core_error_info(value)?;
                    if error.details.tag() == ValueTag::Object
                        && heap.info(error.details)?.kind == ObjectKind::String
                    {
                        text::read_string(heap, error.details)?
                    } else {
                        error.message.into()
                    }
                } else if let Some(ty) = info.kind.builtin_type() {
                    format!("<{}>", ty.name())
                } else {
                    format!("<{:?}>", info.kind)
                }
            }
        })
    }
    /// Last projected stage revision containing an application update.
    /// Compare with the host's consumed watermark before merging stage versions.
    /// Revisions produced without a projection boundary are application updates.
    pub fn stage_authored_revision(&self) -> u64 {
        self.stage.authored_revision()
    }
    pub fn stage(&self) -> &reel_ui::stage::Stage {
        &self.stage.scene
    }

    pub(super) fn reactive_settled(&self) -> bool {
        self.scheduler.derived().is_none() && !self.vm.heap().derived_pending()
    }

    pub(super) fn lifetime_revisions(&self) -> LifetimeRevisions {
        LifetimeRevisions {
            host: self.vm.heap().host_retirement_revision(),
            stage: self.stage.retirement_revision,
        }
    }

    pub(super) fn note_owner_retired(&mut self) {
        self.results.owners_changed();
        self.particles.owners_changed();
        self.activities.after_script();
    }

    fn animation_work_pending(&self) -> bool {
        self.activities.pending()
            || self.particles.needs_work(self.stage.retirement_revision)
            || self.transitions.pending(self.activities.time())
    }

    fn cadence_producers_active(&self) -> bool {
        self.particles.needs_time() || self.transitions.needs_time()
    }

    fn publication_pipeline_settled(&self) -> bool {
        self.scheduler.batch_closed() && !self.animation_work_pending()
    }

    /// A whole virtual row has returned and ordinary observers have settled.
    /// The host may now synchronize mounted properties before recording feedback.
    pub fn virtual_feedback_boundary(&self) -> bool {
        if !self.publication_pipeline_settled() || self.scheduler.derived().is_some() {
            return false;
        }
        let mut outputs = self.vm.heap().pending_derived_outputs().peekable();
        outputs.peek().is_some() && outputs.all(|output| self.virtual_feedback_output(output))
    }

    /// Only a committed mounted tree may paint while detached virtual rows wait.
    pub fn virtual_feedback_ready(&self) -> bool {
        self.virtual_feedback_boundary()
            && self
                .stage
                .mounted_properties_current(self.vm.heap())
                .unwrap_or(false)
    }

    /// Publish the properties of the same mounted objects after script work.
    pub fn sync_stage(&mut self, session: &Session) -> Result<(), AdapterError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::UiStageSync);
        self.same_session(session)?;
        if !self.reactive_settled() && !self.virtual_feedback_boundary() {
            return Ok(());
        }
        let _properties =
            reel_core::profile::Scope::new(reel_core::profile::Phase::StageProperties);
        self.stage.sync(self.vm.heap_mut())
    }
    /// Author execution has reached a commit boundary and the stage's complete
    /// activity/reactive batch has settled. Synchronous construction and writes
    /// retain their transaction until await, return or another ordinary boundary.
    pub fn stage_ready(&self) -> bool {
        self.publication_pipeline_settled()
            && self.reactive_settled()
            && self.stage.pages_ready(self.vm.heap())
    }
    /// Advance the session's monotonic logical clock, independently of VM slice
    /// timing. Work counts graph nodes, transitions and cleanup steps, each with
    /// fixed-schema property work. Drain pending before publishing the new frame.
    pub fn advance_time(
        &mut self,
        session: &Session,
        seconds: f64,
        work: u32,
    ) -> Result<ActivityProgress, AdapterError> {
        self.live(session)?;
        self.activities.observe_time(seconds)?;
        let sample = self.reactive_settled();
        let media_woke = sample && self.sample_media_positions()?;
        self.sync_effect_reading(session);
        if sample {
            self.particles.begin(seconds)?;
        }
        let particle_work = self.maintain_particles(work)?;
        // An existing time batch keeps its target, even after its first write
        // invalidates observers. New time is sampled only once those observers
        // have settled; cleanup and partially sampled graph work still drain.
        let mut progress = if sample {
            self.activities
                .advance(&mut self.vm, work - particle_work)?
        } else {
            self.activities.drain(&mut self.vm, work - particle_work)?
        };
        progress.work += particle_work;
        progress.woke |= media_woke | self.particles.take_wake();
        if !self.activities.pending() {
            let transition = self.advance_transitions(work - progress.work)?;
            progress.work += transition.work;
            progress.woke |= transition.woke;
            progress.pending |= transition.pending;
        }
        progress.pending |= self.particles.needs_work(self.stage.retirement_revision);
        if self.scheduler.batch_closed() && sample {
            self.sync_narrative(session)?;
        }
        progress.woke |= self.vm.heap().derived_pending() || self.scheduler.derived().is_some();
        Ok(progress)
    }

    pub fn activities_pending(&self) -> bool {
        self.phase.active() && self.animation_work_pending()
    }

    pub fn activities_need_time(&self) -> bool {
        self.phase.active() && (self.activities.needs_time() || self.cadence_producers_active())
    }

    /// Whether active clocks, tweens, particles or transitions require repeated
    /// time sampling. This constant-time query excludes pure delay deadlines;
    /// [`Self::activities_poll_after`] still reports those deadlines normally.
    pub fn continuous_time_pending(&self) -> bool {
        self.phase.active()
            && (self.activities.continuous_time_pending() || self.cadence_producers_active())
    }

    /// Delay from the latest logical sample to the next presentation cadence sample.
    pub fn animation_sample_after(&self) -> std::time::Duration {
        let rate = self
            .game
            .animation_rate(self.window_info().refresh_rate_millihertz);
        rate.map_or(std::time::Duration::ZERO, |rate| {
            cadence::poll_after(self.activities.time(), rate)
        })
    }

    /// Delay from the latest logical sample to the next producer deadline.
    pub fn activities_poll_after(&self) -> Option<std::time::Duration> {
        if !self.phase.active() {
            return None;
        }
        let sampling = self.animation_sample_after();
        let particles = self.cadence_producers_active().then_some(sampling);
        match (self.activities.poll_after(sampling), particles) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Next finite activity endpoint or periodic clock awaited by business code.
    /// Unobserved clock intervals and intermediate animation samples may be
    /// combined while a previous drawing occupies the frame production slot.
    pub fn activities_deadline_after(&self) -> Option<std::time::Duration> {
        (self.phase.active())
            .then(|| self.activities.deadline_poll_after(&self.vm))
            .flatten()
    }

    fn check_ticket(
        &self,
        session: &Session,
        ticket: HostTicket,
    ) -> Result<&[Value], AdapterError> {
        self.live(session)?;
        if self.scheduler.ticket() != Some(ticket)
            || self.task_owner(session, ticket.task) != Some(ticket.owner)
        {
            return Err(AdapterError::Input("foreign or consumed native ticket"));
        }
        // Validate the opaque identity before using even the bound arity.
        Ok(self.vm.host_arguments(ticket)?)
    }

    fn native_call(&mut self, ticket: HostTicket) -> NativeCall<'_> {
        self.scheduler.native_call(&mut self.vm, ticket)
    }

    fn respond(
        &mut self,
        ticket: HostTicket,
        response: HostResponse<'_>,
    ) -> Result<(), AdapterError> {
        self.native_call(ticket).respond(response)
    }

    fn respond_ready(&mut self, ticket: HostTicket, value: Value) -> Result<(), AdapterError> {
        self.respond(ticket, HostResponse::Ready(value))
    }

    fn respond_language_error(
        &mut self,
        ticket: HostTicket,
        kind: FaultKind,
        details: Value,
    ) -> Result<(), AdapterError> {
        self.native_call(ticket)
            .deliver(|vm, ticket| vm.respond_language_error(ticket, kind, details))
    }

    fn call_script(
        &mut self,
        ticket: HostTicket,
        closure: Value,
        arguments: &[Value],
        stage: u64,
        values: &[Value],
    ) -> Result<(), AdapterError> {
        self.respond(
            ticket,
            HostResponse::CallScript {
                closure,
                arguments,
                continuation: native_continuation(stage, values),
            },
        )
    }

    fn call_reactive(
        &mut self,
        ticket: HostTicket,
        output: Value,
        closure: Value,
        pure: bool,
        values: &[Value],
    ) -> Result<(), AdapterError> {
        self.native_call(ticket)
            .deliver(|vm, ticket| vm.call_reactive(ticket, output, closure, pure, values))
    }

    fn begin_reactive(
        &mut self,
        ticket: HostTicket,
        output: Value,
        pure: bool,
        stage: u64,
        values: &[Value],
    ) -> Result<(), AdapterError> {
        self.native_call(ticket).deliver(|vm, ticket| {
            vm.begin_reactive(ticket, output, pure, native_continuation(stage, values))
        })
    }

    fn continue_at(
        &mut self,
        ticket: HostTicket,
        stage: u64,
        values: &[Value],
    ) -> Result<(), AdapterError> {
        self.respond(
            ticket,
            HostResponse::Continue(native_continuation(stage, values)),
        )
    }

    fn forward_host_fault(&mut self, ticket: HostTicket) -> Result<(), AdapterError> {
        let fault = self
            .vm
            .host_callback_fault(ticket)?
            .expect("fault continuation");
        self.respond(ticket, HostResponse::ForwardFault(fault.id))
    }

    fn check_wait_context(ticket: HostTicket) -> Result<(), AdapterError> {
        // Vm::respond(Pending) may return Ok after installing an effect fault.
        // Perform the same check BEFORE publishing an interaction/history row.
        if ticket.context.no_wait
            || ticket.context.init
            || ticket.context.derived
            || ticket.effects.0 & Effects::WAIT == 0
        {
            return Err(AdapterError::Vm(VmError::Effect));
        }
        Ok(())
    }

    fn check_story_wait(&self, session: &Session, ticket: HostTicket) -> Result<(), AdapterError> {
        self.check_ticket(session, ticket)?;
        self.check_story_wait_context(ticket)
    }

    fn check_story_wait_context(&self, ticket: HostTicket) -> Result<(), AdapterError> {
        Self::check_wait_context(ticket)?;
        if self.task() != Some(ticket.task) {
            return Err(AdapterError::Vm(VmError::Effect));
        }
        if self.scheduler.interaction().is_some() {
            return Err(AdapterError::Input("wait already occupied"));
        }
        Ok(())
    }

    pub fn reject_native(
        &mut self,
        session: &Session,
        ticket: HostTicket,
        error: AdapterError,
    ) -> Result<(), AdapterError> {
        self.check_ticket(session, ticket)?;
        let Some(kind) = error.native_fault_kind() else {
            return Err(error);
        };
        let details = if kind == FaultKind::Resource {
            Value::NULL
        } else {
            self.vm.heap_mut().alloc_string(&error.to_string())?
        };
        self.respond_language_error(ticket, kind, details)?;
        self.reject_transition(ticket)?;
        self.activities
            .cancel_native(self.vm.heap_mut(), ticket.task)
    }

    /// Publish a narrator line using its complete logical caller path as the
    /// content identity. The identity is independent of locale and source maps.
    /// An insufficient exact budget retains the native ticket without publishing.
    pub fn dispatch_narrator(
        &mut self,
        session: &mut Session,
        ticket: HostTicket,
        locale: &str,
        budget: NativeBudget,
    ) -> Result<NativeDispatch, AdapterError> {
        self.check_story_wait(session, ticket)?;
        if !self.natives.route(ticket).is_narrator() {
            return Err(AdapterError::Input("not narrator"));
        }
        self.publish_narrator(session, ticket, locale, budget)
    }

    fn publish_narrator(
        &mut self,
        session: &mut Session,
        ticket: HostTicket,
        locale: &str,
        budget: NativeBudget,
    ) -> Result<NativeDispatch, AdapterError> {
        let (content_id, work) = match self.prepare_content_id(ticket, budget)? {
            content_identity::Preparation::Ready { id, work } => (id, work),
            content_identity::Preparation::BudgetYield { required_work } => {
                return Ok(NativeDispatch::BudgetYield {
                    work: 0,
                    required_work,
                });
            }
        };
        let arguments = self.vm.host_arguments(ticket)?;
        let [
            text,
            history,
            reveal_skippable,
            wait,
            voice,
            voice_volume,
            portrait,
        ] = arguments
        else {
            return Err(AdapterError::Input("narrator arity"));
        };
        let reveal_skippable = reveal_skippable
            .as_bool()
            .ok_or(AdapterError::Input("reveal_skippable must be bool"))?;
        let wait = wait
            .as_bool()
            .ok_or(AdapterError::Input("wait must be bool"))?;
        let text = rich_text::read(self.vm.heap(), *text)?;
        let history = dialogue::HistoryText::read(self.vm.heap(), *history)?;
        let voice = dialogue::voice_input(self.vm.heap(), *voice, *voice_volume)?;
        let portrait = *portrait;
        let interaction = self.publish_say(
            session,
            ticket,
            &[DialogueLineInput {
                history: history.input(),
                speaker_id: None,
                speaker_name: "",
                content_id: &content_id,
                text: (&text).into(),
            }],
            locale,
            dialogue::SayOptions {
                reveal_skippable,
                wait,
                voice,
                portrait,
            },
        )?;
        Ok(NativeDispatch::Published { interaction, work })
    }

    /// Publish already decoded ADV lines from a trusted native implementation.
    /// The host decoder must use the real author schema; this is not a script API.
    fn publish_say(
        &mut self,
        session: &mut Session,
        ticket: HostTicket,
        lines: &[DialogueLineInput<'_>],
        locale: &str,
        options: dialogue::SayOptions,
    ) -> Result<InteractionId, AdapterError> {
        let dialogue::SayOptions {
            reveal_skippable,
            wait,
            mut voice,
            portrait,
        } = options;
        let selected_locale = self.locale();
        let locale = selected_locale.as_deref().unwrap_or(locale);
        let voice_owner = if !voice.is_empty() {
            self.activity_owner(ticket.task, Value::NULL)?
        } else {
            Value::NULL
        };
        let mut publication = if wait {
            session.prepare_say(self.owner, lines, locale, reveal_skippable)?
        } else {
            session.prepare_open_say(self.owner, lines, locale, reveal_skippable)?
        };
        let media = dialogue::history_media::read(self.vm.heap(), portrait, &voice)?;
        if let Some(group) = &mut publication.history
            && let Some(line) = group.lines.first_mut()
        {
            line.media = media;
        }
        let interaction = publication.id();
        if wait {
            self.accept_story_input(
                ticket,
                interaction,
                story_wait::StoryInput::Advance(Value::NULL),
            )?;
            publication.commit(session);
        } else {
            let handle = self.speech_handle(interaction)?;
            publication.commit(session);
            self.sync_narrative(session)?;
            self.respond_ready(ticket, handle)?;
        }
        if session.skipping_effects().is_some() {
            voice.clear();
        }
        self.set_dialogue_voices(ticket.task, voice_owner, voice)?;
        Ok(interaction)
    }

    pub fn begin_collection(&mut self) -> Result<(), AdapterError> {
        Ok(self.vm.begin_collection()?)
    }
    pub fn gc_step(&mut self, budget: GcBudget) -> Result<GcProgress, AdapterError> {
        let progress = self.vm.gc_step(budget)?;
        if progress.cycle_complete {
            self.results.owners_changed();
        }
        Ok(progress)
    }
}
