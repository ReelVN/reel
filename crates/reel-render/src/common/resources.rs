use super::GpuError;
use hashbrown::HashMap;
use reel_core::budget::{BudgetPool, Domain};
use reel_ui::resources::ResourceHandle;

pub(crate) struct CachedImages<T> {
    entries: HashMap<ResourceHandle, (u64, T)>,
    frame: u64,
}

impl<T> Default for CachedImages<T> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            frame: 0,
        }
    }
}

impl<T> CachedImages<T> {
    pub(crate) fn submitted(&mut self) {
        self.frame += 1;
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = &T> {
        self.entries.values().map(|(_, image)| image)
    }

    pub(crate) fn get(&self, handle: &ResourceHandle) -> Option<&T> {
        self.entries.get(handle).map(|(_, image)| image)
    }

    pub(crate) fn get_mut(&mut self, handle: &ResourceHandle) -> Option<&mut T> {
        self.entries.get_mut(handle).map(|(_, image)| image)
    }

    pub(crate) fn touch(&mut self, handle: &ResourceHandle) -> Option<&T> {
        let (used, image) = self.entries.get_mut(handle)?;
        *used = self.frame;
        Some(image)
    }

    pub(crate) fn insert(&mut self, handle: ResourceHandle, image: T) {
        self.entries.insert(handle, (self.frame, image));
    }

    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&ResourceHandle, &mut T) -> bool) {
        self.entries
            .retain(|handle, (_, image)| keep(handle, image));
    }

    pub(crate) fn extract_if(
        &mut self,
        mut remove: impl FnMut(&ResourceHandle, &mut T) -> bool,
    ) -> impl Iterator<Item = T> {
        self.entries
            .extract_if(move |handle, (_, image)| remove(handle, image))
            .map(|(_, (_, image))| image)
    }

    pub(crate) fn retire(
        &mut self,
        mut stale: impl FnMut(&mut T) -> bool,
    ) -> impl Iterator<Item = T> {
        self.entries
            .extract_if(move |_, (_, image)| stale(image))
            .map(|(_, (_, image))| image)
    }

    pub(crate) fn reclaim(&mut self, pool: &BudgetPool, cost: u64, idle: impl Fn(&T) -> bool) {
        while cost > pool.available(Domain::Texture) {
            let Some(oldest) = self
                .entries
                .values()
                .filter(|(_, image)| idle(image))
                .map(|(used, _)| *used)
                .min()
            else {
                break;
            };
            let mut cold = self
                .entries
                .extract_if(|_, (used, image)| *used == oldest && idle(image));
            while cost > pool.available(Domain::Texture)
                && let Some((_, image)) = cold.next()
            {
                drop(image);
            }
        }
    }
}

/// One marker belongs to the storage shared by a capture's fence and reader.
/// An observed fence frees a submission slot. The storage may outlive that
/// event until the reader copies the final row or drops the capture.
#[derive(Default)]
pub(crate) struct Readbacks {
    activity: std::sync::Arc<std::sync::Mutex<ReadbackActivity>>,
    waiting: Option<reel_ui::bridge::CandidateKey>,
}

#[derive(Default)]
struct ReadbackActivity {
    live: usize,
    notify: bool,
}

pub(crate) struct ReadbackLease {
    activity: std::sync::Arc<std::sync::Mutex<ReadbackActivity>>,
    wake: reel_core::wake::WakeSignal,
}

impl Drop for ReadbackLease {
    fn drop(&mut self) {
        let mut activity = self.activity.lock().unwrap();
        activity.live -= 1;
        let notify = std::mem::take(&mut activity.notify);
        drop(activity);
        if notify {
            self.wake.wake();
        }
    }
}

impl Readbacks {
    pub(crate) fn lease(&self, wake: &reel_core::wake::WakeSignal) -> ReadbackLease {
        self.activity.lock().unwrap().live += 1;
        ReadbackLease {
            activity: self.activity.clone(),
            wake: wake.clone(),
        }
    }

    /// A window can block on the last reader when all fences are complete.
    /// Screenshots are driven by their own capture service.
    pub(crate) fn resolve_pressure(
        &mut self,
        error: GpuError,
        request: FrameRequest<'_>,
        submitted: bool,
    ) -> GpuError {
        if !error.is_memory_pressure() {
            return error;
        }
        if submitted {
            return error.after_reclamation(true);
        }
        let mut activity = self.activity.lock().unwrap();
        if let FrameRequest::Window(frame) = request
            && activity.live != 0
        {
            self.waiting = Some(frame.key());
            activity.notify = true;
        }
        error.after_reclamation(activity.live != 0)
    }

    pub(crate) fn pending(&self) -> bool {
        self.waiting.is_some()
    }

    pub(crate) fn take_available(&mut self) -> bool {
        self.waiting
            .take_if(|_| !self.activity.lock().unwrap().notify)
            .is_some()
    }

    pub(crate) fn cancel_window(&mut self, frame: Option<&reel_ui::frame::RenderFrame>) {
        if self
            .waiting
            .take_if(|key| frame.is_none_or(|frame| frame.key() == *key))
            .is_some()
        {
            self.activity.lock().unwrap().notify = false;
        }
    }
}

/// A loading stage, a window and a screenshot share one physical upload.
/// They own unfinished rows independently. Submitted copies belong to their fences.
#[derive(Clone, Copy)]
pub(crate) enum FrameRequest<'a> {
    Stage,
    Transition(&'a reel_ui::frame::RenderFrame),
    Window(&'a reel_ui::frame::RenderFrame),
    Capture(&'a reel_ui::frame::RenderFrame),
}

impl<'a> FrameRequest<'a> {
    pub(crate) fn new(
        frame: &'a reel_ui::frame::RenderFrame,
        capture: bool,
        warming: bool,
    ) -> Self {
        if capture {
            Self::Capture(frame)
        } else if warming {
            Self::Transition(frame)
        } else {
            Self::Window(frame)
        }
    }

    /// A cold transition first prepares only the old side. Adopt unfinished
    /// uploads from the full candidate even if that pass cannot use them yet.
    pub(crate) fn holds(self, handle: ResourceHandle) -> bool {
        matches!(self, Self::Transition(frame) if frame.resources().lease(handle).is_some())
    }
}

#[derive(Default)]
pub(crate) struct UploadOwners {
    stage: bool,
    window: Option<reel_ui::bridge::CandidateKey>,
    capture: Option<reel_ui::bridge::CandidateKey>,
}

impl UploadOwners {
    pub(crate) fn new(request: FrameRequest<'_>) -> Self {
        let mut owners = Self::default();
        owners.update(request, true);
        owners
    }

    pub(crate) fn clear_window(&mut self) -> bool {
        self.stage = false;
        self.window = None;
        self.capture.is_some()
    }

    /// A new plan replaces this user's previous demand, even across frames.
    pub(crate) fn update(&mut self, request: FrameRequest<'_>, needed: bool) -> bool {
        match request {
            FrameRequest::Stage => self.stage = needed,
            FrameRequest::Window(frame) | FrameRequest::Transition(frame) => {
                self.stage = false;
                self.window = needed.then(|| frame.key());
            }
            FrameRequest::Capture(frame) => self.capture = needed.then(|| frame.key()),
        }
        self.stage || self.window.is_some() || self.capture.is_some()
    }

    /// Cancellation can arrive after a replacement has claimed this upload.
    pub(crate) fn cancel(&mut self, request: FrameRequest<'_>) -> bool {
        let (owner, frame) = match request {
            FrameRequest::Stage => return self.update(request, false),
            FrameRequest::Window(frame) | FrameRequest::Transition(frame) => {
                (&mut self.window, frame)
            }
            FrameRequest::Capture(frame) => (&mut self.capture, frame),
        };
        owner.take_if(|key| *key == frame.key());
        self.stage || self.window.is_some() || self.capture.is_some()
    }
}

/// A usable device cache entry can own the source identity after pixel release.
pub(crate) struct ResidentImage<T> {
    pub(crate) image: T,
    source: Option<reel_ui::resources::ResourceLease>,
}

impl<T> ResidentImage<T> {
    pub(crate) fn new(image: T) -> Self {
        Self {
            image,
            source: None,
        }
    }

    pub(crate) fn retain_source(&mut self, source: reel_ui::resources::ResourceLease) {
        if self.source.is_none() {
            self.source = source.retain_uploaded_image();
        }
    }

    /// Retirement prevents new leases. Drop only the cache's own lease here so
    /// an older frame can keep using the resident pixels until its last reader exits.
    pub(crate) fn release_retired_source(&mut self) {
        self.source.take_if(|source| source.is_retired());
    }

    pub(crate) fn owns_unused_source(&self) -> bool {
        self.source
            .as_ref()
            .is_some_and(|source| source.is_only_owner())
    }
}

/// Recently retired storage candidates. A slot may still have external readers;
/// adapters must require released source leases and unique ownership when taking
/// it. Replacing or clearing a slot only releases this pool's own reference.
pub(crate) struct RetiredImages<T> {
    slots: [Option<RetiredImage<T>>; 64],
    next: usize,
}
struct RetiredImage<T> {
    value: T,
    age: u8,
    uses: u8,
}
impl<T> Default for RetiredImages<T> {
    fn default() -> Self {
        Self {
            slots: std::array::from_fn(|_| None),
            next: 0,
        }
    }
}
impl<T> RetiredImages<T> {
    #[allow(dead_code)]
    pub(crate) fn put(&mut self, image: T, uses: u8) {
        let _ = self.put_displaced(image, uses);
    }
    pub(crate) fn put_displaced(&mut self, image: T, uses: u8) -> Option<T> {
        let displaced = self.slots[self.next]
            .replace(RetiredImage {
                value: image,
                age: 0,
                uses,
            })
            .map(|slot| slot.value);
        self.next = (self.next + 1) % self.slots.len();
        displaced
    }
    pub(crate) fn iter(&self) -> impl Iterator<Item = &T> {
        self.slots.iter().flatten().map(|slot| &slot.value)
    }
    pub(crate) fn take_if(&mut self, matches: impl Fn(&T) -> bool) -> Option<T> {
        let index = self
            .slots
            .iter()
            .position(|slot| slot.as_ref().is_some_and(|slot| matches(&slot.value)))?;
        self.slots[index].take().map(|slot| slot.value)
    }
    /// Age only accepted render submissions; polling and failed preparation do
    /// not shorten reuse windows. Repeated storage reuse earns up to 32 frames.
    pub(crate) fn submitted(&mut self) {
        for slot in self.slots.iter_mut().flatten() {
            slot.age = slot.age.saturating_add(1);
        }
    }
    /// A cold pool reference retires only after external readers and the source
    /// lease have released it. Other readers keep their independent ownership.
    #[allow(dead_code)]
    pub(crate) fn prune_cold(&mut self, reusable: impl Fn(&T) -> bool) {
        for slot in &mut self.slots {
            if slot.as_ref().is_some_and(|entry| {
                let retention = 2 + entry.uses.saturating_mul(2).min(30);
                entry.age >= retention && reusable(&entry.value)
            }) {
                *slot = None;
            }
        }
    }

    pub(crate) fn take_cold(&mut self, reusable: impl Fn(&T) -> bool) -> Vec<T> {
        let mut evicted = Vec::new();
        for slot in &mut self.slots {
            if slot.as_ref().is_some_and(|entry| {
                let retention = 2 + entry.uses.saturating_mul(2).min(30);
                entry.age >= retention && reusable(&entry.value)
            }) && let Some(entry) = slot.take()
            {
                evicted.push(entry.value);
            }
        }
        evicted
    }

    pub(crate) fn reclaim(&mut self, pool: &BudgetPool, cost: u64, idle: impl Fn(&T) -> bool) {
        while cost > pool.available(Domain::Texture) {
            let Some((index, _)) = self
                .slots
                .iter()
                .enumerate()
                .filter_map(|(index, slot)| Some((index, slot.as_ref()?)))
                .filter(|(_, entry)| idle(&entry.value))
                .max_by_key(|(_, entry)| (entry.age, std::cmp::Reverse(entry.uses)))
            else {
                break;
            };
            self.slots[index] = None;
        }
    }
    #[allow(dead_code)]
    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }
}

#[cfg(test)]
#[test]
fn reclaim_spends_only_the_deficit_and_keeps_live_and_recent_images() {
    use reel_core::budget::OwnedBytes;
    use std::rc::Rc;

    let pool = BudgetPool::new(40);
    let mut cached = CachedImages::default();
    let mut retired = RetiredImages::default();
    let handle = |slot| ResourceHandle {
        registry: 1,
        slot,
        generation: 1,
    };
    let pinned = Rc::new(OwnedBytes::with_capacity(10, &pool, Domain::Texture).unwrap());
    cached.insert(handle(0), pinned.clone());
    cached.insert(
        handle(1),
        Rc::new(OwnedBytes::with_capacity(10, &pool, Domain::Texture).unwrap()),
    );
    cached.submitted();
    cached.insert(
        handle(2),
        Rc::new(OwnedBytes::with_capacity(10, &pool, Domain::Texture).unwrap()),
    );
    retired.put(
        Rc::new(OwnedBytes::with_capacity(10, &pool, Domain::Texture).unwrap()),
        0,
    );
    let idle = |image: &Rc<_>| Rc::strong_count(image) == 1;
    retired.reclaim(&pool, 10, idle);
    cached.reclaim(&pool, 10, idle);
    assert_eq!(pool.usage().bytes, 30);
    assert!(cached.get(&handle(1)).is_some());

    cached.reclaim(&pool, 20, idle);
    assert_eq!(pool.usage().bytes, 20);
    assert!(cached.get(&handle(0)).is_some());
    assert!(cached.get(&handle(1)).is_none());
    assert!(cached.get(&handle(2)).is_some());
}

use reel_ui::{
    peniko::{
        ImageAlphaType,
        color::{AlphaColor, LinearSrgb, PremulColor, Srgb},
    },
    resources::ColorEncoding,
};
// Indexed by alpha then channel. The sampler decodes RGB, never alpha.
static PREMUL_SRGB: &[u8; 65536] = include_bytes!(concat!(env!("OUT_DIR"), "/premul_srgb.bin"));

/// Prepare packed RGBA for both renderers, skipping opaque spans.
/// Return whether every pixel in this slice is opaque.
pub(crate) fn prepare_rgba8(
    pixels: &mut [[u8; 4]],
    encoding: ColorEncoding,
    alpha_type: ImageAlphaType,
) -> bool {
    let mut opaque = true;
    const ALPHA: u32 = u32::from_ne_bytes([0, 0, 0, 255]);
    for block in pixels.chunks_mut(128) {
        // Whole words let the compiler reduce many pixels at once. Black
        // masks are already premultiplied, whatever their alpha values.
        if let Ok(words) = bytemuck::try_cast_slice::<_, u32>(block) {
            let (all, any) = words
                .iter()
                .fold((u32::MAX, 0u32), |(all, any), &p| (all & p, any | p));
            if all & ALPHA == ALPHA {
                continue;
            }
            opaque = false;
            if any & !ALPHA == 0 {
                continue;
            }
            if any & ALPHA == 0 {
                block.fill([0; 4]);
                continue;
            }
        }
        for pixel in block {
            if pixel[3] != 255 {
                opaque = false;
                *pixel = rgba8(pixel, encoding, alpha_type);
            }
        }
    }
    opaque
}

/// Store premultiplied linear light in the source's transfer function.
#[inline]
fn rgba8(rgba: &[u8; 4], encoding: ColorEncoding, alpha_type: ImageAlphaType) -> [u8; 4] {
    let [r, g, b, a] = *rgba;
    if a == 0 {
        return [0; 4];
    }
    match (encoding, alpha_type) {
        (ColorEncoding::Srgb, ImageAlphaType::Alpha) => {
            let row = &PREMUL_SRGB.as_chunks::<256>().0[a as usize];
            [row[r as usize], row[g as usize], row[b as usize], a]
        }
        (ColorEncoding::Srgb, ImageAlphaType::AlphaPremultiplied) => {
            let linear =
                PremulColor::<Srgb>::new(rgba.map(|v| f32::from(v) / 255.)).convert::<LinearSrgb>();
            AlphaColor::<LinearSrgb>::new(linear.components)
                .convert::<Srgb>()
                .components
                .map(|v| (v * 255.).round() as u8)
        }
        (ColorEncoding::Linear, ImageAlphaType::Alpha) => {
            let scale = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
            [scale(r), scale(g), scale(b), a]
        }
        (ColorEncoding::Linear, ImageAlphaType::AlphaPremultiplied) => *rgba,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retired_storage_ages_only_with_submissions_and_waits_for_readers() {
        use std::sync::Arc;
        let unique = |value: &Arc<u8>| Arc::strong_count(value) == 1;
        let mut retired = RetiredImages::default();
        retired.put(Arc::new(1), 0);
        retired.put(Arc::new(2), u8::MAX);
        let flight = Arc::new(3);
        retired.put(flight.clone(), 0);
        for _ in 0..1000 {
            retired.prune_cold(unique);
        }
        assert_eq!(retired.iter().count(), 3, "polling cannot age storage");
        retired.submitted();
        retired.prune_cold(unique);
        assert_eq!(retired.iter().count(), 3);
        retired.submitted();
        retired.prune_cold(unique);
        assert_eq!(retired.iter().map(|v| **v).collect::<Vec<_>>(), [2, 3]);
        for _ in 2..31 {
            retired.submitted();
            retired.prune_cold(unique);
        }
        assert_eq!(
            retired.iter().count(),
            2,
            "hot storage earns 32 submissions"
        );
        retired.submitted();
        retired.prune_cold(unique);
        assert_eq!(retired.iter().map(|v| **v).collect::<Vec<_>>(), [3]);
        drop(flight);
        retired.prune_cold(unique);
        assert_eq!(retired.iter().count(), 0);
    }
}
