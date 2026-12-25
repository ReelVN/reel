//! Load identities own their source until take or cancellation. The order index
//! keeps admission deterministic across table growth and out-of-order completion.
use super::*;
use hashbrown::HashMap;

#[derive(Default)]
pub(super) struct Loads {
    slots: HashMap<LoadId, Load>,
    order: Vec<LoadId>,
    changed: bool,
    admission: driver::Admission,
    wake_on_release: Option<WakeSignal>,
}

impl Loads {
    // The client queue includes completed results until take or cancellation.
    pub(super) const MAX_PENDING: usize = 4096;

    pub(super) fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub(super) fn len(&self) -> usize {
        self.slots.len()
    }

    pub(super) fn get(&self, id: &LoadId) -> Option<&Load> {
        self.slots.get(id)
    }

    pub(super) fn get_mut(&mut self, id: &LoadId) -> Option<&mut Load> {
        self.slots.get_mut(id)
    }

    #[cfg(test)]
    pub(super) fn values(&self) -> impl Iterator<Item = &Load> {
        self.slots.values()
    }

    pub(super) fn clear(&mut self) {
        let wake = self.wake_on_release.take();
        *self = Self::default();
        if let Some(wake) = wake {
            wake.wake();
        }
    }

    pub(super) fn remove(&mut self, id: &LoadId) -> Option<Load> {
        let load = self.slots.remove(id)?;
        if self.is_empty() {
            self.clear();
        } else {
            self.unschedule(*id);
            // Cancelling an exclusive candidate releases later decodes from
            // its workspace barrier even though no worker will report it.
            if matches!(load.phase, Phase::Image(..)) {
                self.retry();
            }
            if let Some(wake) = self.wake_on_release.take() {
                wake.wake();
            }
        }
        Some(load)
    }

    pub(super) fn insert(
        &mut self,
        id: LoadId,
        load: Load,
        wake: &WakeSignal,
    ) -> Result<(), RejectReason> {
        if self.len() == Self::MAX_PENDING {
            self.wake_on_release.get_or_insert_with(|| wake.clone());
            return Err(RejectReason::new(
                RejectCode::Busy,
                "asset request queue full",
            ));
        }
        self.slots.insert(id, load);
        self.order.push(id);
        self.changed = true;
        Ok(())
    }

    pub(super) fn unschedule(&mut self, id: LoadId) {
        if let Ok(index) = self.order.binary_search(&id) {
            self.order.remove(index);
        }
    }

    pub(super) fn retry(&mut self) {
        self.changed = true;
    }

    pub(super) fn can_submit(&self, storage: &AssetStorage) -> bool {
        !self.order.is_empty() && (self.changed || self.admission.capacity_returned(storage))
    }

    /// A worker returns its slot exactly once. A new phase resumes at the
    /// original request position, even when the workers finish out of order.
    pub(super) fn complete(
        &mut self,
        id: LoadId,
        complete: impl FnOnce(&mut Load) -> Result<Phase, String>,
    ) {
        // Cancellation detaches the consumer. The worker still returns one terminal event.
        let Some(load) = self.get_mut(&id) else {
            return;
        };
        load.phase = complete(load).unwrap_or_else(Phase::failed);
        if load.phase.needs_submission() {
            let at = self.order.binary_search(&id).unwrap_err();
            self.order.insert(at, id);
        }
    }

    pub(super) fn submit(
        &mut self,
        mut submit: impl FnMut(LoadId, &mut Load, &mut driver::Admission),
    ) {
        self.changed = false;
        self.admission = driver::Admission::default();
        self.order.retain(|&id| {
            let load = self.slots.get_mut(&id).unwrap();
            submit(id, load, &mut self.admission);
            load.phase.needs_submission()
        });
    }

    pub(super) fn next_atlas(&self, after: LoadId, limit: LoadId) -> Option<LoadId> {
        let start = self.order.partition_point(|id| *id <= after);
        self.order[start..]
            .iter()
            .copied()
            .take_while(|id| *id <= limit)
            .find(|id| matches!(self[id].phase, Phase::AtlasResolve(_) | Phase::AtlasWait(_)))
    }
}

impl std::ops::Index<&LoadId> for Loads {
    type Output = Load;
    fn index(&self, id: &LoadId) -> &Load {
        self.get(id).expect("active load")
    }
}
