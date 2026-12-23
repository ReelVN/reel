//! Close publication before stopping tasks. The session's owner record is
//! the sole cursor for the bounded heap scan and tracks physical release.
use super::{AdapterError, HostHandoff, OwnerRetirementRequirements, SessionBudget, SessionVm};
use crate::{OwnerLifecycle, Session, SessionError, SessionStatus};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Phase {
    Active,
    // A failed shutdown may still need to finish closing task regions.
    Revoking,
    // The owner record is committed. Retry only VM cancellation from here.
    Cancelling,
    Retiring,
    Retired,
}

impl Phase {
    pub(super) fn active(self) -> bool {
        self == Self::Active
    }

    pub(super) fn revoked(self) -> bool {
        matches!(self, Self::Retiring | Self::Retired)
    }
}

impl SessionVm {
    pub(super) fn same_session(&self, session: &Session) -> Result<(), AdapterError> {
        if session.identity() != self.owner.identity {
            return Err(AdapterError::Input("foreign session"));
        }
        Ok(())
    }

    // Host replies carry the session identity rather than a Session borrow.
    pub(super) fn accepts(&self, identity: crate::SessionIdentity) -> bool {
        self.phase.active() && self.owner.identity == identity
    }

    pub(super) fn live(&self, session: &Session) -> Result<(), AdapterError> {
        self.same_session(session)?;
        if !self.phase.active() || !session.is_owner_live(self.owner) {
            return Err(AdapterError::Input("owner revoked"));
        }
        Ok(())
    }

    /// End through the same retirement path as cancellation, retaining all
    /// declared cleanup obligations. A successful result must be claimed first.
    pub fn finish(&mut self, session: &mut Session) -> Result<(), AdapterError> {
        self.live(session)?;
        if self.main_occupied() || self.scheduler.has_tasks() || self.vm.heap().derived_pending() {
            return Err(AdapterError::Input("main task has not finished"));
        }
        self.revoke(session)?;
        session.status = SessionStatus::Ended;
        Ok(())
    }

    /// Stop publication first, cancel tasks second. Failed cancellation can
    /// resume without replacing the owner record or resetting a cleanup grant.
    pub fn revoke(&mut self, session: &mut Session) -> Result<(), AdapterError> {
        self.same_session(session)?;
        if self.phase.revoked() {
            return Ok(());
        }
        if self.phase != Phase::Cancelling {
            self.phase = Phase::Revoking;
            self.cancel_session_tasks(session)?;
            session.retire_live_peers_without_obligations();

            let requirements = self.close_resources()?;
            session.revoke_owner_with_retirement(self.owner, requirements)?;
            // The owner scan invalidates these tokens, never release them twice.
            self.handoff = HostHandoff::Vacant;
            self.pending = None;
            self.result_root = None;
            self.phase = Phase::Cancelling;
        }
        self.cancel_root_tasks()?;
        self.update_retirement(session);
        Ok(())
    }

    fn close_resources(&mut self) -> Result<OwnerRetirementRequirements, AdapterError> {
        let root_slots_end = self.vm.heap().root_slots() as usize;
        let external_resources_pending = self.media.close();
        self.translations.close();
        self.results.clear();
        self.requests = Default::default();
        self.transitions = Default::default();
        self.window = Default::default();
        self.particles.clear();
        self.activities.revoke(self.vm.heap_mut())?;
        self.stage.revoke(self.vm.heap_mut())?;
        Ok(OwnerRetirementRequirements {
            root_slots_end,
            tasks_pending: self.scheduler.has_root_tasks(),
            external_resources_pending,
        })
    }

    fn update_retirement(&mut self, session: &Session) {
        // Callbacks have independent owners and can outlive the root's record.
        self.phase = if self.scheduler.has_tasks()
            || session.owner_lifecycle(self.owner) != Some(OwnerLifecycle::Retired)
        {
            Phase::Retiring
        } else {
            Phase::Retired
        };
    }

    /// True while shutdown still needs host turns, including a failed cancellation.
    pub fn cleanup_pending(&self) -> bool {
        !matches!(self.phase, Phase::Active | Phase::Retired)
    }

    /// Returns actual root slots scanned, counting holes. Task cleanup receives
    /// its own slice budget. No task is required for host-root retirement.
    pub fn cleanup_step(
        &mut self,
        session: &mut Session,
        root_work: u32,
        budget: SessionBudget,
        now: impl FnMut() -> u64,
    ) -> Result<u32, AdapterError> {
        self.same_session(session)?;
        match self.phase {
            Phase::Active => return Err(AdapterError::Input("owner not revoked")),
            Phase::Revoking | Phase::Cancelling => self.revoke(session)?,
            Phase::Retiring => {}
            Phase::Retired => return Ok(0),
        }
        let record = session
            .owner_retirement(self.owner)
            .ok_or(SessionError::OwnerNotRevoked)?;
        // A slow or failed physical release must not pin unrelated VM roots
        // or task frames. Keep the obligation until the backend confirms it.
        let external = if record.external_resources_pending {
            self.media.poll_cleanup()
        } else {
            Ok(false)
        };
        if matches!(external, Ok(true)) {
            session.confirm_owner_resources_released(self.owner)?;
        }
        let before = record.root_cursor as u32;
        let slots = root_work.min(record.root_slots_end as u32 - before);
        let mut cursor = before;
        if slots != 0 {
            self.vm
                .heap_mut()
                .release_owner_step(self.root_owner, &mut cursor, slots);
            session.report_owner_root_progress(self.owner, cursor as usize, slots as usize)?;
        }
        self.cleanup_task(session, budget, now)?;
        self.update_retirement(session);
        external?;
        Ok(cursor - before)
    }
}
