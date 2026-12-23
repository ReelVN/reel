//! Load identities own their source until take or cancellation. The order index
//! keeps admission deterministic across table growth and out-of-order completion.
use super::*;
use hashbrown::HashTable;
use reel_core::budget::{BudgetTicket, collections::reserve_table};

struct Slot {
    id: LoadId,
    load: Load,
    _source: BudgetTicket,
}

#[derive(Default)]
pub(super) struct Loads {
    slots: HashTable<Slot>,
    storage: Option<BudgetTicket>,
    // Only local candidates. A ticket leaves this list during IO or decoding.
    order: Vec<LoadId>,
    changed: bool,
    admission: driver::Admission,
    order_storage: Option<BudgetTicket>,
    wake_on_release: Option<WakeSignal>,
}

impl Loads {
    pub(super) fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    pub(super) fn len(&self) -> usize {
        self.slots.len()
    }

    pub(super) fn get(&self, id: &LoadId) -> Option<&Load> {
        Some(&self.slots.find(id.0, |slot| slot.id == *id)?.load)
    }

    pub(super) fn get_mut(&mut self, id: &LoadId) -> Option<&mut Load> {
        Some(&mut self.slots.find_mut(id.0, |slot| slot.id == *id)?.load)
    }

    #[cfg(test)]
    pub(super) fn values(&self) -> impl Iterator<Item = &Load> {
        self.slots.iter().map(|slot| &slot.load)
    }

    pub(super) fn clear(&mut self) {
        let wake = self.wake_on_release.take();
        *self = Self::default();
        if let Some(wake) = wake {
            wake.wake();
        }
    }

    pub(super) fn remove(&mut self, id: &LoadId) -> Option<Load> {
        let (slot, _) = self
            .slots
            .find_entry(id.0, |slot| slot.id == *id)
            .ok()?
            .remove();
        if self.is_empty() {
            self.clear();
        } else {
            self.unschedule(*id);
            // Cancelling an exclusive candidate releases later decodes from
            // its workspace barrier even though no worker will report it.
            if matches!(slot.load.phase, Phase::Image(..)) {
                self.retry();
            }
            if let Some(wake) = self.wake_on_release.take() {
                wake.wake();
            }
        }
        Some(slot.load)
    }

    fn reserve(&mut self, pool: &BudgetPool, load: &Load) -> Result<BudgetTicket, RejectReason> {
        let bytes = load.source.key.0.capacity() as u64;
        // Check growth with room for the first delivery. The actual blob and
        // descriptor are reserved only on a miss, not once per queued request.
        let key_len = load.source.key.0.len();
        let delivery = match load.kind {
            AssetKind::Bytes => 0,
            AssetKind::Image if load.image_use == ImageUse::Reload => {
                OwnedResource::PIXEL_METADATA_BYTES
            }
            AssetKind::Image => {
                OwnedResource::PIXEL_METADATA_BYTES + OwnedResource::base_descriptor_bytes(key_len)
            }
            AssetKind::Font | AssetKind::EffectShader => {
                OwnedResource::BLOB_METADATA_BYTES + OwnedResource::base_descriptor_bytes(key_len)
            }
        };
        let mut source = pool.reserve(bytes + delivery)?;
        // Keep space for every admitted worker to return to the queue.
        if self.slots.len() == self.order.capacity() {
            let capacity = self.order.capacity().max(2) * 2;
            let mut ticket = pool.reserve((capacity * size_of::<LoadId>()) as u64)?;
            self.order
                .try_reserve_exact(capacity - self.order.len())
                .map_err(|_| RejectReason::new(RejectCode::OutOfMemory, "asset request order"))?;
            ticket.resize((self.order.capacity() * size_of::<LoadId>()) as u64)?;
            self.order_storage = Some(ticket);
        }
        reserve_table(&mut self.slots, 1, &mut self.storage, pool, |slot| {
            slot.id.0
        })?;
        source.resize(bytes)?;
        Ok(source)
    }

    pub(super) fn insert(
        &mut self,
        id: LoadId,
        load: Load,
        storage: &mut AssetStorage,
        wake: &WakeSignal,
    ) -> Result<(), RejectReason> {
        let key_capacity = load.source.key.0.capacity() as u64;
        let mut result = self.reserve(&storage.metadata, &load);
        if result.as_ref().is_err_and(|e| e.code == RejectCode::Busy) {
            if key_capacity > storage.metadata.snapshot().limits.max_bytes {
                return Err(RejectReason::invalid(
                    "asset source exceeds metadata capacity",
                ));
            }
            let before = storage.metadata.available_bytes();
            storage.origins.make_metadata_room(u64::MAX);
            if storage.metadata.available_bytes() > before {
                result = self.reserve(&storage.metadata, &load);
            }
        }
        let source = result.map_err(|error| {
            if self.is_empty() {
                self.clear();
                if error.code == RejectCode::Busy {
                    return RejectReason::invalid("asset request exceeds available metadata");
                }
            } else if error.code == RejectCode::Busy {
                self.wake_on_release.get_or_insert_with(|| wake.clone());
            }
            error
        })?;
        self.slots.insert_unique(
            id.0,
            Slot {
                id,
                load,
                _source: source,
            },
            |slot| slot.id.0,
        );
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
        let load = self.get_mut(&id).expect("active ticket has a live waiter");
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
            let slot = self.slots.find_mut(id.0, |slot| slot.id == id).unwrap();
            submit(id, &mut slot.load, &mut self.admission);
            slot.load.phase.needs_submission()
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
