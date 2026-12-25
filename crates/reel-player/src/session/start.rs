use super::*;
use reel_engine::Epoch;

impl Game {
    pub(super) fn start_session(
        &mut self,
        entry: StoryFunction,
        now_ns: u64,
        budget: SliceBudget,
        now: impl FnMut() -> u64,
    ) -> Result<(), Error> {
        if self.storage_busy() {
            return Ok(());
        }
        self.session.revoke(&mut self.media)?;
        if self.cleanup_pending() {
            self.cleanup(budget, now)?;
            if self.cleanup_pending() {
                return Ok(());
            }
        }
        let old = self.session.reader();
        let id = old.identity();
        let epoch = Epoch(id.epoch.0.checked_add(1).ok_or("session epoch exhausted")?);
        let mut reading =
            Reading::new_with_read_progress(id.session_id, epoch, old.read_progress().clone())?;
        reading.set_history_limits(old.history_limits());
        let story = self.session.story_for_entry(self.initializer, entry);
        let source_owner = reading.create_owner()?;
        let mut session = Session::open(reading, story, self.session.vm().limits())?;
        let assets = self.assets();
        session.set_asset_loader(Box::new(AssetDataLoader::with_owner(
            assets.clone(),
            MaintenanceOwner::Host,
        )))?;
        session.set_catalog_loader(Box::new(AssetCatalogLoader::with_owner(
            assets,
            self.catalogs.clone(),
            MaintenanceOwner::Host,
        )))?;
        session.inherit_game_settings(self.session.game_settings().clone());
        session.set_window_info(self.session.window_info().clone());
        self.media = self.media_factory.as_ref().map(|factory| factory());
        if self.clock.suspended()
            && let Some(output) = &mut self.media
        {
            output.suspend();
        }
        self.source_owner = source_owner;
        self.clear_input();
        self.transitions.close();
        self.transitions = Default::default();
        *self.session = session;
        self.authored_stage_revision = 0;
        self.stage_dirty = true;
        self.pending_stage = None;
        self.publish_stage();
        self.playback = Default::default();
        self.last_accepted_frame = None;
        self.clock.rebase(now_ns, 0);
        self.clock_batch = None;
        #[cfg(feature = "profiling")]
        {
            self.stage_profile = None;
        }
        self.script = Script::Ready;
        self.gc_turn = None;
        Ok(())
    }
}
