//! Active source identities and recently decoded stage images.
use super::{AssetKind, ImageUse, Load, RetainedAssetKind};
use hashbrown::HashTable;
use reel_core::budget::BudgetPool;
use reel_ui::resources::{ResourceData, ResourceHandle, ResourceLease, ResourceWeak};
use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};

struct Entry {
    hash: u64,
    handle: ResourceHandle,
    kind: RetainedAssetKind,
    weak: ResourceWeak,
}
// The CPU cache keeps only decoded images. Uploaded sources stay addressable
// through their device cache entries and the ordinary weak origin index.
struct RecentImages {
    entries: lru::LruCache<String, RecentImage>,
    decoded_bytes: u64,
}

struct RecentImage {
    lease: ResourceLease,
    bytes: u64,
}

impl Default for RecentImages {
    fn default() -> Self {
        Self {
            entries: lru::LruCache::unbounded(),
            decoded_bytes: 0,
        }
    }
}

impl RecentImages {
    fn insert(&mut self, source: String, lease: ResourceLease, decoded_limit: u64) {
        if lease.is_retired() {
            return;
        }
        let Some(pixel_bytes) = lease.pixel_byte_len().filter(|_| lease.pixels_resident()) else {
            return;
        };
        let bytes = pixel_bytes as u64;
        if bytes > decoded_limit {
            return;
        }
        self.take(&source);
        while self.decoded_bytes > decoded_limit - bytes {
            self.evict_decoded();
        }
        self.entries.put(source, RecentImage { lease, bytes });
        self.decoded_bytes += bytes;
    }

    fn take(&mut self, source: &str) -> Option<ResourceLease> {
        let image = self.entries.pop(source)?;
        self.decoded_bytes -= image.bytes;
        (!image.lease.is_retired() && image.lease.pixels_resident()).then_some(image.lease)
    }

    fn make_room(&mut self, output: &BudgetPool, bytes: u64) {
        while self.decoded_bytes != 0 && bytes > output.available(reel_core::budget::Domain::Image)
        {
            self.evict_decoded();
        }
    }

    fn evict_decoded(&mut self) {
        let (_, image) = self.entries.pop_lru().expect("bytes own a decoded image");
        self.decoded_bytes -= image.bytes;
    }
}

pub(super) struct Origins {
    recent: RecentImages,
    items: HashTable<Entry>,
    sweep_at: usize,
}
fn kind(kind: AssetKind) -> Option<RetainedAssetKind> {
    match kind {
        AssetKind::Image => Some(RetainedAssetKind::Image),
        AssetKind::Font => Some(RetainedAssetKind::Font),
        AssetKind::EffectShader => Some(RetainedAssetKind::EffectShader),
        AssetKind::Bytes => None,
    }
}
fn fingerprint(key: &str) -> u64 {
    BuildHasherDefault::<DefaultHasher>::default().hash_one(key)
}

impl Origins {
    pub(super) fn new() -> Self {
        Self {
            recent: RecentImages::default(),
            items: HashTable::new(),
            sweep_at: 64,
        }
    }
    pub(super) fn clear(&mut self) {
        *self = Self::new();
    }
    pub(super) fn remember_stage_image(
        &mut self,
        source: String,
        lease: ResourceLease,
        limit: u64,
    ) {
        if self.kind(&lease) == Some(RetainedAssetKind::Image) {
            self.recent.insert(source, lease, limit);
        }
    }

    pub(super) fn take_recent_image(&mut self, source: &str) -> Option<ResourceLease> {
        self.recent
            .take(source)
            .or_else(|| self.stage_image(source))
    }

    pub(super) fn make_output_room(&mut self, output: &BudgetPool, bytes: u64) {
        self.recent.make_room(output, bytes);
    }
    #[cfg(any(feature = "window", test))]
    pub(super) fn release_idle(&mut self) {
        self.recent = RecentImages::default();
        self.prune_released();
    }

    pub(super) fn publish(
        &mut self,
        load: &Load,
        resource: ResourceData,
    ) -> Result<ResourceLease, String> {
        let version = load.version();
        let lease = ResourceLease::from_owned(version, resource)
            .map_err(|e| format!("asset resource: {e:?}"))?;
        if load.reloadable {
            self.remember(load.kind, &lease);
        }
        Ok(lease)
    }

    pub(super) fn kind(&self, lease: &ResourceLease) -> Option<RetainedAssetKind> {
        self.items
            .find(fingerprint(&lease.version().key.0), |entry| {
                entry.handle == lease.handle()
            })
            .map(|entry| entry.kind)
    }
    pub(super) fn shared(&self, load: &Load) -> Option<ResourceLease> {
        if !load.reloadable {
            return None;
        }
        let version = load.source.version?;
        let kind = kind(load.kind)?;
        self.by_source(&load.source.key.0, kind, |lease| {
            lease.version().version == version
                && (kind != RetainedAssetKind::Image
                    || load.image_use == ImageUse::Stage
                    || lease.pixels_resident())
        })
    }

    /// The mounted stage sees fixed source paths. A texture that has already
    /// released its decoded pixels can reenter the stage before requesting IO.
    pub(super) fn stage_image(&self, source: &str) -> Option<ResourceLease> {
        self.by_source(source, RetainedAssetKind::Image, |lease| {
            !lease.pixels_resident()
        })
    }

    fn by_source(
        &self,
        key: &str,
        kind: RetainedAssetKind,
        accepts: impl Fn(&ResourceLease) -> bool,
    ) -> Option<ResourceLease> {
        self.items
            .iter_hash(fingerprint(key))
            .filter(|entry| entry.kind == kind)
            .filter_map(|entry| entry.weak.upgrade())
            .find(|lease| lease.version().key.0 == key && accepts(lease))
    }
    pub(super) fn remember(&mut self, asset_kind: AssetKind, lease: &ResourceLease) {
        let kind = kind(asset_kind).expect("raw bytes have no resource identity");
        if kind == RetainedAssetKind::Image {
            lease.permit_pixel_reload();
        }
        if self.items.len() >= self.sweep_at {
            self.prune_released();
        }
        let hash = fingerprint(&lease.version().key.0);
        self.items.insert_unique(
            hash,
            Entry {
                hash,
                handle: lease.handle(),
                kind,
                weak: lease.downgrade(),
            },
            |entry| entry.hash,
        );
    }
    fn prune_released(&mut self) {
        self.items.retain(|entry| !entry.weak.is_released());
        self.sweep_at = self.items.len() + self.items.len().max(64);
    }
}
