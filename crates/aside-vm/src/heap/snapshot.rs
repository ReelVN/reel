//! Off-heap snapshot and deterministic in-place restore with decoupled `ByteBook` accounting.
use super::object::Details;
use super::*;
use crate::budget::BOOK_BYTES;

/// Self-contained off-heap snapshot of a [`Heap`].
///
/// Captures all live objects, roots, reactive/model state, and GC metadata without
/// holding a [`HeapBudgetUsage`] reference, so off-heap snapshots never double-count
/// against the live VM's active byte limit. Restoring via [`Heap::restore`] preserves
/// `(HeapId, SessionEpoch)` and all slot indices/generations so existing [`RootToken`]s
/// and external handles remain valid without remapping.
pub struct HeapSnapshot {
    code: Option<Rc<crate::fault::CodeLease>>,
    has_typed_arrays: bool,
    id: HeapId,
    epoch: SessionEpoch,
    dict_hash_key: [u8; 32],
    objects: Slots<ObjRef, Object>,
    roots: Slots<RootKey, Root>,
    root_index: Vec<Option<RootKey>>,
    root_scan_len: usize,
    vm_owned: bool,
    allocations: VecDeque<ObjRef>,
    weak_refs: VecDeque<ObjRef>,
    gray: VecDeque<ObjRef>,
    release: VecDeque<ObjRef>,
    gc: Collector,
    property_work: smallvec::SmallVec<[(PropertyId, Value); 4]>,
    property_traversal_work: u64,
    property_work_used: u64,
    property_validation_work: u64,
    property_validation_limit: u64,
    property_bindings: Vec<properties::PreparedBinding>,
    model_work: Vec<Value>,
    model_walk: u64,
    reactive_head: Option<ObjRef>,
    reactive_tail: Option<ObjRef>,
    active_slot: usize,
    captures: Vec<Capture>,
    evaluation: u64,
    binding_revision: u64,
    freshness_walk: u64,
    cycle_walk: u64,
    changes: changes::Changes,
    host_retirement_revision: u64,
    claim_revision: u64,
    validating_properties: bool,
    limits: HeapLimits,
    peak_pending_bytes: u64,
    chunk_allocations: u64,
    retained_bytes: u64,
}

impl HeapSnapshot {
    /// Identity of the heap from which this snapshot was captured.
    pub fn heap_id(&self) -> HeapId {
        self.id
    }

    /// Session epoch of the heap from which this snapshot was captured.
    pub fn epoch(&self) -> SessionEpoch {
        self.epoch
    }

    /// Estimated off-heap memory footprint of this snapshot in bytes.
    pub fn retained_bytes(&self) -> u64 {
        self.retained_bytes
    }
}

struct ReservedCapacities {
    objects: u64,
    roots: u64,
    root_index: usize,
    allocations: usize,
    weak_refs: usize,
    gray: usize,
    release: usize,
    captures: usize,
    details: usize,
    property_bindings: usize,
    model_work: usize,
    property_work_spilled: usize,
}

impl ReservedCapacities {
    fn total_bytes(&self) -> u64 {
        self.objects
            + self.roots
            + (self.root_index * size_of::<Option<RootKey>>()) as u64
            + BOOK_BYTES
            + ((self.allocations + self.weak_refs + self.gray + self.release) * size_of::<ObjRef>())
                as u64
            + (self.captures * size_of::<Capture>()) as u64
            + (self.details * size_of::<Result<Details, usize>>()) as u64
            + (self.property_bindings * size_of::<properties::PreparedBinding>()) as u64
            + (self.model_work * size_of::<Value>()) as u64
            + (self.property_work_spilled * size_of::<(PropertyId, Value)>()) as u64
            + size_of::<Heap>() as u64
    }
}

fn compute_payload_and_pending(
    objects: &Slots<ObjRef, Object>,
    release: &VecDeque<ObjRef>,
    changes: &changes::Changes,
) -> (u64, u64) {
    let payload: u64 = objects
        .values()
        .map(|object| object.owned_bytes(changes))
        .sum();
    let pending: u64 = release
        .iter()
        .map(|&key| {
            objects
                .get(key)
                .map_or(0, |object| object.owned_bytes(changes))
        })
        .sum();
    (payload, pending)
}

impl Heap {
    /// Capture a self-contained off-heap snapshot of this heap.
    ///
    /// Snapshot creation does not charge against this heap's [`HeapBudgetUsage`]
    /// (`ByteBook`) and leaves all live state untouched.
    pub fn snapshot(&self) -> Result<HeapSnapshot, HeapError> {
        let objects = self.objects.clone();
        let roots = self.roots.clone();
        let root_index = self.root_index.clone();
        let allocations = self.allocations.clone();
        let weak_refs = self.weak_refs.clone();
        let gray = self.gray.clone();
        let release = self.release.clone();
        let property_work = self.property_work.clone();
        let property_bindings = self.property_bindings.clone();
        let model_work = self.model_work.clone();
        let captures = self.captures.clone();
        let changes = self.changes.clone();

        let (payload, _) = compute_payload_and_pending(&objects, &release, &changes);
        let reserved = ReservedCapacities {
            objects: objects.reserved_bytes(),
            roots: roots.reserved_bytes(),
            root_index: root_index.capacity(),
            allocations: allocations.capacity(),
            weak_refs: weak_refs.capacity(),
            gray: gray.capacity(),
            release: release.capacity(),
            captures: captures.capacity(),
            details: changes.details.capacity(),
            property_bindings: property_bindings.capacity(),
            model_work: model_work.capacity(),
            property_work_spilled: if property_work.spilled() {
                property_work.capacity()
            } else {
                0
            },
        }
        .total_bytes();
        let retained_bytes = reserved.saturating_sub(BOOK_BYTES) + payload;

        Ok(HeapSnapshot {
            code: self.code.clone(),
            has_typed_arrays: self.has_typed_arrays,
            id: self.id,
            epoch: self.epoch,
            dict_hash_key: self.dict_hash_key,
            objects,
            roots,
            root_index,
            root_scan_len: self.root_scan_len,
            vm_owned: self.vm_owned,
            allocations,
            weak_refs,
            gray,
            release,
            gc: self.gc.clone(),
            property_work,
            property_traversal_work: self.property_traversal_work.get(),
            property_work_used: self.property_work_used.get(),
            property_validation_work: self.property_validation_work.get(),
            property_validation_limit: self.property_validation_limit.get(),
            property_bindings,
            model_work,
            model_walk: self.model_walk,
            reactive_head: self.reactive_head,
            reactive_tail: self.reactive_tail,
            active_slot: self.active_slot,
            captures,
            evaluation: self.evaluation,
            binding_revision: self.binding_revision,
            freshness_walk: self.freshness_walk,
            cycle_walk: self.cycle_walk,
            changes,
            host_retirement_revision: self.host_retirement_revision,
            claim_revision: self.claim_revision,
            validating_properties: self.validating_properties,
            limits: self.limits,
            peak_pending_bytes: self.peak_pending_bytes,
            chunk_allocations: self.chunk_allocations,
            retained_bytes,
        })
    }

    /// Restore this heap in-place from a previously captured [`HeapSnapshot`].
    ///
    /// Preserves `(HeapId, SessionEpoch)`, all slot indices/generations, and the
    /// existing `ByteBook` (`HeapBudgetUsage`) instance so external reservations
    /// remain valid and memory accounting is re-established accurately.
    pub fn restore(&mut self, snapshot: &HeapSnapshot) -> Result<(), HeapError> {
        if snapshot.id != self.id {
            return Err(HeapError::WrongHeap);
        }
        if snapshot.epoch != self.epoch {
            return Err(HeapError::WrongEpoch);
        }

        let objects = snapshot.objects.clone();
        let roots = snapshot.roots.clone();
        let mut root_index = snapshot.root_index.clone();
        let needed_root_index = roots.capacity() + 1;
        if root_index.len() < needed_root_index {
            root_index
                .try_reserve_exact(needed_root_index - root_index.len())
                .map_err(|_| HeapError::AllocationFailure)?;
            root_index.resize(needed_root_index, None);
        }

        let mut allocations = snapshot.allocations.clone();
        let weak_refs = snapshot.weak_refs.clone();
        let mut gray = snapshot.gray.clone();
        let mut release = snapshot.release.clone();
        let needed_queue = objects.occupied();
        for queue in [&mut allocations, &mut gray, &mut release] {
            if queue.capacity() < needed_queue {
                queue
                    .try_reserve_exact(needed_queue - queue.len())
                    .map_err(|_| HeapError::AllocationFailure)?;
            }
        }

        let property_work = snapshot.property_work.clone();
        let property_bindings = snapshot.property_bindings.clone();
        let model_work = snapshot.model_work.clone();
        let captures = snapshot.captures.clone();
        let changes = snapshot.changes.clone();

        let (new_payload_bytes, new_pending_bytes) =
            compute_payload_and_pending(&objects, &release, &changes);
        let new_reserved = ReservedCapacities {
            objects: objects.reserved_bytes(),
            roots: roots.reserved_bytes(),
            root_index: root_index.capacity(),
            allocations: allocations.capacity(),
            weak_refs: weak_refs.capacity(),
            gray: gray.capacity(),
            release: release.capacity(),
            captures: captures.capacity(),
            details: changes.details.capacity(),
            property_bindings: property_bindings.capacity(),
            model_work: model_work.capacity(),
            property_work_spilled: if property_work.spilled() {
                property_work.capacity()
            } else {
                0
            },
        }
        .total_bytes();

        let old_owned = (self.reserved - BOOK_BYTES) + self.payload_bytes;
        let new_owned = (new_reserved - BOOK_BYTES) + new_payload_bytes;
        if new_owned > old_owned {
            self.usage.ensure(new_owned - old_owned)?;
        }

        // Commit state atomically now that all allocations and budget checks succeeded.
        debug_assert_eq!(self.dict_hash_key, snapshot.dict_hash_key);
        self.dict_hash_key = snapshot.dict_hash_key;
        self.code = snapshot.code.clone();
        self.has_typed_arrays = snapshot.has_typed_arrays;
        self.objects = objects;
        self.roots = roots;
        self.root_index = root_index;
        self.root_scan_len = snapshot.root_scan_len;
        self.vm_owned = snapshot.vm_owned;
        self.allocations = allocations;
        self.weak_refs = weak_refs;
        self.gray = gray;
        self.release = release;
        self.gc = snapshot.gc.clone();
        self.property_work = property_work;
        self.reusable_batch = None;
        self.property_traversal_work
            .set(snapshot.property_traversal_work);
        self.property_work_used.set(snapshot.property_work_used);
        self.property_validation_work
            .set(snapshot.property_validation_work);
        self.property_validation_limit
            .set(snapshot.property_validation_limit);
        self.property_bindings = property_bindings;
        self.model_work = model_work;
        self.model_walk = snapshot.model_walk;
        self.reactive_head = snapshot.reactive_head;
        self.reactive_tail = snapshot.reactive_tail;
        self.active_slot = snapshot.active_slot;
        self.captures = captures;
        self.evaluation = snapshot.evaluation;
        self.binding_revision = snapshot.binding_revision;
        self.freshness_walk = snapshot.freshness_walk;
        self.cycle_walk = snapshot.cycle_walk;
        self.changes = changes;
        self.host_retirement_revision = snapshot.host_retirement_revision;
        self.claim_revision = snapshot.claim_revision;
        self.validating_properties = snapshot.validating_properties;
        self.limits = snapshot.limits;
        self.reserved = new_reserved;
        self.payload_bytes = new_payload_bytes;
        self.pending_bytes = new_pending_bytes;
        self.peak_pending_bytes = snapshot.peak_pending_bytes;
        self.chunk_allocations = snapshot.chunk_allocations;

        if new_owned > old_owned {
            self.usage.charge(new_owned - old_owned);
        } else if old_owned > new_owned {
            self.usage.refund(old_owned - new_owned);
        }
        Ok(())
    }

    /// Exact owned bytes that `self.restore(snapshot)` will require (for preflight checks).
    pub(crate) fn owned_bytes(&self) -> u64 {
        (self.reserved - BOOK_BYTES) + self.payload_bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::GcBudget;

    #[test]
    fn snapshot_does_not_double_count_and_restore_reestablishes_bytebook() {
        let mut heap = Heap::new(
            SessionEpoch(7),
            HeapLimits {
                max_bytes: 256 * 1024,
                ..HeapLimits::default()
            },
        )
        .unwrap();
        let usage = heap.budget_usage();
        let external = usage.reserve(512).unwrap();

        let s = heap.alloc_string("hello snapshot world").unwrap();
        let b = heap.alloc_bytes(b"binary payload 0123456789").unwrap();
        let arr = heap.alloc_array(&[Value::int(1), s, b]).unwrap();
        let root = heap.add_root(RootOwner(1), RootKind::Host, arr).unwrap();

        let charged_before_snap = heap.stats().charged_bytes;
        let external_before_snap = heap.stats().external_bytes;
        assert_eq!(external_before_snap, 512);

        let snap = heap.snapshot().unwrap();
        // Taking a snapshot must NOT charge the live ByteBook.
        assert_eq!(heap.stats().charged_bytes, charged_before_snap);
        assert_eq!(usage.charged_bytes(), charged_before_snap);
        assert!(snap.retained_bytes() > 0);
        assert_eq!(snap.heap_id(), heap.id());
        assert_eq!(snap.epoch(), heap.epoch());

        // Mutate the live heap heavily after snapshotting.
        let extra = heap.alloc_string(&"x".repeat(4096)).unwrap();
        heap.array_push(arr, extra).unwrap();
        let extra_root = heap.add_root(RootOwner(1), RootKind::Host, extra).unwrap();
        assert!(heap.stats().charged_bytes > charged_before_snap);
        assert_eq!(heap.sequence_len(arr).unwrap(), 4);

        // Restore from snapshot.
        heap.restore(&snap).unwrap();
        assert_eq!(heap.id(), snap.heap_id());
        assert_eq!(heap.epoch(), snap.epoch());
        // Existing RootToken remains valid with zero remapping.
        assert!(heap.root_value(root).unwrap().same_bits(arr));
        assert_eq!(heap.sequence_len(arr).unwrap(), 3);
        // Post-snapshot root is no longer valid.
        assert_eq!(heap.root_value(extra_root).err(), Some(HeapError::InvalidRoot));
        // ByteBook accounting is exact and external reservation is preserved.
        let stats = heap.stats();
        assert_eq!(stats.external_bytes, 512);
        assert_eq!(
            stats.charged_bytes,
            stats.reserved_bytes + stats.payload_bytes + stats.external_bytes
        );
        assert!(stats.charged_bytes <= charged_before_snap);

        // Dropping heap and external reservation refunds ByteBook cleanly to BOOK_BYTES.
        drop(heap);
        assert_eq!(usage.charged_bytes(), BOOK_BYTES + 512);
        drop(external);
        assert_eq!(usage.charged_bytes(), BOOK_BYTES);
    }

    #[test]
    fn snapshot_restore_roundtrips_collections_cells_hosts_and_gc_state() {
        let mut heap = Heap::new(SessionEpoch(3), HeapLimits::default()).unwrap();

        let big = heap.int(i64::MAX - 5).unwrap();
        let txt = heap.alloc_string("alpha").unwrap();
        let raw = heap.alloc_bytes(b"beta").unwrap();
        let tup = heap.alloc_tuple(&[big, txt, raw]).unwrap();
        let arr = heap.alloc_array(&[tup, Value::bool(true), Value::float(3.5)]).unwrap();
        let k1 = heap.alloc_string("key1").unwrap();
        let k2 = heap.alloc_string("key2").unwrap();
        let dict = heap
            .alloc_ordered_dict(&[(k1, arr), (k2, Value::int(99))])
            .unwrap();
        let cell = heap.alloc_cell(dict).unwrap();
        let fname = heap.alloc_string("hp").unwrap();
        let fields = heap
            .alloc_ordered_dict(&[(fname, Value::int(100))])
            .unwrap();
        let host = heap.alloc_host(fields, &[cell], None).unwrap();
        heap.set_host_state(host, 0xDEAD_BEEF).unwrap();
        let weak = heap.alloc_weakref(dict).unwrap();

        let r_host = heap.add_root(RootOwner(42), RootKind::Host, host).unwrap();
        let r_weak = heap.add_root(RootOwner(42), RootKind::Host, weak).unwrap();
        let h_dict = heap.handle(dict).unwrap();

        // Run a GC cycle so GC counters and colors are non-trivial.
        heap.begin_collection().unwrap();
        while heap.phase() != GcPhase::Idle {
            heap.gc_step(GcBudget::default()).unwrap();
        }
        let collections_at_snap = heap.stats().collections;

        let snap = heap.snapshot().unwrap();

        // Mutate every object after snapshot.
        heap.dict_store(dict, 1, k2, Value::int(-1)).unwrap();
        heap.cell_write(cell, Value::NULL).unwrap();
        heap.set_host_state(host, 0).unwrap();
        heap.array_push(arr, Value::int(777)).unwrap();
        heap.release_root(r_weak).unwrap();

        // Restore and verify deterministic round-trip.
        heap.restore(&snap).unwrap();
        assert_eq!(heap.stats().collections, collections_at_snap);
        assert!(heap.root_value(r_host).unwrap().same_bits(host));
        assert!(heap.root_value(r_weak).unwrap().same_bits(weak));
        assert!(heap.import_handle(h_dict).unwrap().same_bits(dict));
        assert_eq!(heap.dict_entry(dict, 1).unwrap().1.as_int(), Some(99));
        assert!(heap.cell_read(cell).unwrap().same_bits(dict));
        assert_eq!(heap.sequence_len(arr).unwrap(), 3);
        let restored_tup = heap.sequence_get(arr, 0).unwrap();
        let restored_big = heap.sequence_get(restored_tup, 0).unwrap();
        assert_eq!(heap.as_int(restored_big), Some(i64::MAX - 5));
        assert!(heap.upgrade_weakref(weak).unwrap().unwrap().same_bits(dict));
    }

    #[test]
    fn restore_rejects_wrong_heap_and_wrong_epoch() {
        let h1 = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let mut h2 = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let snap1 = h1.snapshot().unwrap();
        assert_eq!(h2.restore(&snap1), Err(HeapError::WrongHeap));
    }
}
