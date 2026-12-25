//! Sampled inputs are independent of a frame's uniform page. Resource owners
//! evict the combinations using their views before returning a budget charge.
use lru::LruCache;
use smallvec::SmallVec;
use std::sync::{Arc, Mutex};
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

#[derive(Clone)]
pub(super) struct Bindings(Arc<Mutex<LruCache<Textures, BindGroup>>>);

impl Default for Bindings {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(LruCache::new(
            std::num::NonZeroUsize::new(2048).unwrap(),
        ))))
    }
}
impl Bindings {
    pub fn get(&self, device: &wgpu::Device, key: Textures) -> BindGroup {
        let mut cache = self.0.lock().unwrap();
        if let Some(group) = cache.get(&key) {
            return group.clone();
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
        cache.put(key, group.clone());
        group
    }

    pub fn clear(&self) {
        self.0.lock().unwrap().clear();
    }

    pub fn retire_layout(&self, layout: &BindGroupLayout) {
        self.0
            .lock()
            .unwrap()
            .retain(|key, _| key.layout != *layout);
    }
    pub fn retire(&self, view: &TextureView) {
        self.0.lock().unwrap().retain(|key, _| {
            !key.inputs
                .iter()
                .any(|(_, input)| matches!(input, Input::Texture(v) if v == view))
        });
    }
}
