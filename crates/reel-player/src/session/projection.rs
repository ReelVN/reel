//! Resources and accepted frame receipts for one mounted game.
use super::*;

impl Game {
    pub(super) fn abort_jump(&mut self) -> Result<(), Error> {
        self.session.abort_jump(&mut self.media)?;
        self.invalidate_projection();
        self.publish_stage();
        Ok(())
    }

    pub(super) fn advance_jump(
        &mut self,
        budget: SliceBudget,
        now: impl FnMut() -> u64,
    ) -> Result<(), Error> {
        if self
            .session
            .advance_jump(&mut self.media, &self.locale, budget, now)?
        {
            self.invalidate_projection();
            self.publish_stage();
        }
        Ok(())
    }

    /// Install the playback service for this game.
    pub fn with_media(mut self, backend: Box<dyn reel_engine::media::MediaBackend>) -> Self {
        self.media = Some(backend);
        self
    }
    /// Use the platform fonts until the story configures its own.
    pub fn with_default_fonts(mut self, fonts: Vec<String>) -> Self {
        if !fonts.is_empty() && self.session.game_settings().fonts.is_empty() {
            let mut settings = self.session.game_settings().as_ref().clone();
            settings.fonts = fonts;
            self.session
                .inherit_game_settings(std::sync::Arc::new(settings));
        }
        self
    }

    /// Transition pictures use the same resource snapshot as ordinary stage images.
    pub fn transition_resources(&self) -> &[reel_ui::resources::ResourceLease] {
        self.transitions.resources()
    }
    pub fn transitions_pending(&self) -> bool {
        self.transitions.pending(&self.session)
    }
    pub(crate) fn frame_ready(&self) -> bool {
        (!self.session.jumping() || self.session.jump_ready())
            && !self.skip_presentation_pending()
            && (self.session.stage_ready()
                || (self.session.virtual_feedback_ready()
                    && self.permits_virtual_feedback(self.session.stage())))
            && !self.images_block_presentation()
            && self.transitions.ready()
    }
    fn skip_presentation_pending(&self) -> bool {
        self.session.state() == StoryState::Running
            && (self.skip_reveal_pending()
                || (self.session.reader().reading().skipping()
                    && self.session.reader().view().interaction.is_none()
                    && (self.session.completion_pending() || self.session.main_task_runnable())))
    }
    pub fn record(
        &self,
        bridge: &mut PresentationBridge,
        root: WidgetId,
        id: reel_core::identity::FrameId,
    ) -> Result<Option<(reel_ui::bridge::RecordedSource, RecordedProjection)>, Error> {
        if self.skip_presentation_pending()
            || (self.session.jumping() && (!self.session.jump_ready() || self.images_pending()))
        {
            return Ok(None);
        }
        // sync can turn layout feedback into more reactive work. Do not record
        // that intermediate tree (for example an empty far-scroll window), or
        // mint a receipt that could complete a geometry/presentation barrier.
        let feedback = self.session.state() == StoryState::Running && !self.session.stage_ready();
        if self.session.state() == StoryState::Running
            && ((feedback
                && (!self.session.virtual_feedback_ready()
                    || !self.permits_virtual_feedback(self.session.stage())
                    || !self.virtual_feedback_visible(bridge, root)?))
                || self.images_block_presentation()
                || !self.transitions.ready()
                || (self.images_pending()
                    && (self.transitions.pending(&self.session)
                        || self.session.transition_views().next().is_some())))
        {
            return Ok(None);
        }
        let (source, mut frame) = self.record_view(bridge, root, id)?;
        frame.current &= !feedback;
        if !frame.current {
            return Ok(Some((source, frame)));
        }
        frame.geometry = Some(
            self.session
                .record_geometry(frame.stamp.presentation_request, |query| {
                    self.read_geometry(bridge, &source, root, frame.stage_widget, query)
                })?,
        );
        (frame.transitions, frame.frame_transitions) = self.transitions.record(
            &self.session,
            bridge,
            root,
            &source,
            frame.stamp.presentation_request,
        )?;
        Ok(Some((source, frame)))
    }
    /// Apply an accepted projection at the host's monotonic nanosecond time.
    /// A transition also needs the compiled drawing that reached the screen.
    pub fn presented_frame(
        &mut self,
        bridge: &PresentationBridge,
        frame: &RecordedProjection,
        drawing: Option<&reel_ui::frame::RenderFrame>,
        accepted_host_ns: u64,
    ) -> Result<(), Error> {
        if drawing.is_some_and(|drawing| drawing.key() != frame.key) {
            return Ok(());
        }
        if self.session.jumping()
            && (!self.session.jump_ready()
                || !frame.current
                || frame.stamp != self.projection_stamp())
        {
            return Ok(());
        }
        if !self.accept_view(bridge, frame) {
            return Ok(());
        }
        if self.session.state() == StoryState::Running
            && frame.current
            && self.last_accepted_frame.as_ref() != Some(&frame.key)
        {
            let wait_revision = self.session.vm().wait_revision();
            let transition_drawing = if frame.needs_transition_drawing() {
                Some(
                    drawing
                        .ok_or("transition presentation requires the accepted compiled frame")?,
                )
            } else {
                None
            };
            let accepted_time = self.clock.at(accepted_host_ns) as f64 / 1_000_000_000.;
            if let Some(drawing) = transition_drawing {
                let assets = self.assets();
                self.transitions.accepted(
                    &mut self.session,
                    &frame.transitions,
                    drawing,
                    &assets,
                    accepted_time,
                )?;
            } else {
                self.transitions.clear_gates();
            }
            if let Some(identity) = &frame.identity
                && let Some(geometry) = &frame.geometry
            {
                self.session.accept_geometry(identity, geometry)?;
            }
            self.session.step(
                Step::Presented {
                    request: frame.stamp.presentation_request,
                    devices: &mut self.media,
                },
                || 0,
            )?;
            self.last_accepted_frame = Some(frame.key());
            if self.wake_ready() || wait_revision != self.session.vm().wait_revision() {
                self.clock.request_sample();
            }
            self.finish_jump(accepted_host_ns);
        }
        let events = self.take_events();
        self.accept_events(events)
    }
    pub fn clear_presented(&mut self) -> Result<(), Error> {
        self.clear_input();
        let events = self.take_events();
        self.accept_events(events)
    }

    /// Synchronize a standalone session and advance its shared assets once.
    pub fn sync(&mut self, bridge: &mut PresentationBridge, root: WidgetId) -> Result<(), Error> {
        self.assets().run_turn(|| self.sync_for_frame(bridge, root))
    }

    pub(crate) fn sync_for_frame(
        &mut self,
        bridge: &mut PresentationBridge,
        root: WidgetId,
    ) -> Result<(), Error> {
        let assets = self.assets();
        self.transitions.maintain(&mut self.session, &assets)?;
        if self.transitions.revision_changed(&self.session) {
            self.invalidate_projection();
        }
        if Game::stage_widget(bridge, root).is_some() {
            self.transitions
                .gate(&self.session, bridge, root, self.projection_stamp())?;
        }
        if self.session.activities_pending() {
            return Ok(());
        }
        if !matches!(
            self.session.state(),
            StoryState::Finished | StoryState::Cancelled
        ) {
            let feedback = !self.session.stage_ready();
            if feedback && !self.session.virtual_feedback_boundary() {
                return Ok(());
            }
            // Project only a complete batch or a committed virtual-list window.
            // Ordinary script budget slices can still contain partial writes.
            self.session.sync_stage()?;
            if feedback
                && (!self.session.virtual_feedback_ready()
                    || !self.permits_virtual_feedback(self.session.stage()))
            {
                return Ok(());
            }
            self.publish_stage();
            if !feedback {
                self.request_presentation(self.session.presentation_request());
            }
        }
        self.sync_input(bridge, root)?;
        if Game::stage_widget(bridge, root).is_some() {
            self.transitions
                .gate(&self.session, bridge, root, self.projection_stamp())?;
        }
        Ok(())
    }

    pub(crate) fn sync_input(
        &mut self,
        bridge: &mut PresentationBridge,
        root: WidgetId,
    ) -> Result<(), Error> {
        self.project(bridge, root)?;
        let events = self.take_events();
        self.accept_events(events)
    }
    pub fn handle_pointer(
        &mut self,
        bridge: &mut PresentationBridge,
        event: PointerEvent,
    ) -> Result<Handled, Error> {
        let result = self.route_pointer(bridge, event)?;
        self.accept_ui_input(result)
    }
    pub fn handle_text(
        &mut self,
        bridge: &mut PresentationBridge,
        event: reel_ui::core::TextEvent,
    ) -> Result<Handled, Error> {
        let result = self.route_text(bridge, event)?;
        self.accept_ui_input(result)
    }
    pub fn handle_access(
        &mut self,
        bridge: &mut PresentationBridge,
        event: reel_ui::accesskit::ActionRequest,
    ) -> Result<Handled, Error> {
        let result = self.route_access(bridge, event)?;
        self.accept_ui_input(result)
    }
    fn accept_ui_input(&mut self, result: crate::session::UiDispatch) -> Result<Handled, Error> {
        self.accept_events(result.events)?;
        Ok(result.handled)
    }
    fn accept_events(&mut self, events: Vec<reel_ui::stage::NodeEvent>) -> Result<(), Error> {
        let result = self.session.step(Step::Input(&events), || 0);
        self.recycle_events(events);
        if matches!(result?, Progress::Stage) {
            self.publish_stage();
        }
        Ok(())
    }
    pub fn has_runnable_tasks(&self) -> bool {
        self.session.state() == StoryState::Running
            && (self.session.completion_pending() || self.session.has_runnable_tasks())
    }
}
