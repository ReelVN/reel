use super::*;
use reel_engine::{Epoch, aside::source::StoryFunction};

impl StoryRuntime {
    pub(super) fn start_session(&mut self, now_ns: u64) -> Result<(), Error> {
        // A worker may still be committing an old save. Drain it before request
        // IDs can be reused by the replacement VM. Never queue retiring VMs.
        if self.retiring.is_some() || self.saves.as_ref().is_some_and(|s| s.busy()) {
            return Ok(());
        }
        let mut next = self.build_replacement(self.starting.unwrap())?;
        next.await_initial_stage();
        next.ui_mut().adopt_presentation();
        if self.clock.suspended() {
            next.suspend_media();
        }
        self.driver.cancel()?;
        self.replace_driver(Box::new(next));
        self.starting = None;
        self.reset_schedule(now_ns, 0);
        Ok(())
    }

    pub(super) fn adopt_restore(
        &mut self,
        mut candidate: Box<AsideSessionUi>,
        now_ns: u64,
    ) -> Result<(), Error> {
        self.driver.cancel()?;
        let logical_ns = (candidate.adapter().logical_time() * 1_000_000_000.) as u64;
        self.reset_schedule(now_ns, logical_ns);
        candidate.ui_mut().adopt_presentation();
        if !self.clock.suspended() {
            candidate.resume_media();
        }
        self.replace_driver(candidate);
        Ok(())
    }

    pub(super) fn build_replacement(
        &mut self,
        entry: StoryFunction,
    ) -> Result<AsideSessionUi, Error> {
        let next_epoch = self
            .last_epoch
            .0
            .checked_add(1)
            .ok_or("session epoch exhausted")?;
        self.last_epoch = Epoch(next_epoch);
        self.driver().replacement(self.last_epoch, entry)
    }

    fn replace_driver(&mut self, mut next: Box<AsideSessionUi>) {
        // Only the accepted replacement takes ownership of future media creation.
        next.media_factory = self.driver.media_factory.take();
        self.retiring = Some(std::mem::replace(&mut self.driver, next));
    }

    pub(super) fn reset_schedule(&mut self, now_ns: u64, logical_ns: u64) {
        self.clock.rebase(now_ns, logical_ns);
        self.clock_sample_requested = true;
        self.clock_turn_pending = false;
        #[cfg(feature = "profiling")]
        {
            self.stage_profile = None;
        }
        self.runnable = true;
        self.gc = GcSchedule::default();
    }
}
