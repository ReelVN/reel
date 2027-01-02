//! Bounded immutable geometry keyed by a live source recording.
use super::{GpuError, mesh};
use hashbrown::{Equivalent, HashMap, hash_map::EntryRef};
use reel_ui::{
    frame::{CommandOrigin, FrameDrawing, FrameGlyphRun, LocalId, RecordingSource},
    imaging::record::Geometry,
    kurbo::{Affine, Rect, Stroke},
    peniko::Fill,
};
use smallvec::SmallVec;
use std::{ops::Deref, sync::Arc};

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

type Id = (RecordingSource, LocalId);
#[derive(Hash)]
struct Key<'a>(&'a RecordingSource, LocalId);
impl Equivalent<Id> for Key<'_> {
    fn equivalent(&self, id: &Id) -> bool {
        self.0 == &id.0 && self.1 == id.1
    }
}

/// A live recording owns its local command identities. Only cache a projection
/// used twice without changing dependencies. Transient motion then needs no copy.
pub(crate) struct Cache<D, T>(HashMap<Id, (D, Option<T>)>);
impl<D, T> Default for Cache<D, T> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<D: PartialEq, T: StorageSize> Cache<D, T> {
    fn slot(
        &mut self,
        frame: &FrameDrawing,
        origin: CommandOrigin,
        dependency: D,
    ) -> Option<&mut Option<T>> {
        let (source, local) = frame.recording(origin)?;
        let full = self.0.len() >= 128;
        match self.0.entry_ref(&Key(source, local)) {
            EntryRef::Occupied(entry) => {
                let (previous, value) = entry.into_mut();
                if dependency == *previous {
                    return Some(value);
                }
                *previous = dependency;
                *value = None;
            }
            EntryRef::Vacant(entry) if !full => {
                entry.insert_with_key((source.clone(), local), (dependency, None));
            }
            _ => {}
        }
        None
    }
    pub fn begin_replay(&mut self) {
        self.0.retain(|(source, _), _| source.is_live());
    }
    pub fn clear(&mut self) {
        self.0 = HashMap::new();
    }
    pub fn bytes(&self) -> u64 {
        self.0
            .values()
            .filter_map(|(_, value)| value.as_ref())
            .map(StorageSize::bytes)
            .sum()
    }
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

#[derive(Default)]
pub(crate) struct Shapes {
    pub tessellators: mesh::Tessellators,
    projected: Cache<ShapeDependency, Arc<mesh::Mesh>>,
}
impl Shapes {
    pub fn begin_replay(&mut self) {
        self.projected.begin_replay();
    }
    pub fn clear(&mut self) {
        *self = Self::default();
    }
    pub fn bytes(&self) -> u64 {
        self.projected.bytes()
    }
    pub fn shape(
        &mut self,
        frame: &FrameDrawing,
        origin: CommandOrigin,
        geometry: (&Geometry, Fill, Option<&Stroke>),
        dependency: ShapeDependency,
        enabled: bool,
    ) -> Result<Reference, GpuError> {
        let slot = if enabled {
            self.projected.slot(frame, origin, dependency)
        } else {
            None
        };
        if let Some(Some(cached)) = &slot {
            return Ok(cached.clone().into());
        }
        let (shape, fill, stroke) = geometry;
        let mut mesh = self
            .tessellators
            .tessellate(shape, fill, stroke, origin.at)?;
        mesh.set_image_sampling(dependency.sampling);
        mesh::transform(
            &mut mesh,
            dependency.transform,
            dependency.size,
            dependency.uv,
            dependency.color,
            origin.at,
        )?;
        Ok(if let Some(slot) = slot {
            let shared = Arc::new(mesh);
            *slot = Some(shared.clone());
            shared.into()
        } else {
            mesh.into()
        })
    }
}

pub(crate) struct Tile<'a, P> {
    pub page: &'a P,
    pub extent: [u32; 2],
    pub origin: [u32; 2],
    pub size: [u32; 2],
    pub offset: [f64; 2],
}

type Segments<P> = SmallVec<[(Reference, P); 1]>;
impl<P: Clone + Deref, G: Clone + Deref> Cache<GlyphDependency, Glyphs<P, G>> {
    pub fn project(
        &mut self,
        (frame, origin): (&FrameDrawing, CommandOrigin),
        run: &FrameGlyphRun,
        dependency: GlyphDependency,
        residents: Option<&HashMap<u32, G>>,
        tile: impl Fn(&G) -> Option<Tile<'_, P>>,
        capture: bool,
    ) -> Result<Segments<P>, GpuError> {
        let slot = if capture {
            None
        } else {
            self.slot(frame, origin, dependency)
        };
        let glyph = |id: &u32| residents.and_then(|glyphs| glyphs.get(id));
        if let Some(Some(cached)) = &slot
            && cached
                .leases
                .iter()
                .all(|(id, old)| glyph(id).is_some_and(|current| std::ptr::eq(&**current, &**old)))
        {
            return Ok(cached
                .segments
                .iter()
                .map(|(mesh, page)| (mesh.clone().into(), page.clone()))
                .collect());
        }
        let GlyphDependency {
            transform,
            size,
            color,
            ..
        } = dependency;
        let density = super::glyph::raster_density(transform);
        let viewport = Rect::new(0., 0., f64::from(size[0]), f64::from(size[1]));
        let mut pages = SmallVec::<[(mesh::Mesh, P); 1]>::new();
        let mut lease_refs = SmallVec::<[(_, _); 32]>::new();
        for pos in &run.glyphs {
            let item = glyph(&pos.id).ok_or(GpuError::Unsupported {
                at: origin.at,
                record: "glyph missing from preparation",
            })?;
            if slot.is_some() {
                lease_refs.push((pos.id, item));
            }
            let Some(tile) = tile(item) else { continue };
            let bounds =
                super::glyph_plan::bitmap_bounds([pos.x, pos.y], tile.offset, tile.size, density);
            let visible = transform
                .transform_rect_bbox(bounds)
                .inflate(1., 1.)
                .intersect(viewport);
            if visible.width() <= 0. || visible.height() <= 0. {
                continue;
            }
            if pages
                .last()
                .is_none_or(|(_, page)| !std::ptr::eq(&**page, &**tile.page))
            {
                pages.push((mesh::Mesh::new(), tile.page.clone()));
            }
            let [x, y] = tile.origin.map(f64::from);
            let [w, h] = tile.size.map(f64::from);
            let [pw, ph] = tile.extent.map(f64::from);
            let uv = Rect::new(x / pw, y / ph, (x + w) / pw, (y + h) / ph);
            pages.last_mut().unwrap().0.quad(bounds, uv)?;
        }
        let mut segments = Vec::new();
        let mut result = Segments::new();
        for (mut mesh, page) in pages {
            mesh::transform_glyphs(&mut mesh, transform, size, color, origin.at)?;
            let reference = if slot.is_some() {
                let mesh = Arc::new(mesh);
                segments.push((mesh.clone(), page.clone()));
                mesh.into()
            } else {
                mesh.into()
            };
            result.push((reference, page));
        }
        if let Some(slot) = slot {
            lease_refs.sort_unstable_by_key(|(id, _)| *id);
            lease_refs.dedup_by_key(|(id, _)| *id);
            let leases = lease_refs
                .into_iter()
                .map(|(id, item)| (id, item.clone()))
                .collect();
            *slot = Some(Glyphs { segments, leases });
        }
        Ok(result)
    }
}
