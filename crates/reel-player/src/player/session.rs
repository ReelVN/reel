//! Session projection and event dispatch shared by platform hosts.
#[cfg(feature = "diagnostics")]
use crate::session::SessionHostDiagnostic;
use crate::{session::SessionUi, story_runtime::StoryRuntime};
use reel_engine::aside::SliceBudget;
use reel_ui::{
    bridge::PresentationBridge,
    core::{Handled, PointerEvent, TextEvent, WidgetId},
};

type Error = Box<dyn std::error::Error>;

pub(crate) enum PlayerSession {
    #[cfg(feature = "diagnostics")]
    Preview(Box<SessionHostDiagnostic>),
    #[cfg(feature = "diagnostics")]
    Renderer,
    Aside {
        story: Box<StoryRuntime>,
        hover: Option<PointerEvent>,
    },
}

/// A recorded source and the exact session resources needed to compile it.
pub(super) struct RecordedView<'a> {
    pub(super) source: reel_ui::bridge::RecordedSource,
    pub(super) projection: Option<crate::session::RecordedProjection>,
    pub(super) images: &'a [reel_ui::resources::ResourceLease],
    pub(super) transitions: &'a [reel_ui::resources::ResourceLease],
}

impl PlayerSession {
    pub(crate) fn story(&self) -> Option<&StoryRuntime> {
        match self {
            Self::Aside { story, .. } => Some(story),
            #[cfg(feature = "diagnostics")]
            Self::Preview(_) | Self::Renderer => None,
        }
    }

    pub(crate) fn story_mut(&mut self) -> Option<&mut StoryRuntime> {
        match self {
            Self::Aside { story, .. } => Some(story),
            #[cfg(feature = "diagnostics")]
            Self::Preview(_) | Self::Renderer => None,
        }
    }

    /// Apply non-interrupting host input only while the driver is mutable.
    /// A changed answer can unblock a waiting story even without a new frame.
    pub(super) fn update_input(
        &mut self,
        update: impl FnOnce(
            &mut crate::aside_session::AsideSessionUi,
        ) -> Result<bool, reel_engine::aside::AdapterError>,
    ) -> Result<(), Error> {
        if let Some(story) = self.story_mut()
            && let Some(driver) = story.driver_mut()
            && update(driver)?
        {
            story.wake_input();
        }
        Ok(())
    }

    pub(super) fn inputs_ready(&self, fonts_ready: bool) -> bool {
        match self {
            Self::Aside { story, .. } => {
                fonts_ready && !story.driver().ui().images_block_presentation()
            }
            #[cfg(feature = "diagnostics")]
            Self::Preview(host) => !host.ui.images_block_presentation(),
            #[cfg(feature = "diagnostics")]
            Self::Renderer => true,
        }
    }

    pub(crate) fn initial_frame_ready(&self) -> bool {
        self.story().is_none_or(|story| {
            !story.driver().ui().images_pending()
                && (story.driver().ui().has_stage_root()
                    || story.driver().projection_stamp().presentation_request != 0
                    || story.driver().state() == crate::aside_session::StoryState::Finished)
        })
    }
    pub(super) fn check_fonts(&self) -> Result<(), Error> {
        if let Some(story) = self.story()
            && story.driver().adapter().game_settings().fonts.is_empty()
            && (story.driver().adapter().stage().root().is_some()
                || story.driver().ui().session().view().interaction.is_some()
                || !story.needs_tick())
        {
            return Err("configure font files in main with game.configure(fonts: [\"fonts/body.ttf\"]) before presenting the story".into());
        }
        Ok(())
    }

    pub(crate) fn handle_pointer(
        &mut self,
        bridge: &mut PresentationBridge,
        event: PointerEvent,
    ) -> Result<Handled, Error> {
        match self {
            #[cfg(feature = "diagnostics")]
            Self::Renderer => Ok(bridge.handle_pointer_event(event)?),
            #[cfg(feature = "diagnostics")]
            Self::Preview(host) => Ok(host.ui.handle_pointer(bridge, event)?.handled),
            Self::Aside { story, hover } => {
                // Capture owns the immutable session. Retain just the latest mouse
                // hover rather than cancelling a save when the cursor drifts.
                if story.capturing()
                    && matches!(&event, PointerEvent::Move(e)
                        if e.current.buttons.is_empty()
                            && matches!(e.pointer.pointer_type, reel_ui::core::PointerType::Mouse))
                {
                    *hover = Some(event);
                    return Ok(Handled::Yes);
                }
                *hover = None;
                story
                    .driver_mut_interrupting_capture()?
                    .handle_pointer(bridge, event)
            }
        }
    }
    pub(crate) fn handle_text(
        &mut self,
        bridge: &mut PresentationBridge,
        event: TextEvent,
    ) -> Result<Handled, Error> {
        match self {
            #[cfg(feature = "diagnostics")]
            Self::Renderer => Ok(bridge.handle_text_event(event)),
            #[cfg(feature = "diagnostics")]
            Self::Preview(host) => Ok(host.ui.handle_text(bridge, event)?.handled),
            Self::Aside { story, hover } => {
                let dispatch = story.driver().ui().dispatch_text(bridge, event);
                if story.capturing() && !dispatch.changes_session {
                    return Ok(dispatch.handled);
                }
                *hover = None;
                story
                    .driver_mut_interrupting_capture()?
                    .finish_text(dispatch)
            }
        }
    }
    pub(crate) fn aside(story: StoryRuntime) -> Self {
        Self::Aside {
            story: Box::new(story),
            hover: None,
        }
    }

    pub(crate) fn ui(&self) -> Option<&SessionUi> {
        match self {
            Self::Aside { story, .. } => Some(story.driver().ui()),
            #[cfg(feature = "diagnostics")]
            Self::Preview(host) => Some(&host.ui),
            #[cfg(feature = "diagnostics")]
            Self::Renderer => None,
        }
    }

    pub(super) fn projection_stamp(&self) -> Option<crate::session::ProjectionStamp> {
        self.ui().map(SessionUi::projection_stamp)
    }

    #[cfg(feature = "window")]
    pub(crate) fn release_idle(&mut self) {
        let ui = match self {
            Self::Aside { story, .. } => {
                // A checkpoint freezes the driver, but not the shared asset cache.
                if let Some(driver) = story.driver_mut() {
                    driver.release_idle_images();
                }
                story.driver().ui()
            }
            #[cfg(feature = "diagnostics")]
            Self::Preview(host) => {
                host.ui.release_idle_images();
                &host.ui
            }
            #[cfg(feature = "diagnostics")]
            Self::Renderer => return,
        };
        ui.assets().release_idle();
    }

    pub(crate) fn ui_mut(&mut self) -> Result<Option<&mut SessionUi>, Error> {
        Ok(match self {
            Self::Aside { story, .. } => Some(story.driver_mut_interrupting_capture()?.ui_mut()),
            #[cfg(feature = "diagnostics")]
            Self::Preview(host) => Some(&mut host.ui),
            #[cfg(feature = "diagnostics")]
            Self::Renderer => None,
        })
    }

    pub(super) fn clear_presented(&mut self) -> Result<(), Error> {
        if let Some(ui) = self.ui_mut()? {
            ui.clear_presented();
        }
        Ok(())
    }

    pub(crate) fn after_input(
        &mut self,
        bridge: &mut PresentationBridge,
        root: WidgetId,
    ) -> Result<(), Error> {
        match self {
            #[cfg(feature = "diagnostics")]
            Self::Renderer => Ok(()),
            #[cfg(feature = "diagnostics")]
            Self::Preview(host) => host.after_input(bridge, root),
            Self::Aside { story, .. } => {
                if let Some(driver) = story.driver_mut() {
                    driver.sync_input(bridge, root)?;
                    story.wake_input();
                }
                Ok(())
            }
        }
    }

    pub(crate) fn sync(
        &mut self,
        bridge: &mut PresentationBridge,
        root: WidgetId,
    ) -> Result<(), Error> {
        let Some(ui) = self.ui() else {
            return Ok(());
        };
        ui.assets().run_turn(|| self.sync_for_frame(bridge, root))
    }

    pub(super) fn sync_for_frame(
        &mut self,
        bridge: &mut PresentationBridge,
        root: WidgetId,
    ) -> Result<(), Error> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::UiSync);
        match self {
            #[cfg(feature = "diagnostics")]
            Self::Renderer => Ok(()),
            #[cfg(feature = "diagnostics")]
            Self::Preview(host) => host.ui.sync_for_frame(bridge, root),
            Self::Aside { story, hover } => {
                if let Some(driver) = story.driver_mut()
                    && let Some(event) = hover.take()
                {
                    driver.handle_pointer(bridge, event)?;
                    story.wake_input();
                }
                if let Some(driver) = story.driver_mut() {
                    driver.sync_for_frame(bridge, root)?;
                    // Publishing the reveal clock can invalidate derived UI even
                    // while the narrative task is waiting for the next click.
                    story.wake_ready();
                }
                Ok(())
            }
        }
    }

    pub(super) fn record(
        &self,
        bridge: &mut PresentationBridge,
        root: WidgetId,
        id: reel_core::identity::FrameId,
    ) -> Result<Option<RecordedView<'_>>, Error> {
        let recording = match self {
            Self::Aside { story, .. } => {
                let driver = story.driver();
                let Some((source, receipt)) = driver.record(bridge, root, id)? else {
                    return Ok(None);
                };
                RecordedView {
                    source,
                    projection: Some(receipt),
                    images: driver.ui().image_resources(),
                    transitions: driver.transition_resources(),
                }
            }
            #[cfg(feature = "diagnostics")]
            Self::Preview(host) => {
                let (source, receipt) = host.ui.record(bridge, root, id)?;
                RecordedView {
                    source,
                    projection: Some(receipt),
                    images: host.ui.image_resources(),
                    transitions: &[],
                }
            }
            #[cfg(feature = "diagnostics")]
            Self::Renderer => RecordedView {
                source: bridge
                    .record(id)
                    .map_err(|error| format!("record: {error:?}"))?,
                projection: None,
                images: &[],
                transitions: &[],
            },
        };
        Ok(Some(recording))
    }

    pub(crate) fn frame_ready(&self) -> bool {
        self.story()
            .is_none_or(|story| story.driver().frame_ready())
    }

    pub(crate) fn presented(
        &mut self,
        bridge: &PresentationBridge,
        frame: &crate::session::RecordedProjection,
        drawing: &reel_ui::frame::RenderFrame,
        accepted_host_ns: u64,
    ) -> Result<(), Error> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::FrameAccept);
        match self {
            #[cfg(feature = "diagnostics")]
            Self::Renderer => {}
            #[cfg(feature = "diagnostics")]
            Self::Preview(host) => {
                host.ui.presented(bridge, frame);
            }
            Self::Aside { story, .. } => {
                story.presented_frame(bridge, frame, drawing, accepted_host_ns)?;
            }
        }
        Ok(())
    }
    pub(crate) fn needs_tick(&self) -> bool {
        match self {
            Self::Aside { story, .. } => story.needs_tick(),
            #[cfg(feature = "diagnostics")]
            Self::Renderer => false,
            #[cfg(feature = "diagnostics")]
            Self::Preview(host) => host.ui.dialogue_needs_time(),
        }
    }
    pub(crate) fn suspend(&mut self, now: u64) -> Result<(), Error> {
        // Account for the accepted frame up to suspension before revoking
        // the receipt. A new presentation will anchor the resumed reveal.
        if let Some(story) = self.story_mut() {
            story.suspend(now)?;
        }
        self.clear_presented()
    }
    pub(crate) fn resume(&mut self, now: u64) {
        if let Some(story) = self.story_mut() {
            story.resume(now);
        }
    }

    pub(crate) fn wake_deadline(
        &self,
        now: reel_core::clock::MonoTime,
        production: crate::story_runtime::FrameProduction,
    ) -> Option<(reel_core::clock::MonoTime, crate::story_runtime::WakeSource)> {
        match self {
            Self::Aside { story, .. } => story.frame_wake_deadline(now, production),
            #[cfg(feature = "diagnostics")]
            Self::Renderer => None,
            #[cfg(feature = "diagnostics")]
            Self::Preview(host) => host.ui.dialogue_interval(30.).map(|interval| {
                let deadline = reel_core::clock::MonoTime(
                    now.0
                        .saturating_add(u64::try_from(interval.as_nanos()).unwrap_or(u64::MAX)),
                );
                (deadline, crate::story_runtime::WakeSource::Dialogue)
            }),
        }
    }

    pub(crate) fn tick(
        &mut self,
        budget: SliceBudget,
        production: crate::story_runtime::FrameProduction,
        now: impl FnMut() -> u64,
    ) -> Result<(), Error> {
        match self {
            Self::Aside { story, .. } => story.tick_for_frame(budget, production, now)?,
            #[cfg(feature = "diagnostics")]
            Self::Renderer => {}
            #[cfg(feature = "diagnostics")]
            Self::Preview(host) => {
                let mut now = now;
                host.ui.advance_dialogue(now(), 30.)?;
            }
        }
        Ok(())
    }

    pub(crate) fn close(&mut self) -> Result<(), Error> {
        match self {
            #[cfg(feature = "diagnostics")]
            Self::Renderer => Ok(()),
            #[cfg(feature = "diagnostics")]
            Self::Preview(host) => {
                host.ui.cancel();
                Ok(())
            }
            Self::Aside { story, .. } => story.close(),
        }
    }

    pub(crate) fn close_complete(&self) -> bool {
        self.story().is_none_or(StoryRuntime::close_complete)
    }

    pub(crate) fn exit_requested(&self) -> bool {
        self.story()
            .is_some_and(|story| story.driver().adapter().exit_requested())
    }

    #[cfg(all(
        test,
        feature = "gpu-tests",
        any(target_os = "linux", target_os = "windows")
    ))]
    pub(crate) fn diagnostic_step(&self) -> u8 {
        match self {
            #[cfg(feature = "diagnostics")]
            Self::Renderer => unreachable!("session preview fixture"),
            #[cfg(feature = "diagnostics")]
            Self::Preview(host) => host.diagnostic_step(),
            Self::Aside { .. } => unreachable!("diagnostic-only fixture"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aside_session::AsideSessionUi;
    use crate::saves::{DirectorySaves, SaveService, SaveStorage};
    use reel_engine::{Epoch, Session, SessionId, aside::VmLimits};
    use std::{path::Path, sync::Arc};

    mod capture_input;

    fn capture_session(
        driver: AsideSessionUi,
        directory: &Path,
    ) -> (PlayerSession, Arc<DirectorySaves>) {
        use reel_core::{budget::QueueLimits, wake::WakeSignal};

        const MAX_BYTES: u64 = 16 << 20;
        let storage = Arc::new(DirectorySaves::new(directory, MAX_BYTES));
        let service = SaveService::new(
            storage.clone(),
            QueueLimits {
                max_requests: 1,
                max_bytes: MAX_BYTES,
            },
            WakeSignal::new(|| {}),
        );
        let session = PlayerSession::aside(StoryRuntime::new(driver, Some(service)));
        (session, storage)
    }

    #[test]
    fn stage_sync_preserves_idle_ui_and_timed_waits_without_dialogue() {
        use reel_core::clock::MonoTime;

        for timed in [false, true] {
            let ending = if timed {
                "await delay(2).run(); panel.opacity = 0.5;"
            } else {
                ""
            };
            let driver = AsideSessionUi::from_source(
                Session::new(SessionId(1), Epoch(1)).unwrap(),
                &format!(
                    "fn main() {{ let panel = button(width: 80, height: 40, on_click: |event| {{ event.target.opacity = 0.25; }}); stage.replace(panel); {ending} }}"
                ),
                "idle_ui",
                1,
                "main",
                "en",
                VmLimits::default(),
            )
            .unwrap();
            let (mut bridge, root) = driver.detached_presentation().unwrap();
            let mut session = PlayerSession::aside(StoryRuntime::new(driver, None));
            let settle = |session: &mut PlayerSession, bridge: &mut PresentationBridge, now| {
                for _ in 0..1000 {
                    session
                        .tick(
                            SliceBudget::default(),
                            crate::story_runtime::FrameProduction::Ready,
                            || now,
                        )
                        .unwrap();
                    session.sync(bridge, root).unwrap();
                    let deadline = session
                        .wake_deadline(MonoTime(now), crate::story_runtime::FrameProduction::Ready);
                    if deadline.is_none_or(|(deadline, _)| deadline.0 > now + 1_000_000) {
                        return;
                    }
                }
                panic!("stage synchronization kept an idle VM runnable");
            };
            settle(&mut session, &mut bridge, 0);
            let expected = timed.then_some((
                MonoTime(2_000_000_000),
                crate::story_runtime::WakeSource::Activity,
            ));
            assert_eq!(
                session.wake_deadline(MonoTime(0), crate::story_runtime::FrameProduction::Ready),
                expected
            );
            let initial = session.projection_stamp();
            for _ in 0..100 {
                session.sync(&mut bridge, root).unwrap();
                assert_eq!(
                    session
                        .wake_deadline(MonoTime(0), crate::story_runtime::FrameProduction::Ready),
                    expected
                );
                assert_eq!(session.projection_stamp(), initial);
            }
            if timed {
                settle(&mut session, &mut bridge, 2_000_000_000);
                assert_eq!(
                    session.wake_deadline(
                        MonoTime(2_000_000_000),
                        crate::story_runtime::FrameProduction::Ready
                    ),
                    None
                );
                assert_ne!(session.projection_stamp(), initial);
            }
            session.close().unwrap();
            settle(&mut session, &mut bridge, 2_000_000_000);
            assert!(session.close_complete());
        }
    }

    #[test]
    fn suspension_accounts_for_the_last_visible_reveal_before_revoking_presentation() {
        use reel_core::identity::{FrameId, SurfaceEpoch};
        use reel_ui::bridge::{NoticeResult, PresentationNotice, PresentationOutcome};

        let driver = AsideSessionUi::from_source(
            Session::new(SessionId(1), Epoch(1)).unwrap(),
            r#"fn main() { game.configure(text_speed: 10); stage.replace(stack()); narrator("ABC"); }"#,
            "visible_reveal",
            1,
            "main",
            "en",
            VmLimits::default(),
        )
        .unwrap();
        let mut session = PlayerSession::aside(StoryRuntime::new(driver, None));
        let story = session.story_mut().unwrap();
        for _ in 0..1000 {
            if !story.needs_tick() {
                break;
            }
            story.tick(SliceBudget::default(), || 0).unwrap();
        }
        let driver = story.driver_mut().unwrap();
        let (mut bridge, root) = crate::session::tests::mount(driver.ui());
        driver.sync(&mut bridge, root).unwrap();
        let (source, receipt) = driver
            .record(&mut bridge, root, FrameId(1))
            .unwrap()
            .unwrap();
        assert_eq!(
            bridge.resolve(PresentationNotice::new(
                source.key(),
                SurfaceEpoch(1),
                PresentationOutcome::Accepted(FrameId(1)),
            )),
            NoticeResult::Accepted,
        );
        driver.presented(&bridge, &receipt).unwrap();
        story.tick(SliceBudget::default(), || 0).unwrap();
        session.suspend(100_000_000).unwrap();
        session.resume(10_100_000_000);
        let ui = session.ui().unwrap();
        let Some(reel_engine::InteractionView::Dialogue(line)) = ui.session().view().interaction
        else {
            panic!("missing dialogue");
        };
        assert_eq!(line.lines()[0].visible_text(), "A");
        assert!(!ui.dialogue_needs_time(), "resume needs a new presentation");
    }

    #[test]
    fn mouse_hover_during_capture_preserves_save_and_coalesces_pending_motion() {
        use reel_ui::core::{PointerInfo, PointerState, PointerType, PointerUpdate};

        let driver = AsideSessionUi::from_source(
            Session::new(SessionId(1), Epoch(1)).unwrap(),
            r#"use std::resume::{state,root,flow,point};
                class World{let marker:int=1;}
                state(World,"hover-world");root(main,"hover");
                fn story(value:World){flow("hover-story");point("waiting");choose([{key:"done",label:"Done"}]);}
                fn main(value:World=model(World())) {
                    let choice=game.choice();
                    let worker=spawn(||{
                        await when(||choice.active);
                        await saves.save("hover");
                        choice.select(choice.options[0].id);
                    });
                    run_flow(story,value);await worker;stage.replace(text("saved"));
                }"#,
            "hover_save",
            1,
            "main",
            "en",
            VmLimits::default(),
        )
        .unwrap();
        let (mut bridge, root) = driver.detached_presentation().unwrap();
        let folder = tempfile::tempdir().unwrap();
        let (mut window, storage) = capture_session(driver, folder.path());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut captured = false;
        while window.needs_tick() {
            assert!(std::time::Instant::now() < deadline, "save did not settle");
            window
                .tick(
                    SliceBudget::default(),
                    crate::story_runtime::FrameProduction::Ready,
                    || 0,
                )
                .unwrap();
            if matches!(&window, PlayerSession::Aside { story, .. } if story.capturing()) {
                captured = true;
                for x in [10., 20., 30.] {
                    window
                        .handle_pointer(
                            &mut bridge,
                            PointerEvent::Move(PointerUpdate {
                                pointer: PointerInfo {
                                    pointer_id: None,
                                    persistent_device_id: None,
                                    pointer_type: PointerType::Mouse,
                                },
                                current: PointerState {
                                    position: (x, 10.).into(),
                                    ..Default::default()
                                },
                                coalesced: vec![],
                                predicted: vec![],
                            }),
                        )
                        .unwrap();
                    window.after_input(&mut bridge, root).unwrap();
                }
                assert!(
                    matches!(&window, PlayerSession::Aside { story, hover: Some(PointerEvent::Move(e)) }
                    if story.capturing() && e.current.position.x == 30.)
                );
            }
            window.sync(&mut bridge, root).unwrap();
            std::thread::yield_now();
        }
        assert!(captured);
        assert!(
            matches!(&window, PlayerSession::Aside { story, hover: None }
            if story.driver().state() == crate::aside_session::StoryState::Finished)
        );
        assert_eq!(storage.list().unwrap().len(), 1);
        window.close().unwrap();
        storage.delete("hover").unwrap();
        assert!(folder.path().read_dir().unwrap().next().is_none());
    }

    #[test]
    fn font_configuration_is_required_at_presentation_and_can_run_after_startup_slices() {
        for (body, supplied) in [
            ("stage.replace(text(\"hello\"));", false),
            ("", false),
            (
                "let mut n=0; while n<100 {n+=1;} game.configure(fonts: [\"body.ttf\", \"cjk.ttf\"]); try {game.configure(fonts: []);} catch error {} stage.replace(text(\"hello\"));",
                true,
            ),
        ] {
            let driver = AsideSessionUi::from_source(
                Session::new(SessionId(1), Epoch(1)).unwrap(),
                &format!("fn main(){{{body}}}"),
                "fonts",
                1,
                "main",
                "en",
                VmLimits::default(),
            )
            .unwrap();
            let mut session = PlayerSession::aside(StoryRuntime::new(driver, None));
            assert!(
                session.check_fonts().is_ok(),
                "main must be allowed to initialize"
            );
            for _ in 0..10_000 {
                if !session.needs_tick() {
                    break;
                }
                session
                    .tick(
                        SliceBudget::default(),
                        crate::story_runtime::FrameProduction::Ready,
                        || 0,
                    )
                    .unwrap();
                if supplied {
                    session.check_fonts().unwrap();
                }
            }
            assert!(!session.needs_tick());
            assert_eq!(session.check_fonts().is_ok(), supplied);
        }
    }
}
