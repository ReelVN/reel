use reel_ui::stage::{NodeId, NodeVirtualList, VirtualRowMeasurement};
use std::{collections::BTreeMap, sync::Arc};

/// Rebuilt from feedback and restored VM state; node identities need no GC roots.
#[derive(Default)]
pub(in crate::aside) struct ScrollOwners {
    owners: BTreeMap<NodeId, Arc<[NodeId]>>,
    lists: BTreeMap<NodeId, NodeId>,
    layout: BTreeMap<NodeId, ScrollLayout>,
}

struct ScrollLayout {
    geometry: ScrollGeometry,
    measured: Option<MeasuredWindow>,
}

struct MeasuredWindow {
    revision: u64,
    epoch: i64,
    rows: Arc<[VirtualRowMeasurement]>,
    retained: Arc<[NodeId]>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::aside) struct ScrollGeometry {
    pub(in crate::aside) owner: NodeId,
    pub(in crate::aside) scale: f64,
    pub(in crate::aside) limit: f64,
}
impl ScrollOwners {
    pub(in crate::aside) fn is_empty(&self) -> bool {
        self.owners.is_empty() && self.lists.is_empty() && self.layout.is_empty()
    }

    pub(in crate::aside) fn bind(&mut self, list: NodeId, owner: NodeId) {
        if self.lists.get(&list) == Some(&owner) {
            return;
        }
        self.remove_list(list);
        self.lists.insert(list, owner);
        let mut lists = self
            .owners
            .get(&owner)
            .map_or_else(Vec::new, |ids| ids.to_vec());
        let index = lists.binary_search(&list).unwrap_err();
        lists.insert(index, list);
        self.owners.insert(owner, lists.into());
    }
    pub(in crate::aside) fn get(&self, owner: NodeId) -> Option<Arc<[NodeId]>> {
        self.owners.get(&owner).cloned()
    }
    pub(in crate::aside) fn geometry(&self, list: NodeId) -> Option<ScrollGeometry> {
        self.layout.get(&list).map(|layout| layout.geometry)
    }
    pub(in crate::aside) fn feedback(&mut self, list: NodeId, geometry: ScrollGeometry) {
        self.bind(list, geometry.owner);
        self.layout
            .entry(list)
            .and_modify(|layout| layout.geometry = geometry)
            .or_insert(ScrollLayout {
                geometry,
                measured: None,
            });
    }
    pub(super) fn measurements_applied(&self, event: &NodeVirtualList, epoch: i64) -> bool {
        self.layout
            .get(&event.node)
            .and_then(|layout| layout.measured.as_ref())
            .is_some_and(|window| {
                window.revision == event.revision
                    && window.epoch == epoch
                    && Arc::ptr_eq(&window.rows, &event.measurements)
                    && Arc::ptr_eq(&window.retained, &event.retained)
            })
    }
    pub(super) fn remember_measurements(&mut self, event: &NodeVirtualList, epoch: i64) {
        self.layout.get_mut(&event.node).unwrap().measured = Some(MeasuredWindow {
            revision: event.revision,
            epoch,
            rows: event.measurements.clone(),
            retained: event.retained.clone(),
        });
    }
    fn remove_list(&mut self, list: NodeId) {
        self.layout.remove(&list);
        let Some(owner) = self.lists.remove(&list) else {
            return;
        };
        let Some(ids) = self.owners.get(&owner) else {
            return;
        };
        if ids.len() == 1 {
            self.owners.remove(&owner);
        } else {
            let mut ids = ids.to_vec();
            ids.remove(ids.binary_search(&list).unwrap());
            self.owners.insert(owner, ids.into());
        }
    }
    pub(in crate::aside) fn retire(&mut self, node: NodeId) {
        self.remove_list(node);
        if let Some(lists) = self.owners.remove(&node) {
            for list in lists.iter() {
                self.lists.remove(list);
                self.layout.remove(list);
            }
        }
    }
}
