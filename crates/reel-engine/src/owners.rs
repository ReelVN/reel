use super::{OwnerHandle, OwnerId, Reading, SessionError, SessionStatus};

impl Reading {
    /// Root of this run's interactions.
    pub fn root_owner(&self) -> OwnerHandle {
        self.owners[0]
    }

    /// Check input or callback admission against the live owners.
    pub fn is_owner_live(&self, owner: OwnerHandle) -> bool {
        self.status == SessionStatus::Running && self.owners.contains(&owner)
    }

    /// Allocate a fresh owner in the current epoch.
    pub fn create_owner(&mut self) -> Result<OwnerHandle, SessionError> {
        self.ensure_running()?;
        let id = self.next_owner.ok_or(SessionError::IdentityExhausted)?;
        let handle = OwnerHandle {
            identity: self.identity,
            id: OwnerId(id),
        };
        self.owners
            .try_reserve(1)
            .map_err(|_| SessionError::AllocationFailed)?;
        self.owners.push(handle);
        self.next_owner = id.checked_add(1);
        Ok(handle)
    }

    /// Withdraw permission immediately. Tasks and roots retire in their scopes.
    pub fn revoke_owner(&mut self, owner: OwnerHandle) -> Result<bool, SessionError> {
        if owner.identity != self.identity {
            return Err(SessionError::ForeignOwner);
        }
        if self.status != SessionStatus::Running {
            return Ok(false);
        }
        let Some(i) = self.owners.iter().position(|&live| live == owner) else {
            return Ok(false);
        };
        self.owner_revocation_revision = self.owner_revocation_revision.wrapping_add(1);
        if i == 0 {
            self.status = SessionStatus::Cancelled;
            self.owners.truncate(1);
            self.cancel_interaction();
        } else {
            self.owners.swap_remove(i);
        }
        Ok(true)
    }
}
