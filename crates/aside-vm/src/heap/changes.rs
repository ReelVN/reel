//! Coalesced weak notifications for the heap's host.
use super::{Heap, HeapError, RootHandle, ObjRef, Object, ObjectKind, Value};
#[derive(Clone, Default)]
pub(crate) struct Changes {
    pub(super) details: slab::Slab<super::object::Details>,
    pub(super) defaults: super::ObjectExtras,
    mutation_revision: u64,
    pub(crate) class_layout_version: u64,
    dirty: hashbrown::HashSet<(ObjRef, Option<u32>)>,
}

impl Changes {
    /// Advance the conservative watermark for metadata or liveness changes.
    #[inline]
    pub(crate) fn invalidate(&mut self) {
        self.mutation_revision = self.mutation_revision.wrapping_add(1);
    }

    /// All writes to class records and their arrays invalidate member lookups.
    #[inline]
    pub(super) fn advance(&mut self, object: &mut Object, structural: bool) {
        let (content, shape) = object.versions(self);
        object.set_versions(
            self,
            content.wrapping_add(1),
            shape.wrapping_add(u64::from(structural)),
        );
        if object.kind == ObjectKind::Class || object.class_members() {
            self.class_layout_version = self.class_layout_version.wrapping_add(1);
        }
        self.invalidate();
    }

    /// A new ordered dictionary starts at the same versions as individual appends.
    pub(super) fn initialize_dict(&mut self, object: &mut Object, entries: u32) {
        let count = u64::from(entries);
        object.set_versions(self, count, count);
        self.mutation_revision = self.mutation_revision.wrapping_add(count);
    }

    #[inline]
    pub(super) fn record_write(
        &mut self,
        key: ObjRef,
        object: &mut Object,
        structural: bool,
        field: Option<u32>,
    ) {
        self.advance(object, structural);
        if object.watched() {
            self.dirty.insert((key, field));
        }
    }

    /// Report the old generation before its slot becomes available for reuse.
    pub(super) fn record_retirement(&mut self, key: ObjRef, object: &Object) {
        self.invalidate();
        if object.watched() {
            self.dirty.insert((key, None));
        }
    }
}

impl Heap {
    /// Conservative watermark for cached projections of fields, collections,
    /// private host payloads and object liveness. Unrelated writes and observer
    /// changes may advance it. Pair it with `id()` and `epoch()` and discard
    /// cached stamps on reconstruction.
    pub fn mutation_revision(&self) -> u64 {
        self.changes.mutation_revision
    }

    /// Observe content writes and retirement of an object without retaining it.
    /// One subscription covers all writes for the lifetime of this object.
    pub fn watch_object(&mut self, value: Value) -> Result<RootHandle, HeapError> {
        let key = self.key(value)?;
        self.objects
            .get_mut(key)
            .ok_or(HeapError::InvalidHandle)?
            .set_watched(true);
        // Allocate the first notification bucket during mounting, before sampling.
        self.changes.dirty.reserve(1);
        Ok(self.scoped_handle(key))
    }

    /// Distinct changed storage slots since the last successful synchronization.
    /// A missing slot denotes a structural change, whole-object update or retirement.
    pub fn watched_changes(&self) -> impl Iterator<Item = (RootHandle, Option<u32>)> + '_ {
        self.changes
            .dirty
            .iter()
            .map(|&(key, field)| (self.scoped_handle(key), field))
    }

    /// Acknowledge notifications once the host has collected its pending changes.
    pub fn accept_changes(&mut self) {
        self.changes.dirty.clear();
    }
}

#[cfg(test)]
mod tests;
