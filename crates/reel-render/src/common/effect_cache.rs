//! Device-owned shader identity cache, with explicit producer and metadata lives.
use hashbrown::HashMap;
use reel_ui::resources::{ResourceHandle, ResourceLease, ResourceWeak};

struct Entry<T> {
    owners: Vec<(ResourceHandle, ResourceWeak)>,
    compiled: T,
}
pub(crate) struct Cache<T> {
    entries: HashMap<[u8; 32], Entry<T>>,
}
impl<T> Default for Cache<T> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
        }
    }
}
impl<T: Clone> Cache<T> {
    #[cfg(feature = "wgpu")]
    pub(crate) fn peek(&self, key: [u8; 32]) -> Option<&T> {
        self.entries.get(&key).map(|entry| &entry.compiled)
    }
    pub(crate) fn prune(&mut self) {
        self.entries.retain(|_, entry| {
            entry.owners.retain(|(_, owner)| !owner.is_released());
            !entry.owners.is_empty()
        });
    }
    pub(crate) fn get(&mut self, key: [u8; 32], lease: &ResourceLease) -> Option<T> {
        let entry = self.entries.get_mut(&key)?;
        if !entry
            .owners
            .iter()
            .any(|(handle, _)| *handle == lease.handle())
        {
            entry.owners.push((lease.handle(), lease.downgrade()));
        }
        Some(entry.compiled.clone())
    }
    pub(crate) fn insert(&mut self, key: [u8; 32], lease: &ResourceLease, compiled: T) {
        self.entries.insert(
            key,
            Entry {
                compiled,
                owners: vec![(lease.handle(), lease.downgrade())],
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reel_core::{
        budget::OwnedBytes,
        identity::{AssetKey, ContentVersion, ResourceVersion},
    };
    use reel_ui::{
        resources::{EffectShaderDescriptor, EffectShaderFormat, ResourceRegistry},
        stage::effect::EffectType,
    };
    use std::rc::Rc;
    #[test]
    fn code_identity_shares_across_definitions_and_releases_after_last_lease() {
        let input = crate::test_support::r01_fixture::pool();
        let mut registry = ResourceRegistry::new(8).unwrap();
        let mut register = |definition| {
            let raw = b"void main() {}".to_vec();
            let descriptor = EffectShaderDescriptor::new(
                [definition; 32],
                EffectShaderFormat::Wgsl,
                vec![],
                EffectType::Vec4,
                &raw,
            )
            .unwrap();
            let key = descriptor.shader_key;
            let ticket = input.reserve(raw.capacity() as u64).unwrap();
            let handle = registry
                .register_effect_shader(
                    ResourceVersion {
                        key: AssetKey(format!("effect/{definition}")),
                        version: ContentVersion([definition; 32]),
                    },
                    descriptor,
                    OwnedBytes::new(raw, ticket).unwrap(),
                )
                .unwrap();
            (key, registry.acquire(handle).unwrap())
        };
        let (key, a) = register(1);
        let (other, b) = register(2);
        assert_eq!(key, other);
        let mut cache = Cache::default();
        let compiled = Rc::new(17);
        cache.insert(key, &a, compiled.clone());
        assert!(Rc::ptr_eq(&cache.get(other, &b).unwrap(), &compiled));
        registry.retire(a.handle());
        registry.retire(b.handle());
        drop(a);
        cache.prune();
        assert!(cache.get(key, &b).is_some());
        drop(b);
        cache.prune();
        assert_eq!(Rc::strong_count(&compiled), 1);
    }
}
