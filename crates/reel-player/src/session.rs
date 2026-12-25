//! Project the authored stage and route admitted input.
mod clock;
mod schedule;
mod projection;
mod start;
mod saves;
#[cfg(feature = "profiling")]
mod profile_output;
#[cfg(test)]
mod clock_sampling;
#[cfg(test)]
mod transition_timing;
#[cfg(test)]
mod scheduling;
#[cfg(test)]
pub(crate) mod fixtures;
use crate::assets::{AssetDataLoader, MaintenanceOwner};
use crate::localization::{AssetCatalogLoader, CatalogIndex};
pub use reel_engine::aside::{Progress, StoryState};
use reel_engine::aside::{
    Step, SliceBudget, VmLimits,
    source::{self, StoryFunction},
};
use std::time::Duration;
mod geometry;
mod node_events;
mod playback;
#[cfg(test)]
mod popup_tests;
mod popups;
use crate::stage_widget::{StageView, StageWidget};
pub use geometry::RecordedProjection;
use image_requests::ImagePreparation;
use playback::{dialogue_complete, dialogue_revision};
#[cfg(test)]
mod button_tests;
#[cfg(test)]
mod hal_tests;
#[cfg(test)]
mod image_tests;
#[cfg(test)]
mod prepared_image_tests;
#[cfg(test)]
mod text_editing_tests;
use reel_engine::{InputAction, InteractionId, InteractionView, OwnerHandle, Reading, Session};
#[cfg(test)]
use reel_engine::{Epoch, SessionId};
#[cfg(test)]
use reel_ui::widgets::Label;
use reel_ui::{
    accesskit::{Node, Role},
    app::LayerStack,
    bridge::PresentationBridge,
    core::*,
    imaging::Painter,
    kurbo::{Axis, Point, Size},
    layout::{LenReq, Length},
    peniko::Color,
};
use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

type Error = Box<dyn std::error::Error>;

/// One recorded frame, with a separate identity for dialogue confirmation.
/// Animation and control feedback can repaint without replacing dialogue input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProjectionStamp {
    pub(crate) presentation_request: u64,
    dialogue_complete: bool,
    dialogue_revision: u64,
    revision: u64,
    advance_revision: u64,
    button_revision: u64,
    interaction: Option<InteractionId>,
}
impl ProjectionStamp {
    fn same_advance(self, other: Self) -> bool {
        self.advance_revision == other.advance_revision
            && self.interaction == other.interaction
            && self.dialogue_complete == other.dialogue_complete
            && self.dialogue_revision == other.dialogue_revision
    }
}
#[derive(Default)]
struct InputBinding {
    accepted: Option<ProjectionStamp>,
    control_accepted: Option<ProjectionStamp>,
    down: Option<ProjectionStamp>,
    contacts: Vec<(PointerInfo, ProjectionStamp, Option<u64>)>,
    button_revision: u64,
    accepted_buttons: Option<u64>,
    buttons: BTreeMap<reel_ui::stage::NodeId, u64>,
    button_down: Option<u64>,
    non_pointer: bool,
    navigation_down: Option<ProjectionStamp>,
}
impl InputBinding {
    fn permits_control(&self) -> bool {
        self.control_accepted.is_some() && (self.down.is_some() || self.non_pointer)
    }
    fn permits_text(&self, event: &reel_ui::widgets::TextInputEvent) -> bool {
        // Replays already own accepted input. Their output and terminal cleanup
        // arrive during projection, after the physical dispatch window closes.
        // Session verifies the complete replay identity against the queue head.
        self.permits_control()
            || event.replay_id().is_some()
            || matches!(
                event,
                reel_ui::widgets::TextInputEvent::ReplayCompleted(_)
                    | reel_ui::widgets::TextInputEvent::CompositionCancelled
            )
    }
    fn permits_button(&self, node: reel_ui::stage::NodeId) -> bool {
        self.buttons.get(&node).is_some_and(|revision| {
            self.accepted_buttons
                .is_some_and(|accepted| accepted >= *revision)
                && (self.non_pointer || self.button_down.is_some_and(|down| down >= *revision))
        })
    }
    fn permits(&self, current: ProjectionStamp) -> bool {
        self.accepted
            .is_some_and(|stamp| stamp.same_advance(current))
            && (self.down.is_some_and(|stamp| stamp.same_advance(current)) || self.non_pointer)
    }
}

/// A control activation uses the same consumed input as the session projection.
pub struct UiDispatch {
    pub handled: Handled,
    pub events: Vec<reel_ui::stage::NodeEvent>,
}
/// Result of routing a text event through native widgets.
pub(crate) struct TextDispatch {
    pub(crate) handled: Handled,
    focused: Option<bool>,
    pause_dialogue: bool,
}
/// Widget root for the game stage and its popup layers.
pub struct SessionWidget {
    stamp: ProjectionStamp,
    source_owner: OwnerHandle,
    binding: Rc<RefCell<InputBinding>>,
    inputs: Rc<RefCell<Option<InputAction>>>,
    events: Rc<RefCell<Vec<reel_ui::stage::NodeEvent>>>,
    viewport: Size,
    content: WidgetPod<LayerStack>,
    stage: WidgetId,
    popup_layers: Vec<popups::LayerRecord>,
    dialogue_active: bool,
}
impl SessionWidget {
    fn new(ui: &Game) -> Self {
        let stage = NewWidget::new(StageWidget::new(ui.stage.as_ref()));
        let stage_id = stage.id();
        Self {
            stamp: ui.stamp,
            source_owner: ui.source_owner,
            binding: ui.binding.clone(),
            inputs: ui.inputs.clone(),
            events: ui.events.clone(),
            viewport: Size::new(640., 420.),
            content: WidgetPod::new(LayerStack::new(stage)),
            stage: stage_id,
            popup_layers: Vec::new(),
            dialogue_active: matches!(
                ui.session.reader().view().interaction,
                Some(InteractionView::Dialogue(_))
            ),
        }
    }
    fn sync(this: &mut WidgetMut<'_, Self>, ui: &Game) {
        if this.widget.source_owner != ui.source_owner {
            // A restored session has fresh input ownership even when node IDs match.
            let stage = NewWidget::new(StageWidget::new(ui.stage.as_ref()));
            this.widget.stage = stage.id();
            let old = std::mem::replace(
                &mut this.widget.content,
                WidgetPod::new(LayerStack::new(stage)),
            );
            this.widget.popup_layers.clear();
            this.ctx.remove_child(old);
            this.widget.source_owner = ui.source_owner;
            this.widget.binding = ui.binding.clone();
            this.widget.inputs = ui.inputs.clone();
            this.widget.events = ui.events.clone();
            this.ctx.children_changed();
        }
        this.widget.dialogue_active = matches!(
            ui.session.reader().view().interaction,
            Some(InteractionView::Dialogue(_))
        );
        if ui.stage_dirty
            && let Some(mut content) = this.ctx.get_mut(&mut this.widget.content)
            && let Some(mut stage) = LayerStack::layer_root_mut(&mut content, 0)
        {
            StageWidget::sync(
                &mut stage.downcast::<StageWidget>(),
                ui.stage.as_ref().unwrap_or(&StageView::default()),
            );
        }
        this.widget.stamp = ui.stamp;
    }
}
impl Widget for SessionWidget {
    type Action = NoAction;
    fn on_pointer_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _: &mut PropertiesMut<'_>,
        event: &PointerEvent,
    ) {
        if matches!(event, PointerEvent::Scroll(_)) || ctx.is_handled() {
            return;
        }
        // Choice controls own their click. It cannot fall through into a dialogue
        // that is installed after this dispatch completes.
        if !self.dialogue_active {
            return;
        }
        let Some(interaction) = self.stamp.interaction else {
            return;
        };
        match event {
            PointerEvent::Down(e)
                if e.button.is_none_or(|b| b == PointerButton::Primary)
                    && self
                        .viewport
                        .to_rect()
                        .contains(ctx.local_position(e.state.position)) =>
            {
                ctx.capture_pointer_for_click();
                ctx.set_handled();
            }
            PointerEvent::Up(e)
                if ctx.is_active() && e.button.is_none_or(|b| b == PointerButton::Primary) =>
            {
                if self.binding.borrow().permits(self.stamp)
                    && self
                        .viewport
                        .to_rect()
                        .contains(ctx.local_position(e.state.position))
                {
                    self.inputs
                        .borrow_mut()
                        .get_or_insert(InputAction::Advance(interaction));
                }
                ctx.release_pointer();
                ctx.set_handled();
            }
            PointerEvent::Cancel(_) => {
                ctx.release_pointer();
            }
            _ => {}
        }
    }
    fn on_text_event(
        &mut self,
        ctx: &mut EventCtx<'_>,
        _: &mut PropertiesMut<'_>,
        event: &TextEvent,
    ) {
        use reel_ui::input::{ActionPhase, NavigationAction};
        if ctx.is_handled() || !self.dialogue_active {
            return;
        }
        let phase = match event {
            TextEvent::Navigation(event) if event.action == NavigationAction::Confirm => {
                event.phase
            }
            TextEvent::Keyboard(key)
                if key.key == keyboard::Key::Named(keyboard::NamedKey::Enter) =>
            {
                if key.state.is_up() {
                    ActionPhase::Released
                } else if key.repeat {
                    ActionPhase::Repeated
                } else {
                    ActionPhase::Pressed
                }
            }
            _ => return,
        };
        let Some(interaction) = self.stamp.interaction else {
            return;
        };
        let current = self.stamp;
        let mut binding = self.binding.borrow_mut();
        match phase {
            ActionPhase::Pressed => binding.navigation_down = binding.accepted,
            ActionPhase::Cancelled => binding.navigation_down = None,
            ActionPhase::Released
                if binding
                    .navigation_down
                    .take()
                    .is_some_and(|stamp| stamp.same_advance(current))
                    && binding.permits(current) =>
            {
                self.inputs
                    .borrow_mut()
                    .get_or_insert(InputAction::Advance(interaction));
            }
            _ => {}
        }
        ctx.set_handled();
    }
    fn on_action(
        &mut self,
        ctx: &mut ActionCtx<'_>,
        _: &mut PropertiesMut<'_>,
        action: &ErasedAction,
        source: WidgetId,
    ) {
        if let Some(reason) = action.downcast_ref::<reel_ui::widgets::PopupDismiss>()
            && let Some(layer) = self.popup_layers.iter().find(|layer| layer.layer == source)
        {
            node_events::admit(
                &self.binding,
                &self.events,
                &reel_ui::stage::NodeEvent::PopupDismiss(reel_ui::stage::NodePopupDismiss {
                    node: layer.node,
                    reason: *reason,
                }),
            );
            ctx.set_handled();
            return;
        }
        if node_events::accept(&self.binding, &self.events, action) {
            ctx.set_handled();
        }
    }
    fn register_children(&mut self, ctx: &mut RegisterCtx<'_>) {
        ctx.register_child(&mut self.content);
    }
    fn measure(
        &mut self,
        _: &mut MeasureCtx<'_>,
        _: &PropertiesRef<'_>,
        axis: Axis,
        request: LenReq,
        _: Option<Length>,
    ) -> Length {
        match request {
            LenReq::FitContent(space) => space,
            _ => Length::px(if axis == Axis::Horizontal { 640. } else { 420. }),
        }
    }
    fn layout(&mut self, ctx: &mut LayoutCtx<'_>, _: &PropertiesRef<'_>, size: Size) {
        self.viewport = size;
        ctx.set_clip_path(size.to_rect());
        ctx.run_layout(&mut self.content, size);
        ctx.place_child(&mut self.content, Point::ORIGIN);
    }
    fn paint(&mut self, _: &mut PaintCtx<'_>, _: &PropertiesRef<'_>, painter: &mut Painter<'_>) {
        painter.fill_rect(self.viewport.to_rect(), Color::BLACK);
    }
    fn accessibility_role(&self) -> Role {
        Role::GenericContainer
    }
    fn accessibility(&mut self, _: &mut AccessCtx<'_>, _: &PropertiesRef<'_>, node: &mut Node) {
        node.set_label("Story");
    }
    fn children_ids(&self) -> ChildrenIds {
        ChildrenIds::from_slice(&[self.content.id()])
    }
    fn accepts_pointer_interaction(&self) -> bool {
        true
    }
}

#[cfg(feature = "profiling")]
struct ClockProfile {
    started: std::time::Instant,
    identity: reel_engine::SessionIdentity,
    stats: aside_vm::executor::VmStats,
}

/// One sample is in use until its observers settle and script can run.
struct ClockBatch {
    #[cfg(feature = "profiling")]
    profile: ClockProfile,
}

/// Only the active script can be woken. A replacement or exit request
/// commits the outgoing script to drain, even if input or a service wakes it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Script {
    Ready,
    Parked,
    Starting(StoryFunction),
    Closing,
}

impl Script {
    fn active(self) -> bool {
        matches!(self, Self::Ready | Self::Parked)
    }

    fn wake(&mut self) -> bool {
        if *self != Self::Parked {
            return false;
        }
        *self = Self::Ready;
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CollectionTurn {
    Collector,
    Script,
    // Even a new input wake must wait for this cycle to finish.
    BeforeRetry,
}

/// Availability of the next drawing, independent of VM and service work.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum FrameProduction {
    Ready,
    ProjectionQueued,
    CandidateRetained,
}

/// The producer that selected the next host wake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum WakeSource {
    Ready,
    Maintenance,
    Save,
    AssetRead,
    Transition,
    Dialogue,
    Activity,
    Media,
    Localization,
    UiAnimation,
    Capture,
}

const SHORT_POLL: Duration = Duration::from_millis(1);

/// A local continuation, an externally driven wait, or a running story whose
/// next deadline belongs to its clocks.
enum SessionTurn {
    Idle,
    Waiting,
    Local(WakeSource),
    Running { host_pending: bool },
}

/// Game content, mounted resources and input for one player.
pub struct Game {
    /// Authoritative script and stage state.
    pub session: Box<Session>,
    initializer: StoryFunction,
    locale: String,
    pub(crate) catalogs: CatalogIndex,
    transitions: crate::transitions::Transitions,
    authored_stage_revision: u64,
    last_accepted_frame: Option<reel_ui::bridge::CandidateKey>,
    storage: Option<crate::saves::SaveService>,
    jump_request: Option<(reel_engine::aside::saves::SaveRequestId, u64)>,
    pub(crate) media: reel_engine::media::MediaOutput,
    media_factory: Option<Box<dyn Fn() -> Box<dyn reel_engine::media::MediaBackend>>>,
    frame_capture_enabled: bool,
    window_control_enabled: bool,
    script: Script,
    gc_turn: Option<CollectionTurn>,
    clock: clock::StoryClock,
    clock_batch: Option<ClockBatch>,
    #[cfg(feature = "profiling")]
    deferred_frame_samples: [u64; 2],
    #[cfg(feature = "profiling")]
    frame_sample_deferred: bool,
    #[cfg(feature = "profiling")]
    progress_profile: Option<ClockProfile>,
    #[cfg(feature = "profiling")]
    trace_progress: bool,
    #[cfg(feature = "profiling")]
    stage_profile: Option<(std::time::Instant, reel_engine::SessionIdentity)>,
    #[cfg(feature = "profiling")]
    stage_batches: u64,
    #[cfg(feature = "profiling")]
    stage_batch_max_ns: u64,
    stamp: ProjectionStamp,
    source_owner: OwnerHandle,
    binding: Rc<RefCell<InputBinding>>,
    inputs: Rc<RefCell<Option<InputAction>>>,
    events: Rc<RefCell<Vec<reel_ui::stage::NodeEvent>>>,
    // The projected tree can be visible while a replacement awaits resources.
    // Presentation and input acceptance have their own receipts in InputBinding.
    stage: Option<StageView>,
    stage_dirty: bool,
    pending_stage: Option<StageView>,
    image_preparation: ImagePreparation,
    images: crate::images::Images,
    playback: playback::Playback,
    reading_modal: bool,
    input_fallback: Option<WidgetId>,
    reading_focused: bool,
}
mod image_requests;
mod input_dispatch;

impl Game {
    /// Load the verified game, attach both loaders to the same mount and start its initializer.
    pub fn from_compiled(
        mut reading: Reading,
        story: source::CompiledStory,
        locale: &str,
        limits: VmLimits,
        assets: crate::assets::Assets,
        catalogs: CatalogIndex,
    ) -> Result<Self, Error> {
        if locale.is_empty() {
            return Err("empty page locale".into());
        }
        let initializer = story.initializer;
        let source_owner = reading.create_owner()?;
        let mut session = Box::new(Session::open(reading, story, limits)?);
        session.set_asset_loader(Box::new(AssetDataLoader::with_owner(
            assets.clone(),
            MaintenanceOwner::Host,
        )))?;
        session.set_catalog_loader(Box::new(AssetCatalogLoader::with_owner(
            assets.clone(),
            catalogs.clone(),
            MaintenanceOwner::Host,
        )))?;
        let stamp = ProjectionStamp {
            presentation_request: 0,
            dialogue_complete: dialogue_complete(session.reader()),
            dialogue_revision: dialogue_revision(session.reader()),
            revision: 1,
            advance_revision: 1,
            button_revision: 0,
            interaction: session.reader().view().interaction.map(|i| i.id()),
        };
        let mut game = Self {
            initializer,
            locale: locale.to_owned(),
            catalogs,
            transitions: Default::default(),
            authored_stage_revision: 0,
            last_accepted_frame: None,
            storage: None,
            jump_request: None,
            media: None,
            media_factory: None,
            frame_capture_enabled: false,
            window_control_enabled: false,
            script: Script::Ready,
            gc_turn: None,
            clock: clock::StoryClock::new(),
            clock_batch: None,
            #[cfg(feature = "profiling")]
            deferred_frame_samples: [0; 2],
            #[cfg(feature = "profiling")]
            frame_sample_deferred: false,
            #[cfg(feature = "profiling")]
            progress_profile: None,
            #[cfg(feature = "profiling")]
            trace_progress: cfg!(target_os = "vita") || crate::player::diagnostic_trace(),
            #[cfg(feature = "profiling")]
            stage_profile: None,
            #[cfg(feature = "profiling")]
            stage_batches: 0,
            #[cfg(feature = "profiling")]
            stage_batch_max_ns: 0,
            session,
            stamp,
            source_owner,
            binding: Rc::new(RefCell::new(InputBinding::default())),
            inputs: Rc::new(RefCell::new(None)),
            events: Rc::new(RefCell::new(Vec::new())),
            stage: None,
            stage_dirty: false,
            pending_stage: None,
            image_preparation: ImagePreparation::Current,
            playback: Default::default(),
            reading_modal: false,
            input_fallback: None,
            reading_focused: true,
            images: crate::images::Images::new(assets),
        };
        game.publish_stage();
        Ok(game)
    }

    /// Use this ordered storage service throughout the game.
    pub fn with_storage(mut self, storage: Option<crate::saves::SaveService>) -> Self {
        self.storage = storage;
        self
    }

    pub(crate) fn can_present(&self) -> bool {
        !matches!(self.script, Script::Starting(_) | Script::Closing)
            && (!self.session.jumping() || self.session.jump_ready())
    }

    pub(crate) fn initial_frame_ready(&self) -> bool {
        self.last_accepted_frame.is_some()
            || !self.images_pending()
                && (self.has_stage_root()
                    || self.projection_stamp().presentation_request != 0
                    || self.session.state() == StoryState::Finished)
    }

    pub(crate) fn check_fonts(&self) -> Result<(), Error> {
        if self.session.game_settings().fonts.is_empty()
            && (self.session.stage().root().is_some()
                || self.session.reader().view().interaction.is_some()
                || !self.needs_tick())
        {
            return Err("configure font files in main with game.configure(fonts: [\"fonts/body.ttf\"]) before presenting the story".into());
        }
        Ok(())
    }

    pub fn widget(&self) -> SessionWidget {
        SessionWidget::new(self)
    }
    #[cfg(test)]
    pub(crate) fn set_stage(&mut self, stage: &reel_ui::stage::Stage) {
        self.update_stage(Some(stage), false);
    }
    #[cfg(test)]
    fn set_feedback_stage(&mut self, stage: &reel_ui::stage::Stage) {
        self.update_stage(Some(stage), true);
    }

    fn publish_stage(&mut self) {
        let revision = self.session.stage_authored_revision();
        self.update_stage(None, revision == self.authored_stage_revision);
        self.authored_stage_revision = revision;
    }
    pub(crate) fn permits_virtual_feedback(&self, stage: &reel_ui::stage::Stage) -> bool {
        self.pending_stage
            .as_ref()
            .is_none_or(|pending| pending.permits_feedback(stage))
            && self
                .stage
                .as_ref()
                .is_some_and(|view| view.permits_feedback(stage))
    }
    pub(crate) fn virtual_feedback_visible(
        &self,
        bridge: &mut PresentationBridge,
        root: WidgetId,
    ) -> Result<bool, Error> {
        let Some(view) = &self.stage else {
            return Ok(false);
        };
        Self::visible_rows_ready(view, bridge, root)
    }
    pub(crate) fn current_presentation_ready(&self) -> bool {
        !self.stage_dirty
            && !self.images_pending()
            && self.binding.borrow().accepted == Some(self.projection_stamp())
    }
    fn update_stage(&mut self, stage: Option<&reel_ui::stage::Stage>, feedback: bool) {
        let stage = stage.unwrap_or_else(|| self.session.stage());
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::UiStageView);
        self.image_preparation.invalidate_coverage();
        let previous = self.pending_stage.as_ref().or(self.stage.as_ref());
        if previous.is_some_and(|view| view.matches(stage)) {
            return;
        }

        reel_core::profile::count(reel_core::profile::Phase::ProjectionChanged);
        let mut view = StageView::update(stage, previous);
        view.presentation_request = previous.map_or(0, |view| view.presentation_request);
        view.feedback = feedback
            && self
                .pending_stage
                .as_ref()
                .is_none_or(|pending| pending.feedback);
        let scope = view.input_scope();
        let scope_changed = previous
            .is_none_or(|previous| !previous.same_stage(&view) || previous.input_scope() != scope);
        if previous.is_none_or(|previous| !view.same_image_demand(previous)) {
            self.image_preparation = ImagePreparation::Inspect;
        }
        let buttons = view.button_changes(previous, view.feedback);

        let modal = scope.1.is_some();
        if modal {
            self.session.stop_skip();
        }
        if modal != self.reading_modal {
            self.pause_dialogue();
            self.reading_modal = modal;
        }

        // Stable control identities retain gestures across value and layout changes.
        let mut binding = self.binding.borrow_mut();
        if scope_changed {
            self.stamp.advance_revision = self.stamp.advance_revision.wrapping_add(1);
            binding.accepted = None;
        }
        if let Some(buttons) = buttons {
            if buttons.iter().any(|(_, changed)| *changed) {
                binding.button_revision = binding.button_revision.wrapping_add(1);
            }
            let revision = binding.button_revision;
            binding.buttons = buttons
                .into_iter()
                .map(|(id, changed)| {
                    let version = if changed {
                        revision
                    } else {
                        binding.buttons.get(&id).copied().unwrap_or(revision)
                    };
                    (id, version)
                })
                .collect();
        }
        view.button_revision = binding.button_revision;
        self.pending_stage = Some(view);
    }
    // Fixtures can swap an image source while keeping the accepted frame.
    #[cfg(test)]
    pub(crate) fn set_assets(&mut self, assets: crate::assets::Assets) {
        let format = self.images.shader_format;
        // A retained view may carry an intrinsic layout from the old service.
        // Keep its revision distinct even if both services load the same paths.
        let revision = self.images.content_revision.wrapping_add(1);
        self.images = crate::images::Images::new(assets);
        self.images.shader_format = format;
        self.images.content_revision = revision;
        self.invalidate_image_demand();
    }
    fn invalidate_image_demand(&mut self) {
        if self.pending_stage.is_some() || self.stage.is_some() {
            self.image_preparation = ImagePreparation::Inspect;
        }
    }
    pub(crate) fn image_restore_diagnostic(
        &self,
        lease: &reel_ui::resources::ResourceLease,
        error: &str,
    ) -> String {
        self.images.restore_diagnostic(lease, error)
    }
    pub fn assets(&self) -> crate::assets::Assets {
        self.images.assets.clone()
    }
    #[cfg(feature = "window")]
    pub(crate) fn release_idle_images(&mut self) {
        self.images.release_idle();
        self.transitions.release_idle_images();
    }
    /// Select the prepared fragment representation used by this presentation host.
    pub fn set_effect_shader_format(&mut self, format: reel_ui::resources::EffectShaderFormat) {
        if self.images.shader_format != format {
            self.images.shader_format = format;
            self.invalidate_image_demand();
        }
    }
    /// Called by resource adapters when a terminal result is ready to poll.
    pub fn set_resource_waker(&mut self, wake: std::sync::Arc<dyn Fn() + Send + Sync>) {
        self.images.set_waker(wake);
    }
    /// Whether the authored projection or a new viewport still awaits image preparation.
    pub fn images_pending(&self) -> bool {
        self.pending_stage.is_some() || self.image_preparation != ImagePreparation::Current
    }
    pub(crate) fn images_block_presentation(&self) -> bool {
        self.images_pending() && self.image_preparation != ImagePreparation::VisibleRows
    }
    /// Bind the request to the candidate carrying the stable authored state.
    /// Pending image work must not attach it to the retained previous frame.
    pub(crate) fn request_presentation(&mut self, request: u64) {
        if let Some(view) = &mut self.pending_stage {
            view.presentation_request = request;
        } else if let Some(view) = &mut self.stage
            && view.presentation_request != request
        {
            view.presentation_request = request;
            self.stage_dirty = true;
        }
    }
    pub(crate) fn has_stage_root(&self) -> bool {
        self.stage.as_ref().is_some_and(StageView::has_root)
    }
    pub(crate) fn images_need_poll(&self) -> bool {
        self.images_pending() || self.images.has_result_pending()
    }
    /// Immutable leases for the currently published stage, suitable for a frame snapshot.
    pub fn image_resources(&self) -> &[reel_ui::resources::ResourceLease] {
        self.stage.as_ref().map_or(&[], |view| &view.resources)
    }
    pub(crate) fn close_resources(&mut self) {
        self.pending_stage = None;
        self.image_preparation = ImagePreparation::Current;
        self.images.close();
        self.stage = None;
        self.stage_dirty = true;
        self.clear_input();
    }
    pub fn projection_stamp(&self) -> ProjectionStamp {
        self.stamp
    }
    pub(crate) fn invalidate_projection(&mut self) {
        self.stage_dirty = true;
    }
    pub(crate) fn gesture_active(&self) -> bool {
        let binding = self.binding.borrow();
        !binding.contacts.is_empty() || binding.navigation_down.is_some()
    }
    fn clear_input(&mut self) {
        self.pause_dialogue();
        self.invalidate_image_demand();
        let mut binding = self.binding.borrow_mut();
        *binding = InputBinding {
            button_revision: binding.button_revision,
            buttons: std::mem::take(&mut binding.buttons),
            ..Default::default()
        };
    }
    fn project(&mut self, bridge: &mut PresentationBridge, root_id: WidgetId) -> Result<(), Error> {
        bridge.set_focus_fallback(Some(self.input_fallback.unwrap_or(root_id)));
        self.sync_images(bridge, root_id)?;
        if self.images_pending() {
            self.wait_for_image_presentation();
            if self.images_block_presentation() {
                return Ok(());
            }
        }
        let reading = self.session.reader();
        let interaction = reading.view().interaction.map(|i| i.id());
        let dialogue_revision = dialogue_revision(reading);
        let complete = dialogue_complete(reading);
        let changed = interaction != self.stamp.interaction
            || dialogue_revision != self.stamp.dialogue_revision
            || complete != self.stamp.dialogue_complete;
        if changed {
            self.stamp.advance_revision = self.stamp.advance_revision.wrapping_add(1);
            self.binding.borrow_mut().accepted = None;
        }
        if changed || self.stage_dirty {
            reel_core::profile::count(reel_core::profile::Phase::ProjectionPublished);
            self.stamp.dialogue_complete = complete;
            self.stamp.dialogue_revision = dialogue_revision;
            self.stamp.revision = self
                .stamp
                .revision
                .checked_add(1)
                .ok_or("UI projection revision exhausted")?;
            self.stamp.interaction = interaction;
            self.stamp.button_revision = self.stage.as_ref().map_or(0, |view| view.button_revision);
            self.stamp.presentation_request = self
                .stage
                .as_ref()
                .map_or(0, |view| view.presentation_request);
            let stage_id = bridge.edit_widget(root_id, |mut widget| {
                let mut widget = widget.downcast::<SessionWidget>();
                SessionWidget::sync(&mut widget, self);
                widget.widget.stage
            });
            self.input_fallback = bridge
                .root()
                .get_widget(stage_id)
                .and_then(|stage| stage.downcast::<StageWidget>())
                .and_then(|stage| stage.input_fallback(bridge.root()));
            bridge.set_focus_fallback(Some(self.input_fallback.unwrap_or(root_id)));
            self.stage_dirty = false;
        }
        self.sync_popups(bridge, root_id);
        Ok(())
    }

    pub fn take_events(&mut self) -> Vec<reel_ui::stage::NodeEvent> {
        std::mem::take(&mut *self.events.borrow_mut())
    }
    pub(crate) fn recycle_events(&mut self, mut events: Vec<reel_ui::stage::NodeEvent>) {
        events.clear();
        if self.events.borrow().is_empty() {
            *self.events.borrow_mut() = events;
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
