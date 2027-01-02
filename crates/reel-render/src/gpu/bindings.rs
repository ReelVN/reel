//! Sampled inputs are independent of a frame's uniform page. Resource owners
//! evict the combinations using their views before returning a budget charge.
use hashbrown::HashMap;
use lru::LruCache;
use smallvec::SmallVec;
use std::{
    hash::Hash,
    num::NonZeroUsize,
    sync::{Arc, Mutex},
};
use wgpu::{BindGroup, BindGroupLayout, Sampler, TextureView};

#[derive(Eq, PartialEq, Hash)]
enum Input {
    Texture(TextureView),
    Sampler(Sampler),
}

#[derive(Eq, PartialEq, Hash)]
pub(super) struct Textures {
    layout: BindGroupLayout,
    inputs: SmallVec<[(u32, Input); 20]>,
}

impl Textures {
    pub fn new(layout: &BindGroupLayout) -> Self {
        Self {
            layout: layout.clone(),
            inputs: SmallVec::new(),
        }
    }

    pub fn texture(&mut self, binding: u32, view: &TextureView) -> &mut Self {
        self.inputs.push((binding, Input::Texture(view.clone())));
        self
    }

    pub fn sampler(&mut self, binding: u32, sampler: &Sampler) -> &mut Self {
        self.inputs.push((binding, Input::Sampler(sampler.clone())));
        self
    }

    pub fn bind(self, gpu: &super::Gpu) -> BindGroup {
        gpu.bindings.get(&gpu.device, self)
    }
}

trait BindKey<L, V> {
    fn layout(&self) -> &L;
    fn unique_views(&self) -> SmallVec<[&V; 20]>;
}

impl BindKey<BindGroupLayout, TextureView> for Textures {
    fn layout(&self) -> &BindGroupLayout {
        &self.layout
    }

    fn unique_views(&self) -> SmallVec<[&TextureView; 20]> {
        let mut views = SmallVec::<[&TextureView; 20]>::new();
        for (_, input) in &self.inputs {
            if let Input::Texture(view) = input
                && !views.contains(&view)
            {
                views.push(view);
            }
        }
        views
    }
}

struct IndexedLru<L, V, K, G> {
    lru: LruCache<Arc<K>, G>,
    by_view: HashMap<V, SmallVec<[Arc<K>; 4]>>,
    by_layout: HashMap<L, SmallVec<[Arc<K>; 4]>>,
}

impl<L, V, K, G> IndexedLru<L, V, K, G>
where
    L: Eq + Hash + Clone,
    V: Eq + Hash + Clone,
    K: Eq + Hash + BindKey<L, V>,
    G: Clone,
{
    fn new(capacity: NonZeroUsize) -> Self {
        Self {
            lru: LruCache::new(capacity),
            by_view: HashMap::new(),
            by_layout: HashMap::new(),
        }
    }

    fn get(&mut self, key: &K) -> Option<G> {
        self.lru.get(key).cloned()
    }

    fn insert(&mut self, key: K, value: G) {
        let key = Arc::new(key);
        if let Some((evicted, _)) = self.lru.push(key.clone(), value) {
            self.unlink_key(&evicted);
        }
        self.index_key(&key);
    }

    fn clear(&mut self) {
        self.lru.clear();
        self.by_view.clear();
        self.by_layout.clear();
    }

    fn retire_layout(&mut self, layout: &L) {
        let Some(keys) = self.by_layout.remove(layout) else {
            return;
        };
        for key in keys {
            if self.lru.pop(&key).is_some() {
                self.unlink_key(&key);
            }
        }
    }

    fn retire_view(&mut self, view: &V) {
        let Some(keys) = self.by_view.remove(view) else {
            return;
        };
        for key in keys {
            if self.lru.pop(&key).is_some() {
                self.unlink_key(&key);
            }
        }
    }

    fn index_key(&mut self, key: &Arc<K>) {
        self.by_layout
            .entry(key.layout().clone())
            .or_default()
            .push(key.clone());
        for view in key.unique_views() {
            self.by_view
                .entry(view.clone())
                .or_default()
                .push(key.clone());
        }
    }

    fn unlink_key(&mut self, key: &Arc<K>) {
        if let Some(bucket) = self.by_layout.get_mut(key.layout()) {
            bucket.retain(|entry| !Arc::ptr_eq(entry, key));
            if bucket.is_empty() {
                self.by_layout.remove(key.layout());
            }
        }
        for view in key.unique_views() {
            if let Some(bucket) = self.by_view.get_mut(view) {
                bucket.retain(|entry| !Arc::ptr_eq(entry, key));
                if bucket.is_empty() {
                    self.by_view.remove(view);
                }
            }
        }
    }
}

#[derive(Clone)]
pub(super) struct Bindings(Arc<Mutex<IndexedLru<BindGroupLayout, TextureView, Textures, BindGroup>>>);

impl Default for Bindings {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(IndexedLru::new(
            NonZeroUsize::new(2048).unwrap(),
        ))))
    }
}
impl Bindings {
    pub fn get(&self, device: &wgpu::Device, key: Textures) -> BindGroup {
        let mut cache = self.0.lock().unwrap();
        if let Some(group) = cache.get(&key) {
            return group;
        }
        let group = {
            let entries: SmallVec<[_; 20]> = key
                .inputs
                .iter()
                .map(|(binding, input)| wgpu::BindGroupEntry {
                    binding: *binding,
                    resource: match input {
                        Input::Texture(view) => wgpu::BindingResource::TextureView(view),
                        Input::Sampler(sampler) => wgpu::BindingResource::Sampler(sampler),
                    },
                })
                .collect();
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Reel sampled textures"),
                layout: &key.layout,
                entries: &entries,
            })
        };
        cache.insert(key, group.clone());
        group
    }

    pub fn clear(&self) {
        self.0.lock().unwrap().clear();
    }

    pub fn retire_layout(&self, layout: &BindGroupLayout) {
        self.0.lock().unwrap().retire_layout(layout);
    }

    pub fn retire(&self, view: &TextureView) {
        self.0.lock().unwrap().retire_view(view);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug, Eq, PartialEq, Hash)]
    struct TestKey {
        layout: u32,
        views: SmallVec<[u32; 20]>,
    }

    impl BindKey<u32, u32> for TestKey {
        fn layout(&self) -> &u32 {
            &self.layout
        }

        fn unique_views(&self) -> SmallVec<[&u32; 20]> {
            let mut out = SmallVec::<[&u32; 20]>::new();
            for view in &self.views {
                if !out.iter().any(|existing| *existing == view) {
                    out.push(view);
                }
            }
            out
        }
    }

    #[test]
    fn duplicate_views_and_multi_view_retirement_clean_all_indices() {
        let mut cache = IndexedLru::<u32, u32, TestKey, u32>::new(NonZeroUsize::new(16).unwrap());
        let dup_key = TestKey {
            layout: 1,
            views: SmallVec::from_slice(&[10, 10, 20]),
        };
        let yuv_key = TestKey {
            layout: 2,
            views: SmallVec::from_slice(&[20, 30, 40]),
        };
        cache.insert(dup_key.clone(), 100);
        cache.insert(yuv_key.clone(), 200);

        // View 10 appears twice in dup_key but must only be indexed once.
        assert_eq!(cache.by_view[&10].len(), 1);
        assert_eq!(cache.by_view[&20].len(), 2);

        // Retiring view 20 removes both dup_key and yuv_key and unlinks views 10, 30, 40 and layouts 1, 2.
        cache.retire_view(&20);
        assert_eq!(cache.lru.len(), 0);
        assert!(cache.by_view.is_empty());
        assert!(cache.by_layout.is_empty());

        // Retiring absent view is a no-op.
        cache.retire_view(&999);
        assert_eq!(cache.lru.len(), 0);
    }

    #[test]
    fn lru_eviction_retire_layout_and_clear_keep_indices_consistent() {
        let mut cache = IndexedLru::<u32, u32, TestKey, u32>::new(NonZeroUsize::new(2).unwrap());
        let k1 = TestKey {
            layout: 1,
            views: SmallVec::from_slice(&[1, 2]),
        };
        let k2 = TestKey {
            layout: 2,
            views: SmallVec::from_slice(&[3, 4]),
        };
        let k3 = TestKey {
            layout: 2,
            views: SmallVec::from_slice(&[5, 6]),
        };
        cache.insert(k1.clone(), 1);
        cache.insert(k2.clone(), 2);
        // Touch k1 so k2 is LRU.
        assert_eq!(cache.get(&k1), Some(1));
        // Inserting k3 evicts k2 and removes its views (3, 4) from by_view.
        cache.insert(k3.clone(), 3);
        assert!(cache.get(&k2).is_none());
        assert!(!cache.by_view.contains_key(&3));
        assert!(!cache.by_view.contains_key(&4));
        assert_eq!(cache.by_layout[&2].len(), 1);

        // Retire layout 2 removes k3 and its views (5, 6).
        cache.retire_layout(&2);
        assert!(cache.get(&k3).is_none());
        assert!(!cache.by_layout.contains_key(&2));
        assert!(!cache.by_view.contains_key(&5));
        assert!(!cache.by_view.contains_key(&6));
        assert_eq!(cache.get(&k1), Some(1));

        // Clear empties everything.
        cache.clear();
        assert_eq!(cache.lru.len(), 0);
        assert!(cache.by_view.is_empty());
        assert!(cache.by_layout.is_empty());
    }

    #[test]
    fn bulk_retirement_across_2048_entries_is_exact_and_fast() {
        let mut cache = IndexedLru::<u32, u32, TestKey, u32>::new(NonZeroUsize::new(2048).unwrap());
        for i in 0..2048u32 {
            let mut views = SmallVec::<[u32; 20]>::new();
            for j in 0..16u32 {
                views.push(i * 16 + j);
            }
            cache.insert(
                TestKey {
                    layout: i % 8,
                    views,
                },
                i,
            );
        }
        assert_eq!(cache.lru.len(), 2048);

        // Retire 128 distinct views belonging to 128 distinct entries.
        for i in 0..128u32 {
            cache.retire_view(&(i * 16));
        }
        assert_eq!(cache.lru.len(), 2048 - 128);
        // Every retired entry's sibling views must also be unlinked.
        for i in 0..128u32 {
            for j in 0..16u32 {
                assert!(!cache.by_view.contains_key(&(i * 16 + j)));
            }
        }
        // Surviving entries remain intact.
        let survivor = TestKey {
            layout: 128 % 8,
            views: (0..16).map(|j| 128 * 16 + j).collect(),
        };
        assert_eq!(cache.get(&survivor), Some(128));
    }
}
