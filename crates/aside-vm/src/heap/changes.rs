//! Bounded, non-owning mutation history for host projections.
use super::{
    Heap, HeapBudgetUsage, HeapError, RootHandle, HeapId, ObjRef, Object, ObjectKind, SessionEpoch,
    Value,
};
use slotmap::Key;

const CAPACITY: usize = 512;

/// A position in one heap session's watched-object history. Host projections
/// rebuild their dependencies after restoration or history overflow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChangeCursor {
    heap: HeapId,
    epoch: SessionEpoch,
    revision: u64,
}

struct Log {
    keys: [ObjRef; CAPACITY],
    revision: u64,
    _charge: crate::HeapReservation,
}

/// All mutations invalidate conservative caches. Only watched object writes
/// and retirement consume space in the projection history.
#[derive(Default)]
pub(crate) struct Changes {
    pub(super) details: slab::Slab<super::object::Details>,
    pub(super) defaults: super::ObjectExtras,
    mutation_revision: u64,
    pub(crate) class_layout_version: u64,
    watched: Option<Box<Log>>,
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
    pub(super) fn record_write(&mut self, key: ObjRef, object: &mut Object, structural: bool) {
        self.advance(object, structural);
        self.notify_watchers(key, object);
    }

    /// Report the old generation before its slot becomes available for reuse.
    pub(super) fn record_retirement(&mut self, key: ObjRef, object: &Object) {
        self.invalidate();
        self.notify_watchers(key, object);
    }

    fn watch(&mut self, object: &mut Object, usage: &HeapBudgetUsage) -> Result<(), HeapError> {
        if self.watched.is_none() {
            let charge = usage.reserve(size_of::<Log>() as u64)?;
            self.watched = Some(Box::new(Log {
                keys: [ObjRef::null(); CAPACITY],
                revision: 0,
                _charge: charge,
            }));
        }
        object.set_watched(true);
        Ok(())
    }

    fn notify_watchers(&mut self, key: ObjRef, object: &Object) {
        if object.watched() {
            let log = self
                .watched
                .as_mut()
                .expect("watch admission precedes publication");
            log.keys[log.revision as usize % CAPACITY] = key;
            log.revision = log.revision.wrapping_add(1);
        }
    }

    fn watched_revision(&self) -> u64 {
        self.watched.as_ref().map_or(0, |log| log.revision)
    }

    fn keys_since(&self, revision: u64) -> Option<impl Iterator<Item = ObjRef> + '_> {
        let count = self.watched_revision().checked_sub(revision)?;
        if count > CAPACITY as u64 {
            return None;
        }
        let keys = self
            .watched
            .as_ref()
            .map_or(&[][..], |log| log.keys.as_slice());
        let (head, tail) = keys.split_at(revision as usize % CAPACITY);
        Some(tail.iter().chain(head).take(count as usize).copied())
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
    /// The shared 512-entry history is charged to the heap on first use. Repeated
    /// observation is allocation-free; observation ends when the object retires.
    pub fn watch_object(&mut self, value: Value) -> Result<RootHandle, HeapError> {
        let key = self.key(value)?;
        if !self.object(key)?.watched() {
            let object = self.objects.get_mut(key).expect("validated object");
            self.changes.watch(object, &self.usage)?;
        }
        Ok(self.scoped_handle(key))
    }

    /// Capture a position after publishing a host projection's dependencies.
    pub fn change_cursor(&self) -> ChangeCursor {
        ChangeCursor {
            heap: self.id,
            epoch: self.epoch,
            revision: self.changes.watched_revision(),
        }
    }

    /// Return changed weak identities, including repeats and retired objects.
    /// `None` requires a full projection: the cursor belongs to another session
    /// or more writes occurred than the bounded history retains.
    pub fn changes_since(
        &self,
        cursor: ChangeCursor,
    ) -> Option<impl Iterator<Item = RootHandle> + '_> {
        if cursor.heap != self.id || cursor.epoch != self.epoch {
            return None;
        }
        Some(
            self.changes
                .keys_since(cursor.revision)?
                .map(move |key| self.scoped_handle(key)),
        )
    }
}

#[cfg(test)]
mod tests;
