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

const MAX_ENTRIES: usize = 1024;
const IDLE_REPLAY_LIMIT: u64 = 4;
const MAX_BYTES: u64 = 16 * 1024 * 1024;

struct Slot<D, T> {
    dependency: D,
    value: Option<T>,
    last_used: u64,
}

/// A live recording owns its local command identities. Only cache a projection
/// used twice without changing dependencies. Transient motion then needs no copy.
pub(crate) struct Cache<D, T> {
    entries: HashMap<Id, Slot<D, T>>,
    epoch: u64,
    max_entries: usize,
    max_bytes: u64,
    idle_limit: u64,
}

impl<D, T> Default for Cache<D, T> {
    fn default() -> Self {
        Self::with_limits(MAX_ENTRIES, MAX_BYTES, IDLE_REPLAY_LIMIT)
    }
}

impl<D, T> Cache<D, T> {
    fn with_limits(max_entries: usize, max_bytes: u64, idle_limit: u64) -> Self {
        Self {
            entries: HashMap::new(),
            epoch: 0,
            max_entries,
            max_bytes,
            idle_limit,
        }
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
        let epoch = self.epoch;
        let key = Key(source, local);
        if self.entries.contains_key(&key) {
            match self.entries.entry_ref(&key) {
                EntryRef::Occupied(mut entry) => {
                    let slot = entry.get_mut();
                    if dependency == slot.dependency {
                        slot.last_used = epoch;
                        return Some(&mut entry.into_mut().value);
                    }
                    if slot.value.is_none() {
                        // Repeatedly invalidated animated command: release its slot immediately.
                        entry.remove();
                    } else {
                        // One-time dependency change (e.g. resize): allow re-caching on next stable frame.
                        slot.dependency = dependency;
                        slot.value = None;
                        slot.last_used = epoch;
                    }
                    return None;
                }
                EntryRef::Vacant(_) => unreachable!(),
            }
        }

        if self.entries.len() < self.max_entries {
            self.entries.insert(
                (source.clone(), local),
                Slot {
                    dependency,
                    value: None,
                    last_used: epoch,
                },
            );
            return None;
        }

        // At capacity: evict one stale entry from an earlier epoch, preferring
        // unpopulated (`None`) slots first and oldest `last_used` second.
        // Never evict entries already used in the current epoch.
        let victim = self
            .entries
            .iter()
            .filter(|(_, slot)| slot.last_used != epoch)
            .max_by_key(|(_, slot)| (slot.value.is_none(), epoch.wrapping_sub(slot.last_used)))
            .map(|(id, _)| id.clone());
        if let Some(victim) = victim {
            self.entries.remove(&victim);
            self.entries.insert(
                (source.clone(), local),
                Slot {
                    dependency,
                    value: None,
                    last_used: epoch,
                },
            );
        }
        None
    }

    pub fn begin_replay(&mut self) {
        self.epoch = self.epoch.wrapping_add(1);
        let epoch = self.epoch;
        let idle_limit = self.idle_limit;
        self.entries
            .retain(|(source, _), slot| source.is_live() && epoch.wrapping_sub(slot.last_used) <= idle_limit);

        let mut total = self.bytes();
        if total > self.max_bytes {
            let mut populated: Vec<(u64, u64, Id)> = self
                .entries
                .iter()
                .filter_map(|(id, slot)| {
                    let bytes = slot.value.as_ref()?.bytes();
                    Some((epoch.wrapping_sub(slot.last_used), bytes, id.clone()))
                })
                .collect();
            // Evict oldest last_used first.
            populated.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
            for (_, bytes, id) in populated {
                if total <= self.max_bytes {
                    break;
                }
                if self.entries.remove(&id).is_some() {
                    total = total.saturating_sub(bytes);
                }
            }
        }
    }

    pub fn clear(&mut self) {
        self.entries = HashMap::new();
    }

    pub fn bytes(&self) -> u64 {
        self.entries
            .values()
            .filter_map(|slot| slot.value.as_ref())
            .map(StorageSize::bytes)
            .sum()
    }
}

impl StorageSize for Arc<mesh::Mesh> {
    fn bytes(&self) -> u64 {
        self.as_ref().bytes() as u64
    }
}
#[expect(
    clippy::large_enum_variant,
    reason = "Keep uncached quads inline in draw batches to avoid a heap allocation per mesh"
)]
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

#[cfg(test)]
mod tests {
    use super::*;
    use reel_ui::{
        app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
        bridge::PresentationBridge,
        core::{NewWidget, PaintCtx, PropertiesRef, Widget},
        frame::{FrameInfo, RenderFrame},
        imaging::Painter,
        kurbo::{Rect, Size},
        layout::Length,
        peniko::Color,
        resources::ResourceSnapshot,
    };

    struct RectWidget {
        count: usize,
    }

    impl Widget for RectWidget {
        type Action = ();
        fn register_children(&mut self, _ctx: &mut reel_ui::core::RegisterCtx<'_>) {}
        fn measure(
            &mut self,
            _ctx: &mut reel_ui::core::MeasureCtx<'_>,
            _props: &PropertiesRef<'_>,
            _axis: reel_ui::kurbo::Axis,
            _len_req: reel_ui::layout::LenReq,
            _cross_length: Option<Length>,
        ) -> Length {
            Length::const_px(100.)
        }
        fn layout(
            &mut self,
            _ctx: &mut reel_ui::core::LayoutCtx<'_>,
            _props: &PropertiesRef<'_>,
            _size: Size,
        ) {
        }
        fn paint(
            &mut self,
            _ctx: &mut PaintCtx<'_>,
            _props: &PropertiesRef<'_>,
            painter: &mut Painter<'_>,
        ) {
            for i in 0..self.count {
                let x = (i % 16) as f64 * 4.;
                let y = (i / 16) as f64 * 4.;
                painter.fill_rect(Rect::new(x, y, x + 3., y + 3.), Color::WHITE);
            }
        }
        fn accessibility_role(&self) -> reel_ui::accesskit::Role {
            reel_ui::accesskit::Role::GenericContainer
        }
        fn accessibility(
            &mut self,
            _ctx: &mut reel_ui::core::AccessCtx<'_>,
            _props: &PropertiesRef<'_>,
            _node: &mut reel_ui::accesskit::Node,
        ) {
        }
        fn children_ids(&self) -> reel_ui::core::ChildrenIds {
            Default::default()
        }
    }

    fn build_rect_frame(count: usize) -> (PresentationBridge, RenderFrame) {
        let root = RenderRoot::new(
            NewWidget::new(RectWidget { count }),
            |_| {},
            RenderRootOptions {
                default_properties: std::sync::Arc::new(reel_ui::core::DefaultProperties::new()),
                use_system_fonts: false,
                size_policy: WindowSizePolicy::User,
                size: reel_ui::dpi::PhysicalSize::new(200, 200),
                scale_factor: 1.0,
                default_font: None,
            },
        );
        let mut bridge = PresentationBridge::new(root, reel_core::identity::SurfaceEpoch(1), 4);
        let recorded = bridge.record(reel_core::identity::FrameId(1)).unwrap();
        let frame = recorded
            .compile(
                ResourceSnapshot::capture(std::iter::empty()).unwrap(),
                FrameInfo {
                    logical_size: [200., 200.],
                    physical_size: [200, 200],
                },
                &[],
            )
            .unwrap();
        (bridge, frame)
    }

    struct SizedVal(u64);
    impl StorageSize for SizedVal {
        fn bytes(&self) -> u64 {
            self.0
        }
    }

    #[test]
    fn caches_256_static_entries_after_two_hit_admission() {
        let (_bridge, frame) = build_rect_frame(256);
        let drawing = frame.drawing();
        let origins: Vec<CommandOrigin> = drawing
            .commands()
            .iter()
            .filter(|cmd| drawing.recording(cmd.origin).is_some())
            .map(|cmd| cmd.origin)
            .collect();
        assert_eq!(origins.len(), 256);

        let mut cache = Cache::<u32, SizedVal>::default();
        // Frame 1: first-hit admission inserts unpopulated slots.
        cache.begin_replay();
        for &origin in &origins {
            assert!(cache.slot(drawing, origin, 1).is_none());
        }
        assert_eq!(cache.entries.len(), 256);

        // Frame 2: second-hit populates all 256 entries.
        cache.begin_replay();
        for &origin in &origins {
            let slot = cache.slot(drawing, origin, 1).expect("admitted slot");
            assert!(slot.is_none());
            *slot = Some(SizedVal(64));
        }
        assert_eq!(cache.bytes(), 256 * 64);

        // Frame 3: all 256 entries hit.
        cache.begin_replay();
        for &origin in &origins {
            let slot = cache.slot(drawing, origin, 1).expect("cached slot");
            assert_eq!(slot.as_ref().unwrap().0, 64);
        }
    }

    #[test]
    fn animated_entries_release_slot_and_one_time_change_recaches() {
        let (_bridge, frame) = build_rect_frame(2);
        let drawing = frame.drawing();
        let origins: Vec<CommandOrigin> = drawing
            .commands()
            .iter()
            .filter(|cmd| drawing.recording(cmd.origin).is_some())
            .map(|cmd| cmd.origin)
            .collect();
        let animated = origins[0];
        let resized = origins[1];

        let mut cache = Cache::<u32, SizedVal>::default();
        // Frame 1: admit both.
        cache.begin_replay();
        assert!(cache.slot(drawing, animated, 1).is_none());
        assert!(cache.slot(drawing, resized, 10).is_none());
        assert_eq!(cache.entries.len(), 2);

        // Frame 2: animated changes dependency while unpopulated -> removed immediately!
        // resized stays stable -> populated.
        cache.begin_replay();
        assert!(cache.slot(drawing, animated, 2).is_none());
        assert_eq!(cache.entries.len(), 1);
        *cache.slot(drawing, resized, 10).unwrap() = Some(SizedVal(100));

        // Frame 3: resized changes dependency once -> stays as (new_dep, None).
        cache.begin_replay();
        assert!(cache.slot(drawing, resized, 20).is_none());
        assert_eq!(cache.entries.len(), 1);
        assert_eq!(cache.bytes(), 0);

        // Frame 4: resized is stable at 20 -> re-caches cleanly.
        cache.begin_replay();
        let slot = cache.slot(drawing, resized, 20).unwrap();
        assert!(slot.is_none());
        *slot = Some(SizedVal(120));
        assert_eq!(cache.bytes(), 120);
    }

    #[test]
    fn live_eviction_prefers_none_then_oldest_and_never_thrashes_current_epoch() {
        let (_bridge, frame) = build_rect_frame(5);
        let drawing = frame.drawing();
        let origins: Vec<CommandOrigin> = drawing
            .commands()
            .iter()
            .filter(|cmd| drawing.recording(cmd.origin).is_some())
            .map(|cmd| cmd.origin)
            .collect();

        let mut cache = Cache::<u32, SizedVal>::with_limits(2, u64::MAX, 10);
        // Epoch 1: admit origins[0] (populated) and origins[1] (unpopulated).
        cache.begin_replay();
        assert!(cache.slot(drawing, origins[0], 1).is_none());
        assert!(cache.slot(drawing, origins[1], 1).is_none());
        // Populate origins[0] in epoch 1.
        *cache.slot(drawing, origins[0], 1).unwrap() = Some(SizedVal(50));

        // Epoch 2: insert origins[2] -> must evict unpopulated origins[1], keeping origins[0].
        cache.begin_replay();
        assert!(cache.slot(drawing, origins[2], 1).is_none());
        assert_eq!(cache.entries.len(), 2);
        assert!(cache.slot(drawing, origins[0], 1).unwrap().is_some());

        // Now both origins[0] and origins[2] have last_used == epoch (2).
        // Inserting origins[3] in epoch 2 must skip without thrashing current-epoch entries.
        assert!(cache.slot(drawing, origins[3], 1).is_none());
        assert_eq!(cache.entries.len(), 2);
        assert!(cache.slot(drawing, origins[0], 1).unwrap().is_some());
        assert!(cache.slot(drawing, origins[2], 1).is_some());

        // Epoch 3: touch origins[2] so origins[0] is older; inserting origins[4] evicts origins[0].
        cache.begin_replay();
        *cache.slot(drawing, origins[2], 1).unwrap() = Some(SizedVal(60));
        assert!(cache.slot(drawing, origins[4], 1).is_none());
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(cache.bytes(), 60);
    }

    #[test]
    fn begin_replay_prunes_idle_entries_and_enforces_byte_budget() {
        let (_bridge, frame) = build_rect_frame(3);
        let drawing = frame.drawing();
        let origins: Vec<CommandOrigin> = drawing
            .commands()
            .iter()
            .filter(|cmd| drawing.recording(cmd.origin).is_some())
            .map(|cmd| cmd.origin)
            .collect();

        // Idle pruning test (idle_limit = 2)
        let mut cache = Cache::<u32, SizedVal>::with_limits(16, u64::MAX, 2);
        cache.begin_replay(); // epoch 1
        assert!(cache.slot(drawing, origins[0], 1).is_none());
        cache.begin_replay(); // epoch 2 (age 1 <= 2)
        assert_eq!(cache.entries.len(), 1);
        cache.begin_replay(); // epoch 3 (age 2 <= 2)
        assert_eq!(cache.entries.len(), 1);
        cache.begin_replay(); // epoch 4 (age 3 > 2 -> pruned)
        assert_eq!(cache.entries.len(), 0);

        // Byte budget eviction test (max_bytes = 100)
        let mut cache = Cache::<u32, SizedVal>::with_limits(16, 100, 10);
        cache.begin_replay(); // epoch 1
        assert!(cache.slot(drawing, origins[0], 1).is_none());
        *cache.slot(drawing, origins[0], 1).unwrap() = Some(SizedVal(60));
        cache.begin_replay(); // epoch 2
        assert!(cache.slot(drawing, origins[1], 1).is_none());
        *cache.slot(drawing, origins[1], 1).unwrap() = Some(SizedVal(60));
        assert_eq!(cache.bytes(), 120);

        // Next begin_replay evicts oldest (origins[0]) so bytes <= 100.
        cache.begin_replay(); // epoch 3
        assert_eq!(cache.bytes(), 60);
        assert!(cache.slot(drawing, origins[1], 1).unwrap().is_some());
    }
}
