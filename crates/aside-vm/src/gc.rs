use crate::{Heap, HeapError, Value};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Default)]
pub enum GcPhase {
    #[default]
    Idle,
    Mark,
    Weak,
    Sweep,
}

/// Independent work limits. Payloads are released whole, including their backing
/// storage. A pending allocation larger than the byte limit stays charged.
#[derive(Clone, Copy, Debug)]
pub struct GcBudget {
    /// Root scan operations, including empty VM buffers.
    pub roots: u32,
    pub edges: u32,
    pub weak: u32,
    pub objects: u32,
    pub bytes: u64,
    /// Total work, including one unit per released object.
    pub units: u32,
}
impl Default for GcBudget {
    fn default() -> Self {
        Self {
            roots: 256,
            edges: 256,
            weak: 256,
            objects: 256,
            bytes: 16_384,
            units: 256,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct GcProgress {
    pub phase: GcPhase,
    pub roots: u32,
    pub single_root_slots: u32,
    /// Values inspected in module storage and live tasks.
    pub vm_values: u32,
    pub edges: u32,
    pub weak: u32,
    pub objects: u32,
    pub bytes: u64,
    pub units: u32,
    pub invalidated_objects: u32,
    pub released_objects: u32,
    pub blocked: bool,
    pub cycle_complete: bool,
}

/// Categories of charged GC work in collection order.

#[derive(Default)]
pub(crate) struct Collector {
    pub phase: GcPhase,
    pub cycle: u64,
    pub units: u64,
    pub allocated_objects: u64,
    pub allocated_bytes: u64,
    live_objects: u32,
    live_payload: u64,
    requested: bool,
    pub root_cursor: usize,
    captures: usize,
    stack_part: usize,
    stack_index: usize,
    stack_offset: usize,
    rescanning_stacks: bool,
    weak_remaining: usize,
    cutoff_len: usize,
    sweep_remaining: usize,
    // Only the front of the gray queue can be partially scanned.
    pub scan: u32,
    extra: u8,
}
impl Collector {
    pub(crate) fn reset_scan(&mut self) {
        self.scan = 0;
        self.extra = 0;
    }

    pub fn cutoff(&self) -> bool {
        matches!(self.phase, GcPhase::Weak | GcPhase::Sweep)
    }
}

impl Heap {
    pub(crate) fn scan_offset(&self, key: crate::slots::ObjRef) -> u32 {
        if self.gray.front() == Some(&key) {
            self.gc.scan
        } else {
            0
        }
    }

    /// Revision of object liveness from garbage collection. Advances where
    /// unmarked handles first become invalid, before their storage is swept.
    /// Pair with the heap identity and epoch when caching handle checks.
    pub fn collection_liveness_revision(&self) -> u64 {
        // A cycle's number is reserved at start, while all handles still
        // follow the preceding cycle's liveness until marking completes.
        self.gc.cycle - u64::from(self.gc.phase == GcPhase::Mark)
    }

    /// Whether allocation since the last cycle warrants another incremental cycle.
    /// This is a host scheduling hint; explicit collection always starts immediately.
    pub fn collection_due(&self) -> bool {
        let available_objects = self
            .limits
            .max_objects
            .saturating_sub((self.objects.occupied() + self.objects.retired()) as u32);
        let available_bytes = self.usage.remaining_bytes();
        // Allow one live set of growth while room is plentiful. Retain half
        // the remaining slots and bytes for progress under memory pressure.
        let object_threshold = u64::from(self.gc.live_objects.max(256))
            .min(u64::from(available_objects / 2))
            .min(available_bytes / (2 * std::mem::size_of::<crate::heap::Object>() as u64))
            .max(1);
        let byte_threshold = self.gc.live_payload
            .max(64 * 1024)
            .min(available_bytes / 2)
            .max(1);
        self.gc.phase == GcPhase::Idle
            && (self.gc.requested
                || self.gc.allocated_objects >= object_threshold
                || self.gc.allocated_bytes >= byte_threshold)
    }

    /// Request a cycle at the next host safe point, including after a running cycle.
    pub fn request_collection(&mut self) {
        self.gc.requested = true;
    }

    pub fn begin_collection(&mut self) -> Result<(), HeapError> {
        if self.gc.phase != GcPhase::Idle {
            return Err(HeapError::CollectionInProgress);
        }
        self.gc.cycle = self
            .gc
            .cycle
            .checked_add(1)
            .ok_or(HeapError::CycleExhausted)?;
        // The reusable proposal never owns live roots between calls.
        if let Some(batch) = self.reusable_batch.take() {
            self.freed(batch.capacity_bytes());
        }
        self.gc.allocated_objects = 0;
        self.gc.allocated_bytes = 0;
        self.gc.requested = false;
        self.gc.root_cursor = 0;
        self.gc.captures = self.captures.len();
        self.gc.stack_part = 0;
        self.gc.stack_index = 0;
        self.gc.stack_offset = 0;
        self.gc.rescanning_stacks = false;
        self.gc.phase = GcPhase::Mark;
        Ok(())
    }

    #[inline]
    pub(crate) fn gc_marking(&self) -> bool {
        self.gc.phase == GcPhase::Mark
    }

    #[inline]
    pub(crate) fn shade_value(&mut self, value: crate::Value) {
        if value.reference().is_some() {
            self.shade(value);
        }
    }

    /// Default budget for the next step, large enough to release the first
    /// pending payload. Call this at each safe point when collecting to completion.
    pub fn gc_budget(&self) -> GcBudget {
        let mut budget = GcBudget::default();
        if let Some(&key) = self.release.front() {
            budget.bytes = budget
                .bytes
                .max(self.objects.get(key).unwrap().owned_bytes(&self.changes));
        }
        budget
    }

    /// Run at a single-threaded safe point without calling script or native code.
    /// If the byte limit blocks release, retry with [Self::gc_budget] or a larger limit.
    pub fn gc_step(&mut self, budget: GcBudget) -> Result<GcProgress, HeapError> {
        if self.vm_owned {
            return Err(HeapError::MissingVmRoots);
        }
        self.gc_step_impl(budget, false, 0, |_, _| None)
    }

    pub(crate) fn gc_step_impl<'a>(
        &mut self,
        budget: GcBudget,
        mark_only: bool,
        groups: usize,
        roots: impl Fn(usize, usize) -> Option<&'a [Value]>,
    ) -> Result<GcProgress, HeapError> {
        let mut p = GcProgress::default();
        while p.units < budget.units {
            match self.gc.phase {
                GcPhase::Idle => break,
                GcPhase::Mark => {
                    if self.gc.root_cursor < self.root_scan_len {
                        if p.roots == budget.roots {
                            p.blocked = true;
                            break;
                        }
                        self.scan_root(self.gc.root_cursor);
                        self.gc.root_cursor += 1;
                        p.roots += 1;
                        p.single_root_slots += 1;
                        p.units += 1;
                    } else if self.gc.captures > 0 && !self.captures.is_empty() {
                        if p.roots == budget.roots {
                            p.blocked = true;
                            break;
                        }
                        // Scan from the end. Removing an evaluation can only move
                        // unvisited entries toward the remaining prefix.
                        self.gc.captures = self.gc.captures.min(self.captures.len()) - 1;
                        self.shade_value(self.captures[self.gc.captures].output);
                        p.roots += 1;
                        p.units += 1;
                    } else if self.gc.stack_index < groups {
                        let Some(stack) = roots(self.gc.stack_index, self.gc.stack_part) else {
                            self.gc.stack_index += 1;
                            self.gc.stack_part = 0;
                            self.gc.stack_offset = 0;
                            continue;
                        };
                        if p.roots == budget.roots {
                            p.blocked = true;
                            break;
                        }
                        let start = self.gc.stack_offset.min(stack.len());
                        let remaining = (budget.roots - p.roots).min(budget.units - p.units);
                        let end = start.saturating_add(remaining as usize).min(stack.len());
                        for &value in &stack[start..end] {
                            self.shade_value(value);
                        }
                        if end == stack.len() {
                            self.gc.stack_part += 1;
                            self.gc.stack_offset = 0;
                        } else {
                            self.gc.stack_offset = end;
                        }
                        let scanned = (end - start) as u32;
                        p.vm_values += scanned;
                        p.roots += scanned.max(1);
                        p.units += scanned.max(1);
                    } else if let Some(&key) = self.gray.front() {
                        // Empty-object completion is also a charged work unit.
                        if p.edges == budget.edges {
                            p.blocked = true;
                            break;
                        }
                        let obj = self
                            .objects
                            .get_mut(key)
                            .expect("gray entry owns a live slot");
                        let extras = obj.extras(&self.changes);
                        let shape = match &obj.payload {
                            crate::payload::Payload::Instance { shape, .. } => shape.class(),
                            _ => crate::Value::NULL,
                        };
                        let extra_edges = [
                            extras.model_metadata,
                            extras.reactive_subscribers,
                            shape,
                            extras.initializers,
                        ];
                        let next = (self.gc.extra as usize..extra_edges.len())
                            .find(|&i| !extra_edges[i].same_bits(crate::Value::NULL));
                        if let Some(index) = next {
                            self.gc.extra = index as u8 + 1;
                            self.shade(extra_edges[index]);
                            p.edges += 1;
                        } else if let Some(values) = obj.payload.edge_segment(self.gc.scan) {
                            let remaining = (budget.edges - p.edges).min(budget.units - p.units);
                            let values = &values[..values.len().min(remaining as usize)];
                            // Copy a bounded group of references before releasing the
                            // object borrow. Each value still spends one edge unit.
                            let mut children = [crate::Value::NULL; 8];
                            let mut count = 0;
                            let mut scanned = 0;
                            for &value in values {
                                scanned += 1;
                                if value.reference().is_some() {
                                    children[count] = value;
                                    count += 1;
                                    if count == children.len() {
                                        break;
                                    }
                                }
                            }
                            self.gc.scan += scanned;
                            for &child in &children[..count] {
                                self.shade(child);
                            }
                            p.edges += scanned;
                            p.units += scanned;
                            continue;
                        } else if let Some(value) = obj.payload.edge(self.gc.scan) {
                            self.gc.scan += 1;
                            self.shade(value);
                            p.edges += 1;
                        } else {
                            obj.set_queued(false);
                            self.gc.reset_scan();
                            self.gray.pop_front();
                        }
                        p.units += 1;
                    } else if !self.gc.rescanning_stacks {
                        // Group zero holds immutable module roots. Task slots stay
                        // ordered even when a script switches, exits or starts.
                        self.gc.rescanning_stacks = true;
                        self.gc.stack_index = 1;
                        self.gc.stack_part = 0;
                        self.gc.stack_offset = 0;
                    } else {
                        if mark_only {
                            break;
                        }
                        // This safe point is the single weak-liveness cutoff.
                        self.gc.cutoff_len = self.allocations.len();
                        self.gc.weak_remaining = self.weak_refs.len();
                        self.gc.sweep_remaining = self.gc.cutoff_len;
                        self.gc.phase = GcPhase::Weak;
                        self.changes.invalidate();
                    }
                }
                GcPhase::Weak => {
                    if self.gc.weak_remaining == 0 {
                        self.gc.phase = GcPhase::Sweep;
                        continue;
                    }
                    if p.weak == budget.weak {
                        p.blocked = true;
                        break;
                    }
                    // This queue contains only weak objects. Its fixed prefix is
                    // consumed once; new entries and surviving targets append.
                    let key = self.weak_refs.pop_front().expect("weak queue cutoff");
                    let obj = self
                        .objects
                        .get(key)
                        .expect("allocation record corresponds to slot");
                    let live = obj.marked(self.gc.cycle);
                    let target = obj.extras(&self.changes).weak;
                    if target.is_some_and(|h| !self.weak_confirmed(h)) {
                        self.objects
                            .get_mut(key)
                            .unwrap()
                            .extras_mut(&mut self.changes)
                            .weak = None;
                        self.changes.invalidate();
                    } else if live && target.is_some() {
                        self.weak_refs.push_back(key);
                    }
                    self.gc.weak_remaining -= 1;
                    p.weak += 1;
                    p.units += 1;
                }
                GcPhase::Sweep => {
                    // Cleanup may progress independently of this call's sweep quota.
                    if self.release_step(&budget, &mut p) {
                        continue;
                    }
                    if self.gc.sweep_remaining != 0 {
                        if p.objects == budget.objects {
                            p.blocked = true;
                            break;
                        }
                        let key = self
                            .allocations
                            .pop_front()
                            .expect("remaining allocation record");
                        let obj = self
                            .objects
                            .get_mut(key)
                            .expect("allocation record corresponds to slot");
                        if obj.marked(self.gc.cycle) {
                            self.allocations.push_back(key);
                        } else {
                            // Reject lookups immediately; payload remains fully charged.
                            obj.set_dying(true);
                            self.changes.invalidate();
                            self.pending_bytes += obj.owned_bytes(&self.changes);
                            self.peak_pending_bytes =
                                self.peak_pending_bytes.max(self.pending_bytes);
                            self.release.push_back(key);
                            p.invalidated_objects += 1;
                        }
                        self.gc.sweep_remaining -= 1;
                        p.objects += 1;
                        p.units += 1;
                    } else if self.release.is_empty() {
                        self.gc.live_objects = self.objects.occupied() as u32;
                        self.gc.live_payload = self.stats().payload_bytes;
                        self.gc.phase = GcPhase::Idle;
                        p.cycle_complete = true;
                    } else {
                        p.blocked = true;
                        break;
                    }
                }
            }
        }
        p.phase = self.gc.phase;
        self.gc.units = self.gc.units.saturating_add(u64::from(p.units));
        Ok(p)
    }

    #[inline]
    pub(crate) fn has_final_mark_work(&self, task_count: usize) -> bool {
        self.gc_marking()
            && self.gc.rescanning_stacks
            && (self.gc.stack_index <= task_count || !self.gray.is_empty())
    }

    fn release_step(&mut self, budget: &GcBudget, p: &mut GcProgress) -> bool {
        let Some(&key) = self.release.front() else {
            return false;
        };
        let obj = self
            .objects
            .get_mut(key)
            .expect("release record owns a dying slot");
        let bytes = obj.owned_bytes(&self.changes);
        if bytes > budget.bytes - p.bytes {
            return false;
        }
        if bytes != 0 {
            self.pending_bytes -= bytes;
            self.freed(bytes);
            p.bytes += bytes;
        }
        self.remove_object(key);
        self.release.pop_front();
        p.released_objects += 1;
        p.units += 1;
        true
    }
}
