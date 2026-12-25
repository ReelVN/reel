//! Reverse dependencies from weak VM handles to mounted node properties.
use super::super::*;
use super::Update;
use hashbrown::HashMap;
use smallvec::SmallVec;

pub(super) const KIND: u128 = 1 << 127;
pub(super) const FULL: u128 = KIND | NodeProperty::ALL;

#[derive(Clone, Copy)]
enum Source {
    Node(usize),
    Shared(u128),
    Override(u32, u128),
}

impl Source {
    fn mask(self, field: Option<u32>) -> u128 {
        match self {
            Self::Node(prefix) => match field.map(|f| (f as usize).checked_sub(prefix)) {
                None => FULL,
                Some(None) => KIND,
                Some(Some(index)) if index < NodeProperty::PROPERTIES.len() => 1 << index,
                Some(Some(_)) => NodeProperty::INTERACTION,
            },
            Self::Shared(mask) => mask,
            Self::Override(slot, mask) => {
                if field.is_none_or(|f| f == slot) {
                    mask
                } else {
                    0
                }
            }
        }
    }
}

#[derive(Default)]
pub(in crate::aside::stage) struct Index {
    topology: u64,
    dependencies: HashMap<RootHandle, SmallVec<[(NodeId, Source); 1]>>,
    virtuals: Vec<NodeId>,
    pub(super) pending: Vec<(NodeId, u128)>,
    pub(super) updates: Vec<Update>,
    pub invalid: bool,
}

impl Index {
    pub(super) fn mark_local(&mut self, stage: &Stage, id: NodeId) {
        let mut parent = Some(id);
        while let Some(current) = parent {
            if Some(current) == stage.root() {
                self.pending.push((id, KIND));
                return;
            }
            parent = stage.node(current).and_then(|n| n.parent);
        }
    }

    pub fn collect(&mut self, heap: &Heap, stage: &Stage) -> bool {
        if self.invalid || self.topology != stage.topology_revision() {
            return false;
        }
        for (handle, field) in heap.watched_changes() {
            if let Some(dependents) = self.dependencies.get(&handle) {
                for &(id, source) in dependents {
                    let mask = source.mask(field);
                    if mask != 0 {
                        self.pending.push((id, mask));
                    }
                }
            }
        }
        if !self.pending.is_empty() {
            self.pending
                .extend(self.virtuals.iter().map(|&id| (id, KIND)));
            self.pending.sort_unstable_by_key(|(id, _)| *id);
            self.pending.dedup_by(|later, first| {
                if first.0 != later.0 {
                    return false;
                }
                first.1 |= later.1;
                true
            });
        }
        true
    }

    pub fn is_current(&self, heap: &Heap, stage: &Stage) -> Option<bool> {
        if self.invalid || self.topology != stage.topology_revision() {
            return None;
        }
        Some(
            self.pending.is_empty()
                && !heap
                    .watched_changes()
                    .any(|(handle, _)| self.dependencies.contains_key(&handle)),
        )
    }

    fn watch(
        &mut self,
        heap: &mut Heap,
        value: Value,
        id: NodeId,
        source: Source,
    ) -> Result<(), AdapterError> {
        self.dependencies
            .entry(heap.watch_object(value)?)
            .or_default()
            .push((id, source));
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
            self.pending.push((root, FULL));
        }
        while let Some((id, _)) = self.pending.pop() {
            let node = scene.node(id).unwrap();
            self.pending
                .extend(node.children.iter().map(|&child| (child, FULL)));
            if matches!(node.kind, NodeKind::VirtualList(_)) {
                self.virtuals.push(id);
            }
            let binding = &handles[&id];
            let host = heap.import_handle(binding.handle)?;
            let fields = heap.host_fields(host)?;
            self.dependencies
                .entry(heap.handle(fields)?)
                .or_default()
                .push((id, Source::Node(binding.shape.prefix())));
            if let Some(pose) = warp::pose(binding.warp_source.as_deref()) {
                self.watch(heap, heap.import_handle(pose)?, id, Source::Shared(KIND))?;
            }
            let control = if binding.shape == shape::Shape::ScrollBar {
                Some(scrollbar::target(heap, fields)?)
            } else if let Some(handle) = binding.source.skin() {
                Some(image_skin::control(heap, heap.import_handle(handle)?)?)
            } else {
                None
            };
            if let Some(control) = control
                && let Ok(fields) = heap.host_fields(control)
            {
                self.watch(heap, control, id, Source::Shared(KIND))?;
                self.watch(heap, fields, id, Source::Shared(KIND))?;
            }
            for (handle, property) in binding
                .properties
                .effect_handles()
                .into_iter()
                .zip([NodeProperty::Effect, NodeProperty::Mask])
            {
                if let Some(handle) = handle {
                    let value = heap.import_handle(handle)?;
                    self.watch(
                        heap,
                        heap.host_fields(value)?,
                        id,
                        Source::Shared(property.bit()),
                    )?;
                }
            }
            if binding.overrides {
                overrides::visit_dependencies(heap, host, |heap, fields, source, property| {
                    self.watch(heap, fields, id, Source::Override(source, 1 << property))
                })?;
            }
        }
        self.topology = scene.topology_revision();
        self.invalid = false;
        Ok(())
    }
}
