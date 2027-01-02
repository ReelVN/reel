//! Live-reload support for replacing a running story while preserving chapter progress.
use super::*;
use reel_engine::Epoch;
pub use reel_engine::aside::{ReloadOutcome, ReloadPolicy};

/// Result of hot-reloading a running [`Game`] with a newly compiled story.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HotReloadReport {
    /// Restored the saved chapter state under [`ReloadPolicy::BestEffortNearestSite`].
    Restored(ReloadOutcome),
    /// Started the newly compiled story from its entry point.
    RestartedFromEntry {
        /// Reason the previous chapter state could not be restored.
        reason: String,
    },
}

impl std::fmt::Display for HotReloadReport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Restored(outcome) => write!(f, "{outcome}"),
            Self::RestartedFromEntry { reason } => {
                write!(f, "reloaded story from entry ({reason})")
            }
        }
    }
}

impl Game {
    /// Capture a [`StorySave`](reel_engine::aside::story::StorySave) from the
    /// active session (if in a saveable chapter) and hot-reload with a newly
    /// compiled story and asset mount using [`ReloadPolicy::BestEffortNearestSite`].
    pub fn hot_reload(
        &mut self,
        story: source::CompiledStory,
        assets: crate::assets::Assets,
        translations: std::sync::Arc<reel_engine::localization::Tables>,
        options: &crate::player::PlayerOptions,
        now_ns: u64,
    ) -> Result<HotReloadReport, Error> {
        self.hot_reload_with_media(story, assets, translations, options, now_ns, None)
    }

    pub(crate) fn hot_reload_with_media(
        &mut self,
        story: source::CompiledStory,
        assets: crate::assets::Assets,
        translations: std::sync::Arc<reel_engine::localization::Tables>,
        options: &crate::player::PlayerOptions,
        now_ns: u64,
        media_factory: Option<Box<dyn Fn() -> Box<dyn reel_engine::media::MediaBackend>>>,
    ) -> Result<HotReloadReport, Error> {
        let captured_save = self.session.story_save(&self.media).ok();

        let old_reader = self.session.reader();
        let old_id = old_reader.identity();
        let epoch = Epoch(
            old_id
                .epoch
                .0
                .checked_add(1)
                .ok_or("session epoch exhausted")?,
        );
        let mut reading = Reading::new_with_read_progress(
            old_id.session_id,
            epoch,
            old_reader.read_progress().clone(),
        )?;
        reading.set_history_limits(old_reader.history_limits());
        let limits = self.session.vm().limits();
        let window_info = self.session.window_info().clone();
        let text_speed = self.session.game_settings().text_speed;

        let initializer = story.initializer;
        let source_owner = reading.create_owner()?;
        let mut new_session = Box::new(Session::open(reading, story, limits)?);
        new_session.set_asset_loader(Box::new(AssetDataLoader::with_owner(
            assets.clone(),
            MaintenanceOwner::Host,
        )))?;
        new_session.set_translations(translations, &self.locale);
        new_session.inherit_game_settings(std::sync::Arc::new(reel_engine::aside::GameSettings {
            title: options.title.clone(),
            text_speed,
            ..Default::default()
        }));
        new_session.set_window_info(window_info);

        let mut new_media = media_factory
            .as_ref()
            .or(self.media_factory.as_ref())
            .map(|factory| factory());
        if self.clock.suspended()
            && let Some(output) = &mut new_media
        {
            output.suspend();
        }

        if let Err(reason) = drive_to_initial_pause(&mut new_session, &mut new_media, &self.locale)
        {
            let _ = new_session.revoke(&mut new_media);
            return Err(reason.into());
        }

        let report = if let Some(save) = captured_save {
            match restore_best_effort(&mut new_session, &mut new_media, &self.locale, save) {
                Ok(outcome) => HotReloadReport::Restored(outcome),
                Err(reason) => HotReloadReport::RestartedFromEntry { reason },
            }
        } else {
            HotReloadReport::RestartedFromEntry {
                reason: "no active saveable chapter".into(),
            }
        };

        let _ = self.session.revoke(&mut self.media);
        self.initializer = initializer;
        if media_factory.is_some() {
            self.media_factory = media_factory;
        }
        self.media = new_media;
        let format = self.images.shader_format;
        let revision = self.images.content_revision.wrapping_add(1);
        self.images.close();
        self.images = crate::images::Images::new(assets);
        self.images.shader_format = format;
        self.images.content_revision = revision;

        self.source_owner = source_owner;
        self.clear_input();
        self.transitions.close();
        self.transitions = Default::default();
        self.session = new_session;
        self.authored_stage_revision = 0;
        self.stage_dirty = true;
        self.pending_stage = None;
        self.publish_stage();
        self.playback = Default::default();
        self.last_accepted_frame = None;
        let logical_ns = (self.session.logical_time() * 1e9) as u64;
        self.clock.rebase(now_ns, logical_ns);
        self.clock_batch = None;
        #[cfg(feature = "profiling")]
        {
            self.stage_profile = None;
        }
        self.script = Script::Ready;
        self.gc_turn = None;
        self.jump_request = None;
        Ok(report)
    }
}

fn drive_to_initial_pause(
    session: &mut Session,
    devices: &mut reel_engine::media::MediaOutput,
    locale: &str,
) -> Result<(), String> {
    for _ in 0..4096 {
        match session.step(
            Step::Run {
                devices,
                budget: SliceBudget::default(),
                host_work: 16384,
                locale,
            },
            || 0,
        ) {
            Ok(
                Progress::Continue
                | Progress::Pending
                | Progress::Initialized
                | Progress::Stage
                | Progress::Wake,
            ) => {}
            Ok(Progress::ResourceBlocked(blocked)) => {
                if session
                    .begin_collection_for_block(blocked)
                    .map_err(|e| e.to_string())?
                    == reel_engine::aside::CollectionRetry::Exhausted
                {
                    return Err("resource blocked during initial reload startup".into());
                }
                while session.vm().heap().phase() != aside_vm::GcPhase::Idle {
                    session
                        .gc_step(session.vm().heap().gc_budget())
                        .map_err(|e| e.to_string())?;
                }
            }
            Ok(
                Progress::Interaction(_)
                | Progress::Waiting
                | Progress::Idle
                | Progress::Requests
                | Progress::Finished
                | Progress::ExitRequested
                | Progress::StartRequested(_)
                | Progress::Read(_)
                | Progress::Time(_),
            ) => return Ok(()),
            Ok(Progress::Faulted(fault)) => {
                return Err(format!("reload startup failed: {fault:?}"));
            }
            Ok(Progress::Cancelled) => return Err("reload startup cancelled".into()),
            Err(error) => return Err(error.to_string()),
        }
    }
    Err("initial reload startup exceeded step budget".into())
}

fn restore_best_effort(
    session: &mut Session,
    devices: &mut reel_engine::media::MediaOutput,
    locale: &str,
    save: reel_engine::aside::story::StorySave,
) -> Result<ReloadOutcome, String> {
    session
        .begin_jump_with_policy(devices, save, ReloadPolicy::BestEffortNearestSite)
        .map_err(|e| e.to_string())?;
    for _ in 0..64 {
        match session.advance_jump(devices, locale, SliceBudget::default(), || 0) {
            Ok(true) => {
                return session
                    .commit_jump_with_outcome(devices)
                    .map_err(|e| e.to_string());
            }
            Ok(false) => {}
            Err(error) => {
                let _ = session.abort_jump(devices);
                return Err(error.to_string());
            }
        }
    }
    let _ = session.abort_jump(devices);
    Err("best-effort reload exceeded replay budget".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::{AssetOptions, Assets};
    use crate::player::PlayerOptions;
    use reel_engine::aside::source::compile_story;

    fn empty_assets() -> Assets {
        Assets::selected(AssetOptions::default(), Default::default())
    }

    fn compiled_game(source: &str) -> Game {
        let story = compile_story(source, "reload", 1, "main").unwrap();
        let reading = Reading::new(SessionId(1), Epoch(1)).unwrap();
        Game::from_compiled(
            reading,
            story,
            "en",
            VmLimits::default(),
            empty_assets(),
            Default::default(),
        )
        .unwrap()
    }

    fn drive_game(game: &mut Game) {
        for _ in 0..256 {
            if !game.needs_tick() {
                break;
            }
            game.tick(SliceBudget::default(), || 0).unwrap();
            if game.session.reader().view().interaction.is_some() {
                break;
            }
        }
    }

    fn advance_dialogue(game: &mut Game) {
        let InteractionView::Dialogue(dialogue) = game.session.reader().view().interaction.unwrap()
        else {
            panic!("expected active dialogue");
        };
        let id = dialogue.id();
        let owner = game.session.reader().root_owner();
        // First advance reveals, second completes (if reveal was not yet complete).
        for _ in 0..2 {
            if game
                .session
                .reader()
                .view()
                .interaction
                .is_none_or(|view| view.id() != id)
            {
                break;
            }
            let _ = game.session.step(
                Step::Read {
                    owner,
                    action: InputAction::Advance(id),
                },
                || 0,
            );
        }
        game.wake_input();
        drive_game(game);
    }

    #[test]
    fn game_hot_reload_restores_exact_site_and_falls_back_gracefully() {
        let v1 = r#"
            fn main() { story.play("ch", {}); }
            fn ch(state) {
                story.site("s1");
                narrator("First v1");
                story.site("s2");
                narrator("Second v1");
            }"#;
        let mut game = compiled_game(v1);
        drive_game(&mut game);
        advance_dialogue(&mut game);
        assert!(matches!(
            game.session.reader().view().interaction,
            Some(InteractionView::Dialogue(d)) if d.text() == "Second v1"
        ));

        // Exact-site text edit.
        let v2 = v1.replace("Second v1", "Second v2");
        let report = game
            .hot_reload(
                compile_story(&v2, "reload", 1, "main").unwrap(),
                empty_assets(),
                Default::default(),
                &PlayerOptions::default(),
                1_000,
            )
            .unwrap();
        assert_eq!(
            report,
            HotReloadReport::Restored(ReloadOutcome::ExactSite {
                site: "s2".into(),
                events_replayed: 1,
            })
        );
        assert!(matches!(
            game.session.reader().view().interaction,
            Some(InteractionView::Dialogue(d)) if d.text() == "Second v2"
        ));

        // Renamed target site -> falls back to s1.
        let v3 = v2.replace(r#"story.site("s2");"#, r#"story.site("s2_new");"#);
        let report = game
            .hot_reload(
                compile_story(&v3, "reload", 1, "main").unwrap(),
                empty_assets(),
                Default::default(),
                &PlayerOptions::default(),
                2_000,
            )
            .unwrap();
        assert!(matches!(
            report,
            HotReloadReport::Restored(ReloadOutcome::NearestSite {
                ref site,
                events_replayed: 0,
                dropped_events: 1,
                ..
            }) if site == "s1"
        ));
        assert!(matches!(
            game.session.reader().view().interaction,
            Some(InteractionView::Dialogue(d)) if d.text() == "First v1"
        ));
    }

    #[test]
    fn failed_startup_keeps_the_old_session_and_its_input() {
        for source in [
            r#"fn main() { narrator("old"); narrator("next"); }"#,
            r#"fn main() { story.play("ch", {}); } fn ch(s) { narrator("old"); narrator("next"); }"#,
        ] {
            let mut game = compiled_game(source);
            drive_game(&mut game);
            let old_epoch = game.session.reader().identity().epoch;
            let broken = compile_story(
                r#"fn main() { throw "startup failure"; }"#,
                "reload",
                1,
                "main",
            )
            .unwrap();
            let result = game.hot_reload(
                broken,
                empty_assets(),
                Default::default(),
                &PlayerOptions::default(),
                1_000,
            );
            assert!(result.is_err(), "{result:?}");
            assert_eq!(game.session.reader().identity().epoch, old_epoch);
            advance_dialogue(&mut game);
            assert!(matches!(game.session.reader().view().interaction,
                Some(InteractionView::Dialogue(d)) if d.text() == "next"));
        }
    }

    #[test]
    fn game_hot_reload_restarts_from_entry_when_not_in_chapter() {
        let v1 = r#"fn main() { narrator("Bare v1"); }"#;
        let mut game = compiled_game(v1);
        drive_game(&mut game);
        let v2 = r#"fn main() { narrator("Bare v2"); }"#;
        let report = game
            .hot_reload(
                compile_story(v2, "reload", 1, "main").unwrap(),
                empty_assets(),
                Default::default(),
                &PlayerOptions::default(),
                1_000,
            )
            .unwrap();
        assert!(matches!(report, HotReloadReport::RestartedFromEntry { .. }));
        drive_game(&mut game);
        assert!(matches!(
            game.session.reader().view().interaction,
            Some(InteractionView::Dialogue(d)) if d.text() == "Bare v2"
        ));
    }
}
