//! Submitted glyphs share atlas pages. An allocation remains occupied until its
//! last prepared, in-flight or cache reference goes away, including aborted frames.
use super::{Gpu, GpuError, glyph};
use crate::common::glyph_key::CachedRun;
use guillotiere::{AllocId, AtlasAllocator, size2};
use hashbrown::{HashMap, HashSet};
use reel_core::budget::{BudgetPool, Domain};
use reel_ui::{
    frame::{CommandOrigin, FrameDrawing, FrameGlyphRun, InkBounds, LocalId, RecordingSource},
    resources::ResourceWeak,
};
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicU64, Ordering},
};

mod upload;

pub(super) use crate::common::glyph_key::RunKey;
pub(super) struct Page {
    pub view: wgpu::TextureView,
    pub(super) bindings: super::bindings::Bindings,
    texture: wgpu::Texture,
    allocator: Mutex<AtlasAllocator>,
    pub size: [u32; 2],
    pool: BudgetPool,
}
impl Drop for Page {
    fn drop(&mut self) {
        self.bindings.retire(&self.view);
        self.pool.release(
            Domain::Texture,
            u64::from(self.size[0]) * u64::from(self.size[1]),
        )
    }
}
pub(super) enum Glyph {
    Empty,
    Image {
        page: Arc<Page>,
        allocation: AllocId,
        origin: [u32; 2],
        size: [u32; 2],
        offset: [f64; 2],
    },
}
impl Drop for Glyph {
    fn drop(&mut self) {
        if let Self::Image {
            page, allocation, ..
        } = self
        {
            page.allocator.lock().unwrap().deallocate(*allocation);
        }
    }
}
#[derive(Clone, PartialEq, Eq, Hash)]
struct PreparedRunKey {
    source: RecordingSource,
    local: LocalId,
    density_bits: u64,
}

struct CachedPreparedRun {
    generation: u64,
    run_key: RunKey,
    glyphs: Arc<[(u32, Weak<Glyph>)]>,
    ink: Option<InkBounds>,
}

#[derive(Default)]
pub(super) struct GlyphCache {
    entries: Mutex<HashMap<RunKey, CachedRun<Arc<Glyph>>>>,
    pages: Mutex<Vec<Weak<Page>>>,
    raster: glyph::Rasterizers,
    atlas_generation: AtomicU64,
    prepared_runs: Mutex<HashMap<PreparedRunKey, CachedPreparedRun>>,
}
#[derive(Default)]
pub(super) struct FrameGlyphs {
    pub entries: HashMap<RunKey, FrameRun>,
}

#[derive(Default)]
pub(super) struct FrameRun {
    pub glyphs: HashMap<u32, Arc<Glyph>>,
    // Only newly rasterized glyphs need publishing after the encoder is submitted.
    pending: Option<Pending>,
}

struct Pending {
    source: ResourceWeak,
    ids: Vec<u32>,
}

/// Glyph resource preparation needs no quality tier, pipelines or render target.
pub(super) struct Preparation<'a> {
    pub gpu: &'a Gpu,
    pub encoder: &'a mut wgpu::CommandEncoder,
    pub cache: &'a GlyphCache,
    pub frame: &'a mut FrameGlyphs,
    pub budgets: &'a BudgetPool,
    pub images: &'a super::image_cache::ImageCache,
    pub uploads: crate::common::glyph_upload::Batch<Arc<Glyph>>,
}
impl crate::common::glyph_plan::Prepare for Preparation<'_> {
    fn finish(&mut self) -> Result<(), GpuError> {
        upload::flush(self.gpu, self.encoder, &mut self.uploads)
    }

    fn run(
        &mut self,
        drawing: &FrameDrawing,
        run: &FrameGlyphRun,
        density: f64,
        origin: CommandOrigin,
        measure_ink: bool,
    ) -> Result<InkBounds, GpuError> {
        let density_bits = density.to_bits();
        let recording = drawing.recording(origin);
        let generation = self.cache.atlas_generation.load(Ordering::Relaxed);
        if let Some((source, local)) = recording {
            let prep_key = PreparedRunKey {
                source: source.clone(),
                local,
                density_bits,
            };
            let hit = {
                let prepared = self.cache.prepared_runs.lock().unwrap();
                prepared
                    .get(&prep_key)
                    .filter(|entry| entry.generation == generation)
                    .map(|entry| (entry.run_key.clone(), entry.glyphs.clone(), entry.ink))
            };
            if let Some((run_key, weak_glyphs, cached_ink)) = hit {
                let mut upgraded =
                    smallvec::SmallVec::<[(u32, Arc<Glyph>); 32]>::with_capacity(weak_glyphs.len());
                let mut all_live = true;
                for (id, weak) in weak_glyphs.iter() {
                    if let Some(glyph) = weak.upgrade() {
                        upgraded.push((*id, glyph));
                    } else {
                        all_live = false;
                        break;
                    }
                }
                if all_live {
                    let frame = self.frame.entries.entry(run_key).or_default();
                    for (id, glyph) in upgraded {
                        frame.glyphs.entry(id).or_insert(glyph);
                    }
                    if !measure_ink {
                        return Ok(InkBounds::Empty);
                    }
                    if let Some(ink) = cached_ink {
                        return Ok(ink);
                    }
                    let mut ink = InkBounds::Empty;
                    for position in &run.glyphs {
                        let glyph = &frame.glyphs[&position.id];
                        if let Glyph::Image { offset, size, .. } = glyph.as_ref() {
                            ink = crate::common::glyph_plan::union(
                                ink,
                                InkBounds::Rect(crate::common::glyph_plan::bitmap_bounds(
                                    [position.x, position.y],
                                    *offset,
                                    *size,
                                    density,
                                )),
                            );
                        }
                    }
                    if let Some(entry) = self.cache.prepared_runs.lock().unwrap().get_mut(&prep_key)
                    {
                        entry.ink = Some(ink);
                    }
                    return Ok(ink);
                }
            }
        }
        let at = origin.at;
        let key = RunKey::new(run, density);
        let mut ink = InkBounds::Empty;
        let frame = self.frame.entries.entry_ref(&key).or_default();
        if let Some(first) = run
            .glyphs
            .iter()
            .position(|p| !frame.glyphs.contains_key(&p.id))
        {
            let mut missing = smallvec::SmallVec::<[(u32, usize); 32]>::new();
            {
                let entries = self.cache.entries.lock().unwrap();
                let cached = entries.get(&key);
                // Keep short runs allocation-free. For long runs, avoid a
                // growing linear search per missing glyph under the cache lock.
                let mut pending = HashSet::new();
                for (index, position) in run.glyphs.iter().enumerate().skip(first) {
                    let id = position.id;
                    if frame.glyphs.contains_key(&id) {
                        continue;
                    }
                    if let Some(glyph) = cached.and_then(|run| run.glyphs.get(&id)) {
                        frame.glyphs.insert(id, glyph.clone());
                        continue;
                    }
                    let first_miss = if run.glyphs.len() - first <= 32 {
                        !missing.iter().any(|(pending, _)| *pending == id)
                    } else {
                        pending.insert(id)
                    };
                    if first_miss {
                        missing.push((id, index));
                    }
                }
            }
            if !missing.is_empty() {
                let raster = glyph::RasterRun::new(drawing, run, density, at)?;
                for chunk in missing.chunks(32) {
                    self.prepare_missing(&raster, &key, chunk)?;
                }
            }
        }
        let frame = self.frame.entries.get(&key).unwrap();
        if measure_ink {
            for position in &run.glyphs {
                let glyph = &frame.glyphs[&position.id];
                if let Glyph::Image { offset, size, .. } = glyph.as_ref() {
                    ink = crate::common::glyph_plan::union(
                        ink,
                        InkBounds::Rect(crate::common::glyph_plan::bitmap_bounds(
                            [position.x, position.y],
                            *offset,
                            *size,
                            density,
                        )),
                    );
                }
            }
        }
        if let Some((source, local)) = recording {
            let mut seen_ids = HashSet::new();
            let mut weak_glyphs: Vec<(u32, Weak<Glyph>)> = Vec::new();
            for position in &run.glyphs {
                if seen_ids.insert(position.id)
                    && let Some(glyph) = frame.glyphs.get(&position.id)
                {
                    weak_glyphs.push((position.id, Arc::downgrade(glyph)));
                }
            }
            let gen_now = self.cache.atlas_generation.load(Ordering::Relaxed);
            let mut prepared = self.cache.prepared_runs.lock().unwrap();
            if prepared.len() >= 512 {
                prepared.retain(|k, _| k.source.is_live());
            }
            prepared.insert(
                PreparedRunKey {
                    source: source.clone(),
                    local,
                    density_bits,
                },
                CachedPreparedRun {
                    generation: gen_now,
                    run_key: key,
                    glyphs: Arc::from(weak_glyphs),
                    ink: measure_ink.then_some(ink),
                },
            );
        }
        Ok(ink)
    }
}

impl Preparation<'_> {
    fn prepare_missing(
        &mut self,
        raster: &glyph::RasterRun<'_>,
        key: &RunKey,
        missing: &[(u32, usize)],
    ) -> Result<(), GpuError> {
        let indices: smallvec::SmallVec<[usize; 32]> =
            missing.iter().map(|(_, index)| *index).collect();
        let bitmaps = raster.batch(
            &self.cache.raster,
            &indices,
            self.gpu
                .device
                .limits()
                .max_texture_dimension_2d
                .saturating_sub(2),
        );
        let frame = self.frame.entries.get_mut(key).unwrap();
        let pending = frame.pending.get_or_insert_with(|| Pending {
            source: raster.source.downgrade(),
            ids: Vec::with_capacity(missing.len()),
        });
        for (&(id, _), bitmap) in missing.iter().zip(bitmaps) {
            let glyph = self.cache.upload(
                self.gpu,
                self.encoder,
                bitmap?,
                self.budgets,
                self.images,
                &mut self.uploads,
            )?;
            frame.glyphs.insert(id, glyph);
            pending.ids.push(id);
        }
        Ok(())
    }
}

impl GlyphCache {
    pub(super) fn prune_idle(&self) {
        let mut evicted_glyphs = Vec::new();
        let mut evicted_runs = Vec::new();
        {
            let mut entries = self.entries.lock().unwrap();
            for run in entries.values_mut() {
                evicted_glyphs.extend(
                    run.glyphs
                        .extract_if(|_, glyph| Arc::strong_count(glyph) == 1)
                        .map(|(_, glyph)| glyph),
                );
            }
            evicted_runs.extend(
                entries
                    .extract_if(|_, run| run.glyphs.is_empty())
                    .map(|(_, run)| run),
            );
        }
        if !evicted_glyphs.is_empty() || !evicted_runs.is_empty() {
            self.atlas_generation.fetch_add(1, Ordering::Relaxed);
        }
        self.prepared_runs
            .lock()
            .unwrap()
            .retain(|k, _| k.source.is_live());
        drop(evicted_glyphs);
        drop(evicted_runs);
    }
    pub fn publish(&self, frame: &mut FrameGlyphs) {
        for (key, run) in &mut frame.entries {
            let Some(pending) = run.pending.take() else {
                continue;
            };
            let mut entries = self.entries.lock().unwrap();
            if !pending.source.is_released() {
                let cached = entries
                    .entry_ref(key)
                    .or_insert_with(|| CachedRun::new(pending.source));
                for id in pending.ids {
                    cached.glyphs.insert(id, run.glyphs[&id].clone());
                }
            }
        }
    }
    pub fn prune(&self) {
        let evicted: Vec<_> = {
            let mut entries = self.entries.lock().unwrap();
            entries
                .extract_if(|_, run| run.source.is_released())
                .map(|(_, run)| run)
                .collect()
        };
        if !evicted.is_empty() {
            self.atlas_generation.fetch_add(1, Ordering::Relaxed);
        }
        self.prepared_runs
            .lock()
            .unwrap()
            .retain(|k, _| k.source.is_live());
        drop(evicted);
    }
    pub fn make_room(&self, pool: &BudgetPool, cost: u64) {
        if cost > pool.available(Domain::Texture) {
            let mut evicted = false;
            self.entries.lock().unwrap().retain(|_, run| {
                let keep = run.retain(|glyph| {
                    let keep_glyph =
                        cost <= pool.available(Domain::Texture) || Arc::strong_count(glyph) > 1;
                    if !keep_glyph {
                        evicted = true;
                    }
                    keep_glyph
                });
                if !keep {
                    evicted = true;
                }
                keep
            });
            if evicted {
                self.atlas_generation.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    pub fn upload(
        &self,
        gpu: &Gpu,
        encoder: &mut wgpu::CommandEncoder,
        bitmap: Option<glyph::GlyphBitmap>,
        budgets: &BudgetPool,
        images: &super::image_cache::ImageCache,
        uploads: &mut crate::common::glyph_upload::Batch<Arc<Glyph>>,
    ) -> Result<Arc<Glyph>, GpuError> {
        let max = gpu.device.limits().max_texture_dimension_2d;
        let Some(bitmap) = bitmap else {
            return Ok(Arc::new(Glyph::Empty));
        };
        let requested = size2(bitmap.size[0] as i32 + 2, bitmap.size[1] as i32 + 2);
        let mut pages = self.pages.lock().unwrap();
        pages.retain(|page| page.strong_count() != 0);
        let found = pages.iter().filter_map(Weak::upgrade).find_map(|page| {
            let allocation = page.allocator.lock().unwrap().allocate(requested)?;
            Some((page, allocation))
        });
        let (page, allocation) = if let Some(found) = found {
            found
        } else {
            let size = [
                512.min(max).max(requested.width as u32),
                512.min(max).max(requested.height as u32),
            ];
            let bytes = u64::from(size[0]) * u64::from(size[1]);
            images.make_room(budgets, bytes);
            self.make_room(budgets, bytes);
            crate::common::image_plan::check_residency(bytes, gpu.limits.resource_bytes)?;
            super::resources::reserve_texture(budgets, bytes)?;
            let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("shared glyph atlas"),
                size: wgpu::Extent3d {
                    width: size[0],
                    height: size[1],
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::R8Unorm,
                usage: wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
                texture_binding_view_dimension: None,
                view_formats: &[],
            });
            let mut allocator = AtlasAllocator::new(size2(size[0] as i32, size[1] as i32));
            let allocation = allocator.allocate(requested).unwrap();
            let page = Arc::new(Page {
                view: texture.create_view(&Default::default()),
                bindings: gpu.bindings.clone(),
                texture,
                allocator: Mutex::new(allocator),
                size,
                pool: budgets.clone(),
            });
            pages.push(Arc::downgrade(&page));
            (page, allocation)
        };
        drop(pages);
        let glyph = Arc::new(Glyph::Image {
            page,
            allocation: allocation.id,
            origin: [
                allocation.rectangle.min.x as u32 + 1,
                allocation.rectangle.min.y as u32 + 1,
            ],
            size: bitmap.size,
            offset: [bitmap.x, bitmap.y],
        });
        let Glyph::Image { origin, .. } = glyph.as_ref() else {
            unreachable!()
        };
        let origin = [origin[0] - 1, origin[1] - 1];
        if uploads.full(&bitmap) {
            upload::flush(gpu, encoder, uploads)?;
        }
        uploads.push(glyph.clone(), origin, bitmap);
        Ok(glyph)
    }
}
