//! Bounded immutable geometry keyed by a live source recording.
use super::{GpuError, mesh};
use hashbrown::HashTable;
use reel_ui::frame::{CommandOrigin, FrameDrawing, LocalId, RecordingSource};
use reel_ui::{
    imaging::record::Geometry,
    kurbo::{Affine, RoundedRect, Stroke},
    peniko::Fill,
};
use std::hash::{BuildHasher, BuildHasherDefault, DefaultHasher};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct ShapeDependency {
    pub transform: Affine,
    pub size: [u32; 2],
    pub uv: Affine,
    pub color: [f32; 4],
    pub sampling: mesh::ImageSampling,
}

#[derive(Clone, Copy, PartialEq)]
pub(crate) struct GlyphDependency {
    pub transform: Affine,
    pub size: [u32; 2],
    pub color: [f32; 4],
    pub font: reel_ui::resources::ResourceHandle,
}

pub(crate) struct Glyphs<P, G> {
    pub segments: Vec<(Arc<mesh::Mesh>, P)>,
    pub leases: Vec<(u32, G)>,
}
pub(crate) trait StorageSize {
    fn bytes(&self) -> u64;
}
impl<P, G> StorageSize for Glyphs<P, G> {
    fn bytes(&self) -> u64 {
        (self.segments.capacity() * size_of::<(Arc<mesh::Mesh>, P)>()
            + self.leases.capacity() * size_of::<(u32, G)>()) as u64
            + self
                .segments
                .iter()
                .map(|(mesh, _)| mesh.bytes())
                .sum::<u64>()
    }
}
impl<P: Clone, G: Clone> Glyphs<P, G> {
    pub fn new() -> Self {
        Self {
            segments: Vec::new(),
            leases: Vec::new(),
        }
    }
    pub fn lease(capture: &mut Option<Self>, id: u32, glyph: &G) {
        if let Some(value) = capture
            && let Err(index) = value.leases.binary_search_by_key(&id, |(id, _)| *id)
        {
            value.leases.insert(index, (id, glyph.clone()));
        }
    }
    pub fn capture(capture: &mut Option<Self>, mesh: mesh::Mesh, page: &P) -> Reference {
        let Some(value) = capture else {
            return mesh.into();
        };
        let shared = share(mesh);
        value.segments.push((shared.clone(), page.clone()));
        shared.into()
    }
}

/// A payload keeps any atlas allocation leases referenced by its vertices alive.
pub(crate) struct Entry<D, T> {
    source: RecordingSource,
    local: LocalId,
    hash: u64,
    dependency: D,
    value: Option<T>,
}
impl<D, T> Entry<D, T> {
    pub fn value(&self) -> &T {
        self.value
            .as_ref()
            .expect("cache lookup returns resident payloads")
    }
}
pub(crate) struct Cache<D, T> {
    entries: [Option<Arc<Entry<D, T>>>; 128],
    index: HashTable<u8>,
    next: usize,
    lookup: usize,
    located: Option<usize>,
    high_water: usize,
}
impl<D, T> Default for Cache<D, T> {
    fn default() -> Self {
        Self {
            entries: std::array::from_fn(|_| None),
            index: HashTable::new(),
            next: 0,
            lookup: 0,
            located: None,
            high_water: 0,
        }
    }
}

fn recording_hash(source: &RecordingSource, local: LocalId) -> u64 {
    BuildHasherDefault::<DefaultHasher>::default().hash_one((source, local))
}

fn remove_index(index: &mut HashTable<u8>, hash: u64, slot: u8) {
    index
        .find_entry(hash, |&candidate| candidate == slot)
        .expect("resident geometry has an index slot")
        .remove();
}

impl<D: PartialEq + Clone, T: StorageSize> Cache<D, T> {
    // Replay visits recordings in order even when their transforms change.
    // Keep the ordered cursor for the common case, and probe the bounded
    // index when recordings are reordered or a new one appears mid-frame.
    fn locate(&mut self, source: &RecordingSource, local: LocalId) -> Option<usize> {
        let matches = |index: usize| {
            self.entries[index]
                .as_ref()
                .is_some_and(|entry| entry.source == *source && entry.local == local)
        };
        let index = if matches(self.lookup) {
            Some(self.lookup)
        } else {
            self.located.filter(|&index| matches(index)).or_else(|| {
                self.index
                    .find(recording_hash(source, local), |&slot| matches(slot.into()))
                    .map(|&slot| usize::from(slot))
            })
        };
        self.located = index;
        if let Some(index) = index {
            self.lookup = (index + 1) % self.entries.len();
        }
        index
    }
    /// Repeatedly changing projections retain one small candidate, not a fresh
    /// geometry copy every frame. Only a repeated dependency admits the payload.
    pub fn observe(&mut self, frame: &FrameDrawing, origin: CommandOrigin, dependency: &D) -> bool {
        let Some((source, local)) = frame.recording(origin) else {
            return false;
        };
        if self
            .locate(source, local)
            .is_some_and(|index| self.entries[index].as_ref().unwrap().dependency == *dependency)
        {
            return true;
        }
        self.store(frame, origin, dependency.clone(), None);
        false
    }
    pub fn get(
        &mut self,
        frame: &FrameDrawing,
        origin: CommandOrigin,
        dependency: &D,
    ) -> Option<Arc<Entry<D, T>>> {
        let Some((source, local)) = frame.recording(origin) else {
            self.begin_replay();
            return None;
        };
        let index = self.locate(source, local)?;
        let entry = self.entries[index].as_ref().unwrap();
        (entry.dependency == *dependency && entry.value.is_some()).then(|| entry.clone())
    }
    /// Retire expired recordings once before replay, including entries outside
    /// the next draw's search prefix. Frame/flight references keep their payloads.
    pub(crate) fn begin_replay(&mut self) {
        for (slot, entry) in self.entries[..self.high_water].iter_mut().enumerate() {
            if let Some(current) = entry.as_ref()
                && !current.source.is_live()
            {
                remove_index(&mut self.index, current.hash, slot as u8);
                *entry = None;
            }
        }
        while self.high_water != 0 && self.entries[self.high_water - 1].is_none() {
            self.high_water -= 1;
        }
        if self.index.is_empty() {
            self.index = HashTable::new();
        }
        self.lookup = 0;
        self.located = None;
    }

    pub fn insert(&mut self, frame: &FrameDrawing, origin: CommandOrigin, dependency: D, value: T) {
        self.store(frame, origin, dependency, Some(value));
    }
    fn store(
        &mut self,
        frame: &FrameDrawing,
        origin: CommandOrigin,
        dependency: D,
        value: Option<T>,
    ) {
        let Some((source, local)) = frame.recording(origin) else {
            return;
        };
        let existing = self.locate(source, local);
        if let Some(index) = existing
            && let Some(entry) = self.entries[index].as_mut()
            && let Some(entry) = Arc::get_mut(entry)
        {
            entry.dependency = dependency;
            entry.value = value;
            return;
        }
        let index = existing.unwrap_or(self.next);
        let hash = recording_hash(source, local);
        let new_slot = if existing.is_none() {
            let entries = &self.entries;
            let slot = index as u8;
            if let Some(old) = &entries[index] {
                remove_index(&mut self.index, old.hash, slot);
            }
            Some(slot)
        } else {
            None
        };
        self.high_water = self.high_water.max(index + 1);
        self.entries[index] = Some(Arc::new(Entry {
            source: source.clone(),
            local,
            hash,
            dependency,
            value,
        }));
        if let Some(slot) = new_slot {
            let entries = &self.entries;
            self.index.insert_unique(hash, slot, |&slot| {
                entries[usize::from(slot)].as_ref().unwrap().hash
            });
        }
        self.located = Some(index);
        self.lookup = (index + 1) % self.entries.len();
        if index == self.next {
            self.next = (self.next + 1) % self.entries.len();
        }
    }
    pub fn clear(&mut self) {
        self.entries.fill_with(|| None);
        self.index = HashTable::new();
        self.next = 0;
        self.lookup = 0;
        self.located = None;
        self.high_water = 0;
    }
    pub fn bytes(&self) -> u64 {
        self.entries
            .iter()
            .flatten()
            .map(|entry| entry.value.as_ref().map_or(0, StorageSize::bytes))
            .sum()
    }
}
fn share(mut mesh: mesh::Mesh) -> Arc<mesh::Mesh> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    mesh.identity = Some(NEXT.fetch_add(1, Ordering::Relaxed));
    Arc::new(mesh)
}
impl StorageSize for Arc<mesh::Mesh> {
    fn bytes(&self) -> u64 {
        self.as_ref().bytes() as u64
    }
}
pub(crate) enum Reference {
    Owned(mesh::Mesh),
    Shared(Arc<mesh::Mesh>),
}
impl From<mesh::Mesh> for Reference {
    fn from(mesh: mesh::Mesh) -> Self {
        Self::Owned(mesh)
    }
}
impl From<Arc<mesh::Mesh>> for Reference {
    fn from(mesh: Arc<mesh::Mesh>) -> Self {
        Self::Shared(mesh)
    }
}
impl std::ops::Deref for Reference {
    type Target = mesh::Mesh;
    fn deref(&self) -> &Self::Target {
        match self {
            Self::Owned(m) => m,
            Self::Shared(m) => m,
        }
    }
}

// Moving controls keep the same local outline even when the projected mesh
// changes every frame. Only repeated rounded fills merit a local copy.
struct RoundedFill {
    rect: RoundedRect,
    rule: Fill,
    template: Option<Triangles>,
    used: bool,
}

struct Triangles {
    positions: Box<[[f32; 2]]>,
    indices: Box<[u32]>,
}

impl Triangles {
    fn copy(mesh: &mesh::Mesh) -> Self {
        Self {
            positions: mesh.vertices.iter().map(|v| v.position).collect(),
            indices: mesh.indices.as_slice().into(),
        }
    }
}

#[derive(Default)]
pub(crate) struct Shapes {
    pub tessellators: mesh::Tessellators,
    projected: Cache<ShapeDependency, Arc<mesh::Mesh>>,
    rounded: smallvec::SmallVec<[RoundedFill; 4]>,
}

impl Shapes {
    pub fn begin_replay(&mut self) {
        self.projected.begin_replay();
        // Discard outlines that did not appear in the preceding replay.
        self.rounded.retain(|fill| std::mem::take(&mut fill.used));
    }

    pub fn clear(&mut self) {
        self.projected.clear();
        self.rounded.clear();
        self.tessellators = Default::default();
    }

    pub fn bytes(&self) -> u64 {
        let local: u64 = self
            .rounded
            .iter()
            .filter_map(|fill| fill.template.as_ref())
            .map(|template| {
                (size_of_val(&*template.positions) + size_of_val(&*template.indices)) as u64
            })
            .sum();
        self.projected.bytes() + local
    }

    fn rounded_fill(
        rounded: &mut smallvec::SmallVec<[RoundedFill; 4]>,
        rect: RoundedRect,
        rule: Fill,
    ) -> Option<&mut RoundedFill> {
        if let Some(index) = rounded
            .iter()
            .position(|fill| fill.rect == rect && fill.rule == rule)
        {
            let fill = &mut rounded[index];
            fill.used = true;
            return Some(fill);
        }
        if rounded.len() < rounded.inline_size() {
            rounded.push(RoundedFill {
                rect,
                rule,
                template: None,
                used: true,
            });
        }
        None
    }

    pub fn shape(
        &mut self,
        frame: &FrameDrawing,
        origin: CommandOrigin,
        geometry: (&Geometry, Fill, Option<&Stroke>),
        dependency: ShapeDependency,
        enabled: bool,
    ) -> Result<Reference, GpuError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::GeometryPrepare);
        if let Some(cached) = self.projected.get(frame, origin, &dependency) {
            return Ok(cached.value().clone().into());
        }
        let cache_projection = enabled && self.projected.observe(frame, origin, &dependency);
        let (shape, fill, stroke) = geometry;
        let repeated = match (shape, stroke) {
            (Geometry::RoundedRect(rect), None) if enabled && frame.recording(origin).is_some() => {
                Self::rounded_fill(&mut self.rounded, *rect, fill)
            }
            _ => None,
        };
        let template = repeated.as_ref().and_then(|fill| fill.template.as_ref());
        let mut mesh = if let Some(template) = template {
            mesh::Mesh::from_fill(&template.positions, &template.indices)
        } else {
            let mesh = self
                .tessellators
                .tessellate(shape, fill, stroke, origin.at)?;
            if !cache_projection && let Some(slot) = repeated {
                slot.template = Some(Triangles::copy(&mesh));
            }
            mesh
        };
        mesh.set_image_sampling(dependency.sampling);
        mesh::transform(
            &mut mesh,
            dependency.transform,
            dependency.size,
            dependency.uv,
            dependency.color,
            origin.at,
        )?;
        if cache_projection {
            let cached = share(mesh);
            self.projected
                .insert(frame, origin, dependency, cached.clone());
            return Ok(cached.into());
        }
        Ok(mesh.into())
    }
}
