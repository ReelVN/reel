//! Weak dependencies and reusable work queues for the mounted stage.
use super::super::*;
use super::Update;
use aside_vm::{ChangeCursor, HeapReservation};

pub(in crate::aside::stage) struct Index {
    cursor: Option<ChangeCursor>,
    topology: u64,
    dependencies: Vec<(u64, NodeId)>,
    changed: Vec<usize>,
    changed_charge: HeapReservation,
    pub(super) pending: Vec<NodeId>,
    pub(super) updates: Vec<Update>,
    update_charge: HeapReservation,
    virtuals: Vec<NodeId>,
    dependency_charge: HeapReservation,
    pending_charge: HeapReservation,
    virtual_charge: HeapReservation,
    pub invalid: bool,
}
impl Index {
    pub fn new(heap: &Heap) -> Result<Self, AdapterError> {
        Ok(Self {
            cursor: None,
            topology: 0,
            dependencies: Vec::new(),
            changed: Vec::new(),
            changed_charge: heap.budget_usage().reserve(0)?,
            pending: Vec::new(),
            updates: Vec::new(),
            update_charge: heap.budget_usage().reserve(0)?,
            virtuals: Vec::new(),
            dependency_charge: heap.budget_usage().reserve(0)?,
            pending_charge: heap.budget_usage().reserve(0)?,
            virtual_charge: heap.budget_usage().reserve(0)?,
            invalid: true,
        })
    }
    pub(super) fn push_node(&mut self, heap: &Heap, id: NodeId) -> Result<(), AdapterError> {
        reserve(heap, &mut self.pending, &mut self.pending_charge)?;
        self.pending.push(id);
        Ok(())
    }

    pub(super) fn queue_update(
        &mut self,
        heap: &Heap,
        first: &mut Option<Update>,
        update: Update,
    ) -> Result<(), AdapterError> {
        if first.is_none() {
            *first = Some(update);
        } else {
            reserve(heap, &mut self.updates, &mut self.update_charge)?;
            self.updates.push(update);
        }
        Ok(())
    }

    /// A completed rebuild has already admitted one pending slot for every
    /// mounted node. Local editor state can change without a watched VM write.
    pub(super) fn mark_local(&mut self, stage: &Stage, id: NodeId) {
        if self.invalid || self.topology != stage.topology_revision() {
            self.invalid = true;
            return;
        }
        let Err(at) = self.pending.binary_search(&id) else {
            return;
        };
        let mut ancestor = Some(id);
        while let Some(current) = ancestor {
            let Some(node) = stage.node(current) else {
                break;
            };
            if stage.root() == Some(current) {
                if self.pending.len() == self.pending.capacity() {
                    break;
                }
                self.pending.insert(at, id);
                return;
            }
            ancestor = node.parent;
        }
        // Detached subtrees are decoded before mounting and have no index entries.
        self.invalid = true;
    }

    /// Return false when topology, session or bounded history requires a rebuild.
    pub fn collect(&mut self, heap: &Heap, stage: &Stage) -> Result<bool, AdapterError> {
        if self.invalid || self.topology != stage.topology_revision() {
            return Ok(false);
        }
        let Some(changes) = self.cursor.and_then(|cursor| heap.changes_since(cursor)) else {
            return Ok(false);
        };
        // The bounded write history can contain many writes to the same shared
        // effect or override. Visit each dependency range only once per batch.
        self.changed.clear();
        for handle in changes {
            if let Some(start) = self.dependency_start(handle.key) {
                reserve(heap, &mut self.changed, &mut self.changed_charge)?;
                self.changed.push(start);
            }
        }
        self.changed.sort_unstable();
        self.changed.dedup();
        for &start in &self.changed {
            let key = self.dependencies[start].0;
            let dependents = self.dependencies[start..]
                .iter()
                .take_while(|(source, _)| *source == key)
                .map(|&(_, id)| id);
            merge_pending(
                heap,
                &mut self.pending,
                &mut self.pending_charge,
                dependents,
            )?;
        }
        if !self.pending.is_empty() {
            merge_pending(
                heap,
                &mut self.pending,
                &mut self.pending_charge,
                self.virtuals.iter().copied(),
            )?;
        }
        Ok(true)
    }

    fn dependency_start(&self, key: u64) -> Option<usize> {
        let start = self
            .dependencies
            .partition_point(|(source, _)| *source < key);
        (self.dependencies.get(start)?.0 == key).then_some(start)
    }

    pub fn is_current(&self, heap: &Heap, stage: &Stage) -> Option<bool> {
        if self.invalid || self.topology != stage.topology_revision() {
            return None;
        }
        if !self.pending.is_empty() {
            return Some(false);
        }
        let mut changes = heap.changes_since(self.cursor?)?;
        Some(!changes.any(|handle| self.dependency_start(handle.key).is_some()))
    }
    pub fn accept(&mut self, heap: &Heap) {
        self.pending.clear();
        self.cursor = Some(heap.change_cursor());
    }

    fn watch(&mut self, heap: &mut Heap, source: Value, id: NodeId) -> Result<(), AdapterError> {
        let key = heap.watch_object(source)?.key;
        reserve(heap, &mut self.dependencies, &mut self.dependency_charge)?;
        self.dependencies.push((key, id));
        Ok(())
    }
    pub fn rebuild(
        &mut self,
        heap: &mut Heap,
        scene: &Stage,
        handles: &BTreeMap<NodeId, NodeBinding>,
    ) -> Result<(), AdapterError> {
        self.invalid = true;
        self.dependencies.clear();
        self.virtuals.clear();
        self.pending.clear();
        if let Some(root) = scene.root() {
            self.push_node(heap, root)?;
        }
        let mut next = 0;
        while next < self.pending.len() {
            let id = self.pending[next];
            next += 1;
            let node = scene.node(id).unwrap();
            for &child in &node.children {
                self.push_node(heap, child)?;
            }
            if matches!(node.kind, NodeKind::VirtualList(_)) {
                reserve(heap, &mut self.virtuals, &mut self.virtual_charge)?;
                self.virtuals.push(id);
            }
            let binding = &handles[&id];
            let host = heap.import_handle(binding.handle)?;
            let fields = heap.host_fields(host)?;
            self.watch(heap, fields, id)?;
            if let Some(pose) = warp::pose(binding.warp_source.as_deref()) {
                self.watch(heap, heap.import_handle(pose)?, id)?;
            }
            if binding.shape == shape::Shape::ScrollBar {
                let target = scrollbar::target(heap, fields)?;
                if let Ok(fields) = heap.host_fields(target) {
                    self.watch(heap, target, id)?;
                    self.watch(heap, fields, id)?;
                }
            }
            if let Some(handle) = binding.source.skin() {
                let target = image_skin::control(heap, heap.import_handle(handle)?)?;
                if let Ok(fields) = heap.host_fields(target) {
                    self.watch(heap, target, id)?;
                    self.watch(heap, fields, id)?;
                }
            }
            for handle in binding.properties.effect_handles().into_iter().flatten() {
                let value = heap.import_handle(handle)?;
                self.watch(heap, heap.host_fields(value)?, id)?;
            }
            if binding.overrides.is_some() {
                overrides::visit_dependencies(heap, host, |heap, fields| {
                    self.watch(heap, fields, id)
                })?;
            }
        }
        self.dependencies.sort_unstable();
        self.dependencies.dedup();
        self.virtuals.sort_unstable();
        self.changed.clear();
        if !self.dependencies.is_empty() {
            // Admit the first change batch with the mounted projection, before input.
            reserve(heap, &mut self.changed, &mut self.changed_charge)?;
        }
        // A large scene must not pin its entire update buffer after replacement.
        if self.updates.capacity() / 2 >= self.pending.len() && self.updates.capacity() != 0 {
            self.updates = Vec::new();
            self.update_charge.resize(0)?;
        }
        self.topology = scene.topology_revision();
        self.accept(heap);
        self.invalid = false;
        Ok(())
    }
}

// Each input range is sorted and unique. Shared sources often update the same
// nodes in order. Skip matching runs and only reserve storage for new nodes.
fn merge_pending(
    heap: &Heap,
    pending: &mut Vec<NodeId>,
    charge: &mut HeapReservation,
    nodes: impl Iterator<Item = NodeId>,
) -> Result<(), AdapterError> {
    let mut at = 0;
    for id in nodes {
        if pending.get(at).is_some_and(|&current| current < id) {
            at += pending[at..].partition_point(|&current| current < id);
        }
        if pending.get(at) != Some(&id) {
            reserve(heap, pending, charge)?;
            pending.insert(at, id);
        }
        at += 1;
    }
    Ok(())
}

fn reserve<T>(
    heap: &Heap,
    values: &mut Vec<T>,
    charge: &mut HeapReservation,
) -> Result<(), AdapterError> {
    if values.len() < values.capacity() {
        return Ok(());
    }
    let capacity = values
        .len()
        .max(4)
        .checked_mul(2)
        .ok_or(AdapterError::Allocation)?;
    let mut next_charge = heap
        .budget_usage()
        .reserve((capacity * size_of::<T>()) as u64)?;
    let mut next = Vec::new();
    next.try_reserve_exact(capacity)
        .map_err(|_| AdapterError::Allocation)?;
    next_charge.resize((next.capacity() * size_of::<T>()) as u64)?;
    next.append(values);
    *values = next;
    *charge = next_charge;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partially_shared_ranges_insert_before_between_and_after_pending_nodes() {
        let heap = Heap::new(aside_vm::SessionEpoch(1), aside_vm::HeapLimits::default()).unwrap();
        let mut pending = Vec::new();
        let mut charge = heap.budget_usage().reserve(0).unwrap();
        for ids in [&[2, 4, 5, 8][..], &[1, 2, 3, 5, 7, 9], &[1, 6, 8]] {
            merge_pending(
                &heap,
                &mut pending,
                &mut charge,
                ids.iter().copied().map(NodeId),
            )
            .unwrap();
        }
        assert!(pending.into_iter().eq((1..=9).map(NodeId)));
    }

    #[test]
    fn overlapping_sources_keep_pending_storage_bounded_by_unique_nodes() {
        let limits = aside_vm::HeapLimits::default();
        let mut heap = Heap::new(aside_vm::SessionEpoch(1), limits).unwrap();
        let stage = Stage::default();
        let mut index = Index::new(&heap).unwrap();
        let mut sources = Vec::new();
        for _ in 0..256 {
            let source = heap.alloc_array(&[Value::int(0)]).unwrap();
            for node in 0..64 {
                index.watch(&mut heap, source, NodeId(node)).unwrap();
            }
            sources.push(source);
        }
        index.dependencies.sort_unstable();
        index.topology = stage.topology_revision();
        index.invalid = false;
        index.accept(&heap);
        // Warm both bounded buffers using repeated writes to one shared source.
        for write in 0..256 {
            heap.set_field(sources[0], 0, Value::int(write)).unwrap();
        }
        assert!(index.collect(&heap, &stage).unwrap());
        index.accept(&heap);
        let capacity = index.pending.capacity();
        let charge = heap.budget_usage().charged_bytes();
        let _remaining = heap
            .budget_usage()
            .reserve(limits.max_bytes - charge - 256)
            .unwrap();
        let charged = heap.budget_usage().charged_bytes();
        let started = std::time::Instant::now();
        for frame in 1..=100 {
            for &source in &sources {
                heap.set_field(source, 0, Value::int(frame)).unwrap();
            }
            assert!(index.collect(&heap, &stage).unwrap());
            assert_eq!(index.pending.len(), 64);
            assert_eq!(index.pending.capacity(), capacity);
            assert_eq!(heap.budget_usage().charged_bytes(), charged);
            index.accept(&heap);
        }
        println!(
            "overlapping_projection sources=256 nodes=64 batches=100 pending_capacity={capacity} extra_charged=0 elapsed_us={}",
            started.elapsed().as_micros()
        );
    }
}
