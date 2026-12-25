use super::*;
use reel_engine::Epoch;

impl StoryRuntime {
    pub(super) fn start_session(&mut self, entry: StoryFunction, now_ns: u64) -> Result<(), Error> {
        // A worker may still be committing an old save. Drain it before request
        // IDs can be reused by the replacement VM. Never queue retiring VMs.
        if self.retiring.is_some() || self.storage_busy() {
            return Ok(());
        }
        let mut next = self.build_replacement(entry)?;
        next.await_initial_stage();
        if self.clock.suspended() {
            next.suspend_media();
        }
        self.adopt_session(next, now_ns)
    }

    pub(super) fn build_replacement(
        &mut self,
        entry: StoryFunction,
    ) -> Result<Box<AsideSessionUi>, Error> {
        let next_epoch = self
            .last_epoch
            .0
            .checked_add(1)
            .ok_or("session epoch exhausted")?;
        self.last_epoch = Epoch(next_epoch);
        let mut next = self.driver().replacement(self.last_epoch, entry)?;
        if let Some(factory) = &self.media_factory {
            next.adapter_mut().set_media(factory())?;
        }
        Ok(Box::new(next))
    }

    fn adopt_session(&mut self, mut next: Box<AsideSessionUi>, now_ns: u64) -> Result<(), Error> {
        debug_assert!(self.retiring.is_none());
        if let Err(error) = self.driver.cancel() {
            self.retiring.insert(next).cancel()?;
            return Err(error);
        }
        next.ui_mut().adopt_presentation();
        let logical_ns = (next.adapter().logical_time() * 1_000_000_000.) as u64;
        self.retiring = Some(std::mem::replace(&mut self.driver, next));
        self.clock.rebase(now_ns, logical_ns);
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
