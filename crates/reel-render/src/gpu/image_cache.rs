//! Only submitted uploads may be reused by another preparation.
use super::{
    Gpu, GpuError, GpuLimits,
    glyph_cache::GlyphCache,
    image_plan,
    renderer::Budgets,
    resources::{self, Image},
};
use crate::common::resources::{CachedImages, FrameRequest, ResidentImage, UploadOwners};
use reel_core::budget::{BudgetPool, BudgetTicket};
use reel_ui::resources::{ResourceHandle, ResourceLease, ResourcePixels, ResourceView};
use std::{
    collections::{HashMap, hash_map::Entry},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct ImageCache {
    images: Mutex<CachedImages<ResidentImage<Arc<Image>>>>,
    uploads: Mutex<UploadQueue>,
    staging: Mutex<super::upload::Cache>,
    retired: Mutex<crate::common::resources::RetiredImages<Arc<Image>>>,
}

#[derive(Default)]
struct UploadQueue {
    in_flight: Vec<Upload>,
    partial: HashMap<ResourceHandle, Partial>,
    pacing: Option<UploadPacing>,
}

struct UploadPacing {
    target: Duration,
    bytes: u64,
}

impl UploadPacing {
    fn observe(&mut self, converted: u64, elapsed: Duration, ceiling: u64) {
        // Limit the impact of a single slow batch, and only grow when a
        // substantial sample demonstrates that the larger batch will fit.
        let estimate = u128::from(converted).saturating_mul(self.target.as_nanos())
            / elapsed.as_nanos().max(1);
        let half = self.bytes.div_ceil(2);
        let larger = self.bytes.saturating_mul(2).min(ceiling);
        if elapsed > self.target {
            self.bytes = estimate.clamp(u128::from(half), u128::from(self.bytes)) as u64;
        } else if converted >= half && estimate >= u128::from(larger) {
            self.bytes = larger;
        }
    }
}

impl UploadQueue {
    fn budget(&self, limits: GpuLimits) -> u64 {
        self.pacing
            .as_ref()
            .map_or(limits.image_upload_bytes_per_prepare, |p| p.bytes)
    }

    fn prune(&mut self) {
        self.partial
            .retain(|_, pending| !pending.image.source.as_ref().unwrap().is_released());
    }
}

struct Partial {
    owners: UploadOwners,
    image: Arc<Image>,
    pixels: ResourcePixels,
    next_row: u32,
    end_row: u32,
}

struct Upload {
    done: Arc<AtomicBool>,
    copies: Vec<Copy>,
    _owner: Arc<()>,
    staging: super::upload::Batch,
}
struct Copy {
    image: Arc<Image>,
    source: ResourceLease,
    next_row: Option<u32>,
}

impl ImageCache {
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) fn set_upload_target(&mut self, target: Option<Duration>, ceiling: u64) {
        let pacing = &mut self.uploads.get_mut().unwrap().pacing;
        let Some(target) = target.filter(|time| !time.is_zero()) else {
            *pacing = None;
            return;
        };
        if let Some(pacing) = pacing {
            pacing.target = target;
        } else {
            *pacing = Some(UploadPacing {
                target,
                bytes: GpuLimits::default()
                    .image_upload_bytes_per_prepare
                    .min(ceiling),
            });
        }
    }

    pub(super) fn prepare_staging(&self, gpu: &Gpu, viewport_upload: u64) -> Result<(), GpuError> {
        let budget = self.uploads.lock().unwrap().budget(gpu.limits);
        self.staging
            .lock()
            .unwrap()
            .warm(gpu, viewport_upload.min(budget))
    }
    pub(super) fn submitted(&self) {
        self.images.lock().unwrap().submitted();
        self.retired.lock().unwrap().submitted();
    }
    pub(super) fn usage(&self) -> [u64; 3] {
        let bytes = |image: &Arc<Image>| image.residency.as_ref().map_or(0, BudgetTicket::bytes);
        let cached = self
            .images
            .lock()
            .unwrap()
            .values()
            .map(|entry| bytes(&entry.image))
            .sum();
        let mut retired = 0;
        let mut readers = 0;
        for image in self.retired.lock().unwrap().iter() {
            let size = bytes(image);
            retired += size;
            if !reusable(image) {
                readers += size;
            }
        }
        [cached, retired, readers]
    }
    pub(super) fn retain_demand(&self, required: &[image_plan::Required<'_>]) {
        self.images.lock().unwrap().retain(|handle, entry| {
            Arc::strong_count(&entry.image) > 1
                || required.iter().any(|item| item.source.handle() == *handle)
        });
        self.retired.lock().unwrap().clear();
    }
    pub(super) fn clear_staging_and_retired(&self) {
        self.staging.lock().unwrap().clear();
        self.retired.lock().unwrap().clear();
    }
    pub(super) fn release_idle(&mut self) {
        // A displayed frame can own its source even after submission completes
        // and the cache holds the only texture reference. Keep both kinds of use.
        self.images.get_mut().unwrap().retain(|_, entry| {
            entry.release_retired_source();
            Arc::strong_count(&entry.image) > 1
                || (!entry.owns_unused_source()
                    && !entry.image.source.as_ref().unwrap().is_released())
        });
        self.uploads.get_mut().unwrap().prune();
        self.clear_staging_and_retired();
    }
    pub(super) fn prune(&self) {
        self.uploads.lock().unwrap().prune();
        let mut cache = self.images.lock().unwrap();
        let mut retired = self.retired.lock().unwrap();
        for entry in cache.retire(|entry| {
            entry.release_retired_source();
            entry.image.source.as_ref().unwrap().is_released()
        }) {
            let image = entry.image;
            let uses = image.reuse_count;
            retired.put(image, uses);
        }
        retired.prune_cold(reusable);
    }

    pub(super) fn clear_window(&mut self) {
        self.uploads
            .get_mut()
            .unwrap()
            .partial
            .retain(|_, image| image.owners.clear_window());
    }

    pub(super) fn cancel(&self, request: FrameRequest<'_>) {
        self.uploads
            .lock()
            .unwrap()
            .partial
            .retain(|_, image| image.owners.cancel(request));
    }

    pub(super) fn prepare(
        &self,
        gpu: &Gpu,
        request: FrameRequest<'_>,
        required: &mut [image_plan::Required<'_>],
        budgets: &Budgets,
        owner: &Arc<()>,
        glyphs: &GlyphCache,
    ) -> Result<HashMap<ResourceHandle, Arc<Image>>, GpuError> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::ImageAllocate);
        // Serialize cold preparations, so concurrent callers cannot upload the
        // same texture twice. Queue ordering makes submitted copies reusable.
        let mut uploads = self.uploads.lock().unwrap();
        let budget = uploads.budget(gpu.limits);
        let UploadQueue {
            partial,
            pacing,
            in_flight,
        } = &mut *uploads;
        partial.retain(|handle, image| {
            image.owners.update(
                request,
                required.iter().any(|item| item.source.handle() == *handle),
            )
        });
        let mut images = HashMap::with_capacity(required.len());
        {
            let mut cache = self.images.lock().unwrap();
            for item in required.iter() {
                if let Some(entry) = cache.touch(&item.source.handle()) {
                    let image = &entry.image;
                    if item.source.pixel_discard_pending() {
                        image.discard_pending.store(true, Ordering::Relaxed);
                    }
                    images.insert(item.source.handle(), image.clone());
                }
            }
        }
        // A resident frame already holds the reservations for every image.
        if images.len() == required.len() {
            return Ok(images);
        }
        if let Some(demand) = crate::common::image_plan::missing_pixels(
            required
                .iter()
                .filter(|item| {
                    !images.contains_key(&item.source.handle())
                        && !partial.contains_key(&item.source.handle())
                })
                .map(|item| item.source),
        ) {
            return Err(GpuError::PixelsNeeded(demand));
        }
        let limit = gpu.limits.resource_bytes;
        let pool = &budgets.resources;
        let resident = required
            .iter()
            .try_fold(0u64, |n, item| n.checked_add(item.resident))
            .ok_or(GpuError::InvalidSize)?;
        crate::common::image_plan::check_residency(resident, limit)?;
        let owner = super::renderer::admit(owner, gpu.limits.max_inflight)?;
        let capacity = required.len() - images.len();
        let mapped = self.staging.lock().unwrap().mapped_count();
        if capacity > 1 && mapped > 0 {
            // All these uploads gate the same frame. Complete a previously
            // started image first, then use single spans for smaller images
            // before spending the remaining mapped rows on larger uploads.
            required.sort_unstable_by_key(|item| {
                let handle = item.source.handle();
                (!partial.contains_key(&handle), item.staging, handle)
            });
        }
        let mut encoder = gpu
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("image upload batch"),
            });
        let mut uploaded = Vec::with_capacity(capacity);
        let mut staging = super::upload::Batch::new(capacity + mapped);
        let reserve_gpu = |bytes| super::upload::reserve(gpu, budgets, bytes);
        let mut deferred = None;
        let mut started = pacing.as_ref().map(|_| Instant::now());
        let mut converted = 0;
        for item in required {
            let handle = item.source.handle();
            if images.contains_key(&handle) {
                continue;
            }
            let row = if item.raster_format.is_some() {
                Some(item.minimum_staging)
            } else {
                item.texture.map(resources::texture_row_bytes)
            };
            let staging_limit = if let Some(row) = row {
                let work_remaining = budget.saturating_sub(converted);
                if converted != 0 && work_remaining < row {
                    deferred = Some(GpuError::Preparing);
                    break;
                }
                work_remaining.max(row)
            } else {
                if converted != 0 && budget.saturating_sub(converted) < item.staging {
                    deferred = Some(GpuError::Preparing);
                    break;
                }
                converted += item.staging;
                item.staging
            };
            let pending = partial.get(&handle);
            let mut recycled = if pending.is_some() {
                None
            } else {
                self.recycle(item)
            };
            let resident = if recycled.is_some() || pending.is_some() {
                0
            } else {
                item.resident
            };
            let raster = item.raster_format.map(|format| {
                let source = item
                    .source
                    .image_descriptor()
                    .expect("planned raster image");
                let rows = if let Some(pending) = pending {
                    pending.next_row..pending.end_row
                } else if recycled.is_some() {
                    // Reused storage may hold pixels in otherwise transparent rows.
                    0..source.height
                } else {
                    resources::fresh_raster_rows(item.source, source.height, || {
                        item.staging > staging_limit
                            || staging.splits_rows(
                                &self.staging.lock().unwrap(),
                                item.minimum_staging,
                                item.staging,
                            )
                    })
                };
                (format, source, rows)
            });
            if resident != 0 {
                glyphs.make_room(pool, resident, limit);
                self.make_room(pool, resident, limit);
            }
            if let Some(base_row_bytes) = row {
                let texture = item.texture.map(|layout| {
                    let descriptor = item.source.texture_descriptor().expect("planned texture");
                    (descriptor, layout)
                });
                let pending = match partial.entry(handle) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => {
                        let mut image = if let Some(image) = recycled.take() {
                            image
                        } else {
                            let residency = reserve_gpu(item.resident)?;
                            let mut image = if let Some((format, source, _)) = &raster {
                                resources::create_image(
                                    gpu,
                                    [source.width, source.height],
                                    *format,
                                )?
                            } else {
                                let (descriptor, layout) = texture.expect("planned texture");
                                resources::create_texture(gpu, descriptor, layout, item.at)?
                            };
                            image.residency = Some(residency);
                            image
                        };
                        let rows = if let Some((_, source, rows)) = raster {
                            image.layout = reel_core::texture::TextureLayout::identity(image.size);
                            image.encoding = source.encoding;
                            rows
                        } else {
                            let (descriptor, layout) = texture.expect("planned texture");
                            image.layout = layout.layout;
                            image.encoding = descriptor.source_encoding;
                            0..layout.rows
                        };
                        image
                            .discard_pending
                            .store(item.source.pixel_discard_pending(), Ordering::Relaxed);
                        image.source = Some(item.source.downgrade());
                        entry.insert(Partial {
                            owners: UploadOwners::new(request),
                            image: Arc::new(image),
                            pixels: crate::common::image_plan::required_pixels(item.source)?,
                            next_row: rows.start,
                            end_row: rows.end,
                        })
                    }
                };
                // The pending cursor spans all mips, but a copy stays within one level.
                let (level, rows) = if let Some((descriptor, layout)) = texture {
                    let (level, first) =
                        resources::texture_upload_level(descriptor, layout, pending.next_row);
                    (Some(level), first..level.rows)
                } else {
                    (None, pending.next_row..pending.end_row)
                };
                let row_bytes = level.map_or(base_row_bytes, resources::texture_row_bytes);
                let count =
                    resources::rows_per_upload(rows.end, rows.start, staging_limit, row_bytes);
                let next_row = pending.next_row + count;
                staging.copy_rows(
                    gpu,
                    &self.staging,
                    (rows.start..rows.start + count, row_bytes),
                    |rows, span| {
                        let source = (item.source, &pending.pixels);
                        if let Some(level) = level {
                            resources::texture_rows(
                                gpu,
                                &mut encoder,
                                source,
                                &pending.image,
                                level,
                                rows,
                                span,
                            )
                        } else {
                            resources::image_rows(
                                gpu,
                                &mut encoder,
                                source,
                                item.at,
                                &pending.image,
                                rows,
                                span,
                            )
                        }
                    },
                )?;
                converted += row_bytes * u64::from(count);
                uploaded.push(Copy {
                    image: pending.image.clone(),
                    source: item.source.clone(),
                    next_row: Some(next_row),
                });
                if next_row == pending.end_row {
                    images.insert(handle, pending.image.clone());
                } else {
                    deferred = Some(GpuError::Preparing);
                    break;
                }
            } else if let ResourceView::Yuv420(source) = item.source.view() {
                // A video frame is indivisible and does not measure row conversion.
                started = None;
                let residency = if let Some(image) = &mut recycled {
                    image.residency.take().unwrap()
                } else {
                    reserve_gpu(item.resident)?
                };
                let upload = self.staging.lock().unwrap().acquire(gpu, item.staging)?;
                let mut image = super::video::upload(gpu, &mut encoder, source, recycled, &upload)?;
                staging.buffers.push(upload);
                image.residency = Some(residency);
                image.source = Some(item.source.downgrade());
                let image = Arc::new(image);
                images.insert(handle, image.clone());
                uploaded.push(Copy {
                    image,
                    source: item.source.clone(),
                    next_row: None,
                });
            }
        }
        if !uploaded.is_empty() {
            for buffer in &staging.buffers {
                buffer.finish_spans(&mut encoder);
            }
            let elapsed = started.map(|start| start.elapsed());
            let done = Arc::new(AtomicBool::new(false));
            gpu.submit(encoder);
            // Advance source cursors only after submission. Failed encoding
            // retries the same rows; no half-uploaded image enters the cache.
            {
                let mut cache = self.images.lock().unwrap();
                for copy in &mut uploaded {
                    let handle = copy.source.handle();
                    if let Some(next_row) = copy.next_row {
                        let pending = partial.get_mut(&handle).unwrap();
                        if next_row != pending.end_row {
                            pending.next_row = next_row;
                            continue;
                        }
                        partial.remove(&handle);
                        copy.next_row = None;
                    }
                    cache.insert(handle, ResidentImage::new(copy.image.clone()));
                }
            }
            let signal = done.clone();
            gpu.queue
                .on_submitted_work_done(move || signal.store(true, Ordering::Release));
            in_flight.push(Upload {
                done,
                copies: uploaded,
                _owner: owner,
                staging,
            });
            gpu.check()?;
            if matches!(deferred, None | Some(GpuError::Preparing))
                && let Some((pacing, elapsed)) = pacing.as_mut().zip(elapsed)
            {
                pacing.observe(
                    converted,
                    elapsed,
                    gpu.limits.image_upload_bytes_per_prepare,
                );
            }
        }
        deferred.map_or(Ok(images), Err)
    }

    pub(super) fn discard_uploaded_pixels(&self, submitted: &HashMap<ResourceHandle, Arc<Image>>) {
        let mut cached = self.images.lock().unwrap();
        for (handle, image) in submitted {
            Self::complete_upload(&mut cached, handle, image);
        }
    }

    fn complete_upload(
        cached: &mut CachedImages<ResidentImage<Arc<Image>>>,
        handle: &ResourceHandle,
        image: &Arc<Image>,
    ) {
        if !image.discard_pending.load(Ordering::Relaxed) {
            return;
        }
        let Some(entry) = cached
            .get_mut(handle)
            .filter(|entry| Arc::ptr_eq(&entry.image, image))
        else {
            return;
        };
        if let Some(source) = image.source.as_ref().and_then(|source| source.upgrade()) {
            if source.pixel_discard_pending() && !source.discard_uploaded_pixels() {
                return;
            }
            entry.retain_source(source);
        }
        image.discard_pending.store(false, Ordering::Relaxed);
    }

    pub(super) fn has_pending(&self) -> bool {
        !self.uploads.lock().unwrap().in_flight.is_empty()
    }

    fn recycle(&self, item: &image_plan::Required<'_>) -> Option<Image> {
        let image = self.retired.lock().unwrap().take_if(|image| {
            reusable(image)
                && image
                    .residency
                    .as_ref()
                    .is_some_and(|ticket| ticket.bytes() == item.resident)
                && if let Some(source) = item.source.image_descriptor() {
                    image.yuv.is_none()
                        && image.texture_format.is_none()
                        && Some(image.texture.format()) == item.raster_format
                        && image.size == [source.width, source.height]
                } else if let Some(descriptor) = item.source.texture_descriptor() {
                    image.yuv.is_none()
                        && image.texture_format == Some(descriptor.format)
                        && image.texture.mip_level_count() == descriptor.mip_count
                        && image.size == item.texture.expect("planned texture").layout.storage_size
                } else if let ResourceView::Yuv420(source) = item.source.view() {
                    image.size == source.size()
                        && image
                            .yuv
                            .as_ref()
                            .is_some_and(|planes| planes.layout == source.layout())
                } else {
                    false
                }
        })?;
        let mut image = Arc::try_unwrap(image).ok()?;
        image.reuse_count = image.reuse_count.saturating_add(1);
        Some(image)
    }

    pub(super) fn poll(&self) -> bool {
        let uploads = &mut self.uploads.lock().unwrap().in_flight;
        let before = uploads.len();
        let mut index = 0;
        while index < uploads.len() {
            if uploads[index].done.load(Ordering::Acquire)
                && uploads[index].staging.buffers.iter().all(|b| b.settled())
            {
                let mut upload = uploads.swap_remove(index);
                {
                    let mut images = self.images.lock().unwrap();
                    for copy in &upload.copies {
                        if copy.next_row.is_none() {
                            Self::complete_upload(&mut images, &copy.source.handle(), &copy.image);
                        }
                    }
                }
                let mut cache = self.staging.lock().unwrap();
                for buffer in upload.staging.buffers.drain(..) {
                    cache.put(buffer);
                }
            } else {
                index += 1;
            }
        }
        uploads.len() != before
    }

    pub(super) fn make_room(&self, pool: &BudgetPool, cost: u64, limit: u64) {
        // In-flight and prepared users hold their own Arc. Only unused cache
        // entries can release residency, without waiting for the device here.
        if cost > limit.saturating_sub(pool.usage().bytes) {
            self.retired
                .lock()
                .unwrap()
                .reclaim(pool, cost, limit, reusable);
            self.images
                .lock()
                .unwrap()
                .reclaim(pool, cost, limit, |entry| {
                    Arc::strong_count(&entry.image) == 1
                });
        }
    }
}

fn reusable(image: &Arc<Image>) -> bool {
    Arc::strong_count(image) == 1 && image.source.as_ref().is_some_and(|s| s.is_released())
}

#[test]
fn upload_pacing_recovers_from_a_slow_batch_without_extrapolating_a_small_tail() {
    let mut pacing = UploadPacing {
        target: Duration::from_millis(4),
        bytes: 4096,
    };
    let ceiling = 6144;
    pacing.observe(4096, Duration::from_millis(16), ceiling);
    assert_eq!(pacing.bytes, 2048);
    pacing.observe(256, Duration::from_micros(20), ceiling);
    assert_eq!(pacing.bytes, 2048);
    pacing.observe(2048, Duration::from_millis(2), ceiling);
    assert_eq!(pacing.bytes, 4096);
    pacing.observe(4096, Duration::from_millis(1), ceiling);
    assert_eq!(pacing.bytes, ceiling);
}
