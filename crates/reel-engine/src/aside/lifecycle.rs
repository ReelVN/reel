//! Admission ends at cancellation. Scope cleanup scans roots in bounded slices.
use crate::media::MediaOutput;
use super::{AdapterError, Session, SessionBudget};
use crate::SessionStatus;

impl Session {
    pub(super) fn accepts(&self, identity: crate::SessionIdentity) -> bool {
        self.active() && self.owner.identity == identity
    }
    pub(super) fn active(&self) -> bool {
        self.reading.status() == SessionStatus::Running
    }
    pub(super) fn live(&self) -> Result<(), AdapterError> {
        if self.active() {
            Ok(())
        } else {
            Err(AdapterError::Input("owner revoked"))
        }
    }

    /// Close a completed story and release its resources.
    pub(super) fn finish(&mut self, devices: &mut MediaOutput) -> Result<(), AdapterError> {
        if self.fg.scheduler.has_tasks() || self.vm.heap().derived_pending() {
            return Err(AdapterError::Input("main task has not finished"));
        }
        self.retire(devices, SessionStatus::Ended)
    }

    /// Cancel script publication and initiate physical cleanup.
    pub fn revoke(&mut self, devices: &mut MediaOutput) -> Result<(), AdapterError> {
        self.retire(devices, SessionStatus::Cancelled)
    }

    fn retire(
        &mut self,
        devices: &mut MediaOutput,
        status: SessionStatus,
    ) -> Result<(), AdapterError> {
        if !self.active() {
            return Ok(());
        }
        self.cancel_session_tasks(devices)?;
        self.fg.scheduler
            .cancel_root_tasks(&mut self.vm, aside_vm::RootOwner(self.owner.owner_id().0))?;
        self.fg.activities.revoke(self.vm.heap_mut())?;
        self.fg.stage.retire_scene(self.vm.heap_mut(), status)?;
        self.fg.media.close();
        if let Some(output) = devices {
            output.close();
        }
        self.fg.results.clear();
        self.fg.saves.clear();
        self.fg.roots = Default::default();
        self.requests.clear();
        self.fg.transitions.clear();
        self.window.clear();
        self.fg.particles.clear();
        self.fg.narratives.clear();
        self.fg.scopes.clear();
        self.fg.scopes.roots = 0..self.vm.heap().root_slots();
        self.reading.revoke_owner(self.owner)?;
        self.reading.status = status;
        self.fg.scheduler.close_publication();
        Ok(())
    }

    /// Whether the closing scope still has tasks or roots to retire.
    pub fn cleanup_pending(&self) -> bool {
        !self.active() && (self.fg.scheduler.has_tasks() || !self.fg.scopes.roots.is_empty())
    }

    /// Run one bounded cleanup slice, returning the number of root slots examined.
    pub fn cleanup_step(
        &mut self,
        root_work: u32,
        budget: SessionBudget,
        now: impl FnMut() -> u64,
    ) -> Result<u32, AdapterError> {
        if self.active() {
            return Err(AdapterError::Input("owner not revoked"));
        }
        let roots = &mut self.fg.scopes.roots;
        let before = roots.start;
        self.vm.heap_mut().release_owner_step(
            self.fg.root_owner,
            &mut roots.start,
            root_work.min(roots.end - before),
        );
        let scanned = roots.start - before;
        self.cleanup_task(budget, now)?;
        Ok(scanned)
    }
}
