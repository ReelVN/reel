// Copyright 2026 Reel contributors
// SPDX-License-Identifier: Apache-2.0

//! Prepared resource identities. Blob IDs act as lookup keys for uploaded data.
mod effect;
mod owned;
use crate::peniko::{Blob, FontData, ImageAlphaType, ImageData, ImageFormat};
pub use effect::{
    EFFECT_SHADER_ABI, EffectShaderDescriptor, EffectShaderFormat, EffectShaderPayloadError,
};
use hashbrown::HashTable;
use reel_core::budget::OwnedBytes;
pub use reel_core::identity::ResourceVersion;
pub use reel_core::texture::ImageLayout;
use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

fn version_hash(version: &ResourceVersion) -> u64 {
    BuildHasherDefault::<DefaultHasher>::default().hash_one(version)
}

#[derive(
    Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub struct ResourceHandle {
    pub registry: u64,
    pub slot: u32,
    pub generation: u64,
}
pub use reel_core::texture::ColorEncoding;
#[derive(Debug)]
pub enum ResourceData {
    /// A complete immutable platform fragment with its portable parameter schema.
    EffectShader {
        descriptor: EffectShaderDescriptor,
        bytes: Blob<u8>,
    },
    /// RGBA8 artwork with its authored canvas.
    Image {
        image: ImageData,
        encoding: ColorEncoding,
        layout: ImageLayout,
    },
    Yuv420(reel_core::image::Yuv420Image),
    Font(Blob<u8>),
    External {
        token: u64,
    },
}
impl ResourceData {
    fn blob(&self) -> Option<&Blob<u8>> {
        match self {
            Self::EffectShader { bytes, .. } => Some(bytes),
            Self::Image { image, .. } => Some(&image.data),
            Self::Font(font) => Some(font),
            Self::External { .. } | Self::Yuv420(_) => None,
        }
    }
    fn same_source(&self, other: &Self) -> bool {
        match (self, other) {
            (
                Self::EffectShader {
                    descriptor: a,
                    bytes: ab,
                },
                Self::EffectShader {
                    descriptor: b,
                    bytes: bb,
                },
            ) => a == b && same_blob(ab, bb),
            (
                Self::Image {
                    image: a,
                    encoding: ae,
                    layout: al,
                },
                Self::Image {
                    image: b,
                    encoding: be,
                    layout: bl,
                },
            ) => al == bl && ae == be && same_image(a, b),
            (Self::Font(a), Self::Font(b)) => same_blob(a, b),
            (Self::Yuv420(a), Self::Yuv420(b)) => a.same_storage(b),
            (Self::External { token: a }, Self::External { token: b }) => a == b,
            _ => false,
        }
    }
    pub fn image_size(&self) -> Option<[u32; 2]> {
        match self {
            Self::Image { layout, .. } => Some(layout.logical_size),
            Self::Yuv420(image) => Some(image.size()),
            _ => None,
        }
    }
}
fn same_blob(a: &Blob<u8>, b: &Blob<u8>) -> bool {
    if a.id() != b.id() {
        return false;
    }
    let (aa, _) = a.clone().into_raw_parts();
    let (bb, _) = b.clone().into_raw_parts();
    Arc::ptr_eq(&aa, &bb)
}
fn same_image(a: &ImageData, b: &ImageData) -> bool {
    a.width == b.width
        && a.height == b.height
        && a.format == b.format
        && a.alpha_type == b.alpha_type
        && same_blob(&a.data, &b.data)
}
fn lookup_same_source(a: &ResourceData, b: &ResourceData) -> bool {
    match (a, b) {
        (ResourceData::Image { image: a, .. }, ResourceData::Image { image: b, .. }) => {
            same_image(a, b)
        }
        _ => a.same_source(b),
    }
}
type PixelStorage = dyn AsRef<[u8]> + Send + Sync;
#[derive(Debug)]
struct PixelState {
    // The weak identity distinguishes aliases even if a producer reuses a Blob ID.
    storage: Weak<PixelStorage>,
    // Restored identities share a single Blob. Its strong count counts CPU readers.
    resident: Option<Arc<Blob<u8>>>,
    // Only uniquely owned decoder allocations can move to another memory domain.
    decoded: Weak<OwnedBytes>,
    reloadable: bool,
}
impl PixelState {
    fn new(blob: Blob<u8>) -> Self {
        let (storage, _) = blob.clone().into_raw_parts();
        Self {
            storage: Arc::downgrade(&storage),
            resident: Some(Arc::new(blob)),
            decoded: Weak::new(),
            reloadable: false,
        }
    }
    fn matches(&self, blob: &Blob<u8>) -> bool {
        let (storage, _) = blob.clone().into_raw_parts();
        Weak::ptr_eq(&self.storage, &Arc::downgrade(&storage))
    }
}

#[derive(Debug)]
enum StoredResource {
    Image(ImageDescriptor),
    Other(ResourceData),
}

#[derive(Debug)]
struct Resource {
    handle: ResourceHandle,
    version: ResourceVersion,
    data: StoredResource,
    pixels: Option<Mutex<PixelState>>,
    // Remains stable when pixel residency changes; Blob IDs are lookup hints.
    source_blob_id: Option<u64>,
    pixel_bytes: Option<usize>,
    retired: AtomicBool,
    pixel_discard_pending: AtomicBool,
}
#[derive(Clone, Debug)]
pub struct ResourceLease(Arc<Resource>);

/// An owned reader for immutable image pixels. Clones share the producer's
/// allocation and its budget until the last reader drops.
#[derive(Clone, Debug)]
pub struct ResourcePixels(Blob<u8>);
impl ResourcePixels {
    /// Pixel or block bytes retained for this reader's lifetime.
    pub fn bytes(&self) -> &[u8] {
        self.0.data()
    }
    /// Share this reader's immutable pixel backing with a retained snapshot.
    pub fn blob(&self) -> Blob<u8> {
        self.0.clone()
    }
}

/// Immutable decoded image metadata, independent of pixel residency.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImageDescriptor {
    /// Logical extent, scale and location of retained RGBA8 pixels.
    pub layout: ImageLayout,
    /// Alpha representation of the decoded pixels.
    pub alpha_type: ImageAlphaType,
    /// Color encoding of the decoded pixels.
    pub encoding: ColorEncoding,
}

/// Immutable resource metadata. Image pixel bytes require an owned reader.
#[derive(Debug)]
pub enum ResourceView<'a> {
    /// Portable shader descriptor and immutable program bytes.
    EffectShader {
        /// Shader format and parameter contract.
        descriptor: &'a EffectShaderDescriptor,
        /// Immutable shader program bytes.
        bytes: &'a Blob<u8>,
    },
    /// Decoded image metadata.
    Image {
        /// Decoded size, channel and color information.
        image: ImageDescriptor,
    },
    /// Producer-owned planar video pixels.
    Yuv420(&'a reel_core::image::Yuv420Image),
    /// Immutable font bytes.
    Font(&'a Blob<u8>),
    /// External producer identity.
    External {
        /// Producer-provided identity.
        token: u64,
    },
}
/// An explicit producer resource used as the brush of this widget's recorded
/// image fills. No encoded pixels or fabricated RGBA image descriptor is needed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ResourceImageBrush {
    pub resource: ResourceHandle,
    pub sampler: crate::peniko::ImageSampler,
}
impl ResourceLease {
    pub fn handle(&self) -> ResourceHandle {
        self.0.handle
    }
    pub fn version(&self) -> &ResourceVersion {
        &self.0.version
    }
    /// Return the resource metadata without taking ownership of image pixels.
    pub fn view(&self) -> ResourceView<'_> {
        match &self.0.data {
            StoredResource::Image(image) => ResourceView::Image { image: *image },
            StoredResource::Other(ResourceData::EffectShader { descriptor, bytes }) => {
                ResourceView::EffectShader { descriptor, bytes }
            }
            StoredResource::Other(ResourceData::Yuv420(image)) => ResourceView::Yuv420(image),
            StoredResource::Other(ResourceData::Font(font)) => ResourceView::Font(font),
            StoredResource::Other(ResourceData::External { token }) => {
                ResourceView::External { token: *token }
            }
            StoredResource::Other(ResourceData::Image { .. }) => {
                unreachable!()
            }
        }
    }
    /// Return decoded image metadata without retaining its pixel allocation.
    pub fn image_descriptor(&self) -> Option<ImageDescriptor> {
        match self.0.data {
            StoredResource::Image(image) => Some(image),
            _ => None,
        }
    }
    /// Authored dimensions of an image or video resource.
    pub fn image_size(&self) -> Option<[u32; 2]> {
        match self.view() {
            ResourceView::Image { image } => Some(image.layout.logical_size),
            ResourceView::Yuv420(image) => Some(image.size()),
            _ => None,
        }
    }
    /// Decoded RGBA8 byte count, independent of residency.
    pub fn pixel_byte_len(&self) -> Option<usize> {
        self.0.pixel_bytes
    }
    /// Acquire an owning CPU reader for decoded image pixels.
    /// Other resource kinds have their own data and return `None`.
    pub fn read_pixels(&self) -> Option<ResourcePixels> {
        let state = self
            .0
            .pixels
            .as_ref()?
            .lock()
            .expect("image pixels poisoned");
        let (storage, _) = state.resident.as_deref()?.clone().into_raw_parts();
        Some(ResourcePixels(Blob::from_raw_parts(
            storage,
            self.source_blob_id().expect("pixel identity"),
        )))
    }
    /// Whether a decoded image currently has CPU pixels.
    pub fn pixels_resident(&self) -> bool {
        self.0.pixels.as_ref().is_some_and(|pixels| {
            pixels
                .lock()
                .expect("image pixels poisoned")
                .resident
                .is_some()
        })
    }
    fn source_blob_id(&self) -> Option<u64> {
        self.0.source_blob_id
    }
    fn snapshot_source_key(&self) -> (u8, u64) {
        match self.view() {
            ResourceView::Yuv420(image) => {
                let [width, height] = image.size();
                (1, (u64::from(width) << 32) | u64::from(height))
            }
            ResourceView::External { token } => (2, token),
            _ => (0, self.source_blob_id().expect("blob-backed resource")),
        }
    }
    fn lookup_same_source(&self, other: &Self) -> bool {
        match (self.view(), other.view()) {
            (ResourceView::Image { image: a }, ResourceView::Image { image: b }) => {
                a.layout.storage_size == b.layout.storage_size
                    && a.alpha_type == b.alpha_type
                    && self.same_pixels(other)
            }
            _ => match (&self.0.data, &other.0.data) {
                (StoredResource::Other(a), StoredResource::Other(b)) => lookup_same_source(a, b),
                _ => false,
            },
        }
    }
    fn same_pixels(&self, other: &Self) -> bool {
        if self.source_blob_id() != other.source_blob_id() {
            return false;
        }
        let Some(a) = &self.0.pixels else {
            return false;
        };
        let Some(b) = &other.0.pixels else {
            return false;
        };
        let a = a.lock().expect("image pixels poisoned").storage.clone();
        let b = b.lock().expect("image pixels poisoned").storage.clone();
        Weak::ptr_eq(&a, &b)
    }
    fn same_input_pixels(&self, blob: &Blob<u8>) -> bool {
        self.source_blob_id() == Some(blob.id())
            && self.0.pixels.as_ref().is_some_and(|identity| {
                identity
                    .lock()
                    .expect("image pixels poisoned")
                    .matches(blob)
            })
    }
    fn same_input_source(&self, data: &ResourceData) -> bool {
        match (self.view(), data) {
            (
                ResourceView::Image { image: a },
                ResourceData::Image {
                    image: b,
                    layout,
                    encoding,
                },
            ) => {
                a.layout == *layout
                    && a.alpha_type == b.alpha_type
                    && a.encoding == *encoding
                    && self.same_input_pixels(&b.data)
            }
            _ => match &self.0.data {
                StoredResource::Other(existing) => existing.same_source(data),
                _ => false,
            },
        }
    }
    /// Mark pixels as reconstructible from this resource's fixed asset version.
    /// The asset owner must retain a path that can asynchronously restore them.
    pub fn permit_pixel_reload(&self) {
        if let Some(pixels) = &self.0.pixels {
            let mut pixels = pixels.lock().expect("image pixels poisoned");
            pixels.reloadable = true;
            self.0
                .pixel_discard_pending
                .store(pixels.resident.is_some(), Ordering::Release);
        }
    }
    /// Hold the source identity while an uploaded texture replaces its decoded pixels.
    pub fn retain_uploaded_image(&self) -> Option<Self> {
        let pixels = self
            .0
            .pixels
            .as_ref()?
            .lock()
            .expect("image pixels poisoned");
        (pixels.reloadable && pixels.resident.is_none() && !self.is_retired()).then(|| self.clone())
    }
    /// Whether this is the last lease holding a resource.
    pub fn is_only_owner(&self) -> bool {
        Arc::strong_count(&self.0) == 1
    }
    /// Whether a completed consumer should attempt to release these pixels.
    pub fn pixel_discard_pending(&self) -> bool {
        self.0.pixel_discard_pending.load(Ordering::Acquire)
    }
    /// Release reconstructible pixels after the same version is resident on the
    /// consumer. Returns false while a CPU reader or producer alias holds them.
    pub fn discard_uploaded_pixels(&self) -> bool {
        let Some(pixels) = &self.0.pixels else {
            return false;
        };
        let mut pixels = pixels.lock().expect("image pixels poisoned");
        if !pixels.reloadable
            || pixels
                .resident
                .as_ref()
                .is_none_or(|pixels| pixels.strong_count() != 1)
        {
            return false;
        }
        pixels.resident = None;
        self.0.pixel_discard_pending.store(false, Ordering::Release);
        true
    }
    fn check_pixel_source(
        &self,
        version: &ResourceVersion,
        data: &StoredResource,
        bytes: Option<usize>,
    ) -> Result<(), ResourceError> {
        if self.version() != version || self.pixel_byte_len() != bytes {
            return Err(ResourceError::ConflictingVersion);
        }
        match (&self.0.data, data) {
            (StoredResource::Image(a), StoredResource::Image(b)) if a == b => Ok(()),
            (StoredResource::Other(_), StoredResource::Other(_)) => Err(ResourceError::InvalidData),
            _ => Err(ResourceError::ConflictingVersion),
        }
    }

    /// Restore the same fixed version and descriptor into this resource identity.
    /// Existing readers keep their own backing until they are dropped.
    pub fn restore_pixels(&self, source: &ResourceLease) -> Result<(), ResourceError> {
        self.check_pixel_source(source.version(), &source.0.data, source.pixel_byte_len())?;
        // Never hold two resource locks. An already resident destination
        // needs no shared allocation, including a self-restore.
        if self.reload_target()?.resident.is_some() {
            return Ok(());
        }
        let state = source
            .0
            .pixels
            .as_ref()
            .ok_or(ResourceError::InvalidData)?
            .lock()
            .expect("image pixels poisoned");
        let replacement = state.resident.clone().ok_or(ResourceError::InvalidData)?;
        let decoded = state.decoded.clone();
        drop(state);
        self.install_pixels(replacement, decoded)
    }

    fn reload_target(&self) -> Result<std::sync::MutexGuard<'_, PixelState>, ResourceError> {
        let Some(state) = &self.0.pixels else {
            return Err(ResourceError::InvalidData);
        };
        let state = state.lock().expect("image pixels poisoned");
        if !state.reloadable {
            return Err(ResourceError::InvalidData);
        }
        Ok(state)
    }

    fn install_pixels(
        &self,
        replacement: Arc<Blob<u8>>,
        decoded: Weak<OwnedBytes>,
    ) -> Result<(), ResourceError> {
        let mut state = self.reload_target()?;
        if state.resident.is_none() {
            let (backing, _) = replacement.as_ref().clone().into_raw_parts();
            state.storage = Arc::downgrade(&backing);
            state.decoded = decoded;
            state.resident = Some(replacement);
            self.0.pixel_discard_pending.store(true, Ordering::Release);
        }
        Ok(())
    }
    pub fn downgrade(&self) -> ResourceWeak {
        ResourceWeak {
            weak: Arc::downgrade(&self.0),
        }
    }
    pub fn is_retired(&self) -> bool {
        self.0.retired.load(Ordering::Acquire)
    }
    /// Close the producer's resource to new leases. Existing frames keep their leases.
    pub fn prohibit_new_leases(&self) {
        self.0.retired.store(true, Ordering::Release);
    }
}
#[derive(Clone, Debug)]
pub struct ResourceWeak {
    weak: Weak<Resource>,
}
impl ResourceWeak {
    /// Reuse an immutable resource while another consumer still owns it.
    /// Retirement closes this admission; the weak reference keeps no pixel or
    /// font storage alive after the final existing lease is released.
    pub fn upgrade(&self) -> Option<ResourceLease> {
        let resource = self.weak.upgrade()?;
        (!resource.retired.load(Ordering::Acquire)).then_some(ResourceLease(resource))
    }
    pub fn is_released(&self) -> bool {
        self.weak.strong_count() == 0
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResourceError {
    Capacity,
    InvalidData,
    ConflictingVersion,
    RetiredOrForeign,
    IdentityExhausted,
}
#[derive(Debug)]
struct Slot {
    generation: u64,
    version_hash: u64,
    active: Option<ResourceLease>,
    last: ResourceWeak,
}
#[derive(Debug)]
pub struct ResourceRegistry {
    id: u64,
    slots: Vec<Slot>,
    versions: HashTable<(u64, u32)>,
    max_resources: u32,
    free: Vec<u32>,
    released: Vec<u32>,
}

fn next_registry_id() -> Result<u64, ResourceError> {
    static NEXT_REGISTRY: AtomicU64 = AtomicU64::new(1);
    NEXT_REGISTRY
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .map_err(|_| ResourceError::IdentityExhausted)
}

impl ResourceRegistry {
    /// Limit simultaneous resource identities, including retired versions still held by frames.
    pub fn new(max_resources: u32) -> Result<Self, ResourceError> {
        Ok(Self {
            id: next_registry_id()?,
            max_resources,
            slots: Vec::new(),
            versions: HashTable::new(),
            free: Vec::new(),
            released: Vec::new(),
        })
    }
    /// Prepare immutable RGBA8 image bytes. The full vector capacity remains charged through
    /// every cloned Blob, including producer caches after registry/frame retirement.
    pub fn register_image(
        &mut self,
        version: ResourceVersion,
        pixels: OwnedBytes,
        size: [u32; 2],
        alpha_type: ImageAlphaType,
        encoding: ColorEncoding,
    ) -> Result<ResourceHandle, ResourceError> {
        self.register(
            version,
            ResourceData::image(
                ImageDescriptor {
                    layout: ImageLayout::identity(size),
                    alpha_type,
                    encoding,
                },
                pixels,
            ),
        )
    }
    /// Share the original shader bytes between the program and its leases.
    pub fn register_effect_shader(
        &mut self,
        version: ResourceVersion,
        descriptor: EffectShaderDescriptor,
        bytes: OwnedBytes,
    ) -> Result<ResourceHandle, ResourceError> {
        self.register(version, ResourceData::effect_shader(descriptor, bytes))
    }
    /// Retain the video producer through the last planar image lease.
    pub fn register_yuv420(
        &mut self,
        version: ResourceVersion,
        image: reel_core::image::Yuv420Image,
    ) -> Result<ResourceHandle, ResourceError> {
        self.register(version, ResourceData::Yuv420(image))
    }
    /// Share one immutable font file or collection across glyph runs.
    pub fn register_font(
        &mut self,
        version: ResourceVersion,
        bytes: OwnedBytes,
    ) -> Result<ResourceHandle, ResourceError> {
        self.register(version, ResourceData::font(bytes))
    }

    /// Register an immutable producer payload. Identical active versions reuse their handle.
    pub fn register(
        &mut self,
        version: ResourceVersion,
        resource: ResourceData,
    ) -> Result<ResourceHandle, ResourceError> {
        resource.validate()?;
        let hash = version_hash(&version);
        for existing in self
            .versions
            .iter_hash(hash)
            .filter(|entry| entry.0 == hash)
            .filter_map(|entry| self.slots[entry.1 as usize].last.weak.upgrade())
        {
            if existing.version == version {
                if existing.retired.load(Ordering::Acquire) {
                    return Err(ResourceError::RetiredOrForeign);
                }
                return if ResourceLease(existing.clone()).same_input_source(&resource) {
                    Ok(existing.handle)
                } else {
                    Err(ResourceError::ConflictingVersion)
                };
            }
        }
        if self.free.is_empty() {
            self.released.retain(|&index| {
                let slot = &self.slots[index as usize];
                if !slot.last.is_released() {
                    return true;
                }
                self.versions
                    .find_entry(slot.version_hash, |entry| entry.1 == index)
                    .expect("released resource has a version index")
                    .remove();
                self.free.push(index);
                false
            });
        }
        let index = if let Some(index) = self.free.pop() {
            index
        } else {
            if self.slots.len() == self.max_resources as usize {
                return Err(ResourceError::Capacity);
            }
            let index = self.slots.len() as u32;
            self.slots.push(Slot {
                generation: 0,
                version_hash: 0,
                active: None,
                last: ResourceWeak { weak: Weak::new() },
            });
            index
        };
        let slot = &mut self.slots[index as usize];
        let generation = slot
            .generation
            .checked_add(1)
            .ok_or(ResourceError::IdentityExhausted)?;
        let handle = ResourceHandle {
            registry: self.id,
            slot: index,
            generation,
        };
        let lease = ResourceLease::from_validated(handle, version, resource);
        slot.generation = generation;
        slot.version_hash = hash;
        slot.last = lease.downgrade();
        slot.active = Some(lease);
        self.versions
            .insert_unique(hash, (hash, index), |entry| entry.0);
        Ok(handle)
    }
    pub fn acquire(&self, handle: ResourceHandle) -> Result<ResourceLease, ResourceError> {
        self.slots
            .get(handle.slot as usize)
            .and_then(|s| s.active.as_ref())
            .filter(|r| r.handle() == handle && !r.is_retired())
            .cloned()
            .ok_or(ResourceError::RetiredOrForeign)
    }
    pub fn retire(&mut self, handle: ResourceHandle) -> bool {
        let Some(slot) = self.slots.get_mut(handle.slot as usize) else {
            return false;
        };
        if slot.active.as_ref().is_none_or(|r| r.handle() != handle) {
            return false;
        }
        slot.active.as_ref().unwrap().prohibit_new_leases();
        slot.active = None;
        self.released.push(handle.slot);
        true
    }
    /// Release the producer's registration. Existing immutable leases can still
    /// enter frames, while new acquisitions fail. Unlike retirement this does
    /// not invalidate a captured stage that has not yet built its frame.
    pub fn release(&mut self, handle: ResourceHandle) -> bool {
        let Some(slot) = self.slots.get_mut(handle.slot as usize) else {
            return false;
        };
        if slot.active.as_ref().is_none_or(|r| r.handle() != handle) {
            return false;
        }
        slot.active = None;
        self.released.push(handle.slot);
        true
    }
    /// Freeze only the selected versions before a build can pause or retirement can occur.
    pub fn freeze(&self, handles: &[ResourceHandle]) -> Result<ResourceSnapshot, ResourceError> {
        if handles.len() > self.slots.len() {
            return Err(ResourceError::Capacity);
        }
        ResourceSnapshot::capture(handles.iter().map(|&handle| self.acquire(handle)))
    }
}
#[cfg(test)]
mod tests;

#[derive(Debug)]
pub struct ResourceSnapshot {
    pub(crate) leases: Vec<ResourceLease>,
    handle_order: Vec<usize>,
    fingerprint: u64,
}
impl ResourceSnapshot {
    pub(crate) fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    pub(crate) fn retain_in_drawing(mut leases: Vec<ResourceLease>) -> Self {
        // Blob-backed sources sort first by blob ID, which matching() binary-searches.
        leases.sort_unstable_by_key(|r| (r.snapshot_source_key(), r.handle()));
        let mut handle_order: Vec<_> = (0..leases.len()).collect();
        handle_order.sort_unstable_by_key(|&i| leases[i].handle());
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        use std::hash::{Hash, Hasher};
        leases.len().hash(&mut hasher);
        for &i in &handle_order {
            leases[i].handle().hash(&mut hasher);
        }
        Self {
            leases,
            handle_order,
            fingerprint: hasher.finish(),
        }
    }

    /// Capture prepared leases from independent resource producers. Existing
    /// snapshots survive retirement; a new snapshot cannot admit retired data.
    pub fn capture(
        resources: impl Iterator<Item = Result<ResourceLease, ResourceError>>,
    ) -> Result<Self, ResourceError> {
        let mut leases = Vec::with_capacity(resources.size_hint().0);
        for lease in resources {
            let lease = lease?;
            if lease.is_retired() {
                return Err(ResourceError::RetiredOrForeign);
            }
            leases.push(lease);
        }
        let snapshot = Self::retain_in_drawing(leases);
        for group in snapshot
            .leases
            .chunk_by(|a, b| a.snapshot_source_key() == b.snapshot_source_key())
        {
            // Blob IDs are lookup hints. Compare the underlying resource within each group.
            if group.iter().enumerate().any(|(index, lease)| {
                group[..index].iter().any(|prior| {
                    prior.handle() == lease.handle() || prior.lookup_same_source(lease)
                })
            }) {
                return Err(ResourceError::ConflictingVersion);
            }
        }
        Ok(snapshot)
    }

    /// Resolve a handle against the versions captured for this drawing.
    pub fn lease(&self, handle: ResourceHandle) -> Option<&ResourceLease> {
        let i = self
            .handle_order
            .binary_search_by_key(&handle, |&index| self.leases[index].handle())
            .ok()?;
        Some(&self.leases[self.handle_order[i]])
    }
    fn matching(
        &self,
        blob: &Blob<u8>,
        matches: impl Fn(&ResourceLease) -> bool,
    ) -> Option<ResourceHandle> {
        let start = self
            .leases
            .partition_point(|r| r.source_blob_id().is_some_and(|id| id < blob.id()));
        self.leases[start..]
            .iter()
            .take_while(|r| r.source_blob_id().is_some_and(|id| id == blob.id()))
            .find(|r| matches(r))
            .map(ResourceLease::handle)
    }
    pub(crate) fn image(&self, image: &ImageData) -> Option<ResourceHandle> {
        self.matching(&image.data, |lease| {
            lease.image_descriptor().is_some_and(|other| {
                [image.width, image.height] == other.layout.storage_size
                    && image.format == ImageFormat::Rgba8
                    && image.alpha_type == other.alpha_type
                    && lease
                        .read_pixels()
                        .is_some_and(|pixels| same_blob(&image.data, &pixels.0))
            })
        })
    }
    pub(crate) fn contains_image(&self, handle: ResourceHandle) -> bool {
        self.lease(handle)
            .is_some_and(|lease| lease.image_size().is_some())
    }
    pub(crate) fn font(&self, font: &FontData) -> Option<ResourceHandle> {
        self.matching(
            &font.data,
            |lease| matches!(lease.view(), ResourceView::Font(other) if same_blob(&font.data, other)),
        )
    }
    pub(crate) fn external(&self, token: u64) -> Option<ResourceHandle> {
        self.leases
            .iter()
            .find(|r| matches!(r.view(),ResourceView::External {token:t} if t==token))
            .map(ResourceLease::handle)
    }
    pub fn leases(&self) -> &[ResourceLease] {
        &self.leases
    }
}
