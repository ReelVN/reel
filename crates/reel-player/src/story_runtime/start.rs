use super::*;
use reel_engine::{Epoch, aside::saves::HistoryJump};

impl StoryRuntime {
    pub(super) fn start_session(&mut self, entry: StoryFunction, now_ns: u64) -> Result<(), Error> {
        // A worker may still be committing an old save. Drain it before request
        // IDs can be reused by the replacement VM. Never queue retiring VMs.
        if self.retiring.is_some() || self.pending_save().is_some() {
            return Ok(());
        }
        let mut next = self.build_replacement(entry)?;
        next.await_initial_stage();
        if self.clock.suspended() {
            next.suspend_media();
        }
        self.adopt_session(next, None, now_ns)
    }

    pub(super) fn adopt_restore(
        &mut self,
        restore: Restore,
        jump: Option<HistoryJump>,
        now_ns: u64,
    ) -> Result<(), Error> {
        // Restore prepared the candidate with its output suspended. Keep it
        // gated until the outgoing VM has released playback and the swap commits.
        self.adopt_session(restore.into_driver(), jump, now_ns)?;
        if !self.clock.suspended() {
            self.driver.resume_media();
        }
        Ok(())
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

    /// A failed candidate occupies the same single retirement slot as the
    /// outgoing generation of a successful replacement. Keep ownership even
    /// if revocation itself fails, so the next maintenance turn can retry.
    pub(super) fn retire_candidate(&mut self, candidate: Box<AsideSessionUi>) -> Result<(), Error> {
        assert!(self.retiring.is_none());
        self.retiring.insert(candidate).cancel()
    }

    fn adopt_session(
        &mut self,
        mut next: Box<AsideSessionUi>,
        jump: Option<HistoryJump>,
        now_ns: u64,
    ) -> Result<(), Error> {
        debug_assert!(self.retiring.is_none());
        // Cancellation is the last fallible step. Only transfer history and
        // install the replacement after the outgoing VM has been revoked.
        if let Err(error) = self.driver.cancel() {
            self.retire_candidate(next)?;
            return Err(error);
        }
        if let Some(jump) = jump {
            next.adopt_history_jump(&mut self.driver, jump);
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
