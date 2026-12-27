pub(super) use super::programs::Target;
use super::*;
use crate::common::resources::{FrameRequest, ResidentImage, UploadOwners};
use crate::vita_artwork as pixels;
use reel_core::texture::ImageLayout;
use reel_ui::{
    peniko::ImageAlphaType,
    resources::{ResourcePixels, ResourceWeak},
};
use smallvec::SmallVec;
use std::sync::Arc;

/// The physical planes of one uploaded texture or video picture.
pub(super) struct Textures {
    // Imported pages carry their own reservation through the native texture.
    device: Option<super::ownership::Device>,
    bytes: u64,
    pub planes: SmallVec<[native::Texture; 3]>,
}
impl Textures {
    fn rgba(
        gpu: &super::ownership::Device,
        size: [u32; 2],
        bytes: u64,
        encoding: ColorEncoding,
    ) -> Result<Self, GpuError> {
        let mut storage = Self::allocate(gpu, bytes)?;
        storage.planes.push(gpu.create_texture(
            size,
            match encoding {
                ColorEncoding::Srgb => native::TextureFormat::SrgbRgba8,
                ColorEncoding::Linear => native::TextureFormat::Rgba8,
            },
            native::TextureMemory::Main,
        )?);
        Ok(storage)
    }
    pub fn allocate(device: &super::ownership::Device, bytes: u64) -> Result<Self, GpuError> {
        device.reserve(Domain::Texture, bytes, "texture storage")?;
        Ok(Self {
            device: Some(device.clone()),
            bytes,
            planes: SmallVec::new(),
        })
    }
}
impl Drop for Textures {
    fn drop(&mut self) {
        self.planes.clear();
        if let Some(device) = &self.device {
            device.release(Domain::Texture, self.bytes)
        }
    }
}
pub(super) struct Image {
    pub storage: Textures,
    pub video: [[f32; 4]; 4],
    pub kind: f32,
    pub layout: ImageLayout,
    pub encoding: ColorEncoding,
    pub coverage: bool,
    native_import: bool,
    reuse_count: u8,
    pub discard_pending: std::cell::Cell<bool>,
    pub source: Option<ResourceWeak>,
}
impl Image {
    // Keep UVs, trim and repeat arithmetic in source coordinates. Only the
    // final texture lookup accounts for the extra columns of a strided import.
    pub(super) fn padding_u(&self) -> f32 {
        let physical = self.storage.planes[0].size()[0];
        (physical - self.layout.storage_size[0]) as f32 / physical as f32
    }

    pub(super) fn texture_metadata(&self) -> [[f32; 4]; 2] {
        let mut metadata = crate::common::effect_plan::texture_metadata(self.layout, self.encoding);
        metadata[0][3] = self.padding_u();
        metadata
    }
}

enum Raster {
    Shared(ResourcePixels),
    Decoded(OwnedBytes),
    Prepared(Arc<OwnedBytes>),
}

struct Pending {
    owners: UploadOwners,
    source: ResourceLease,
    raster: Option<Raster>,
    image: Rc<Image>,
    plane: usize,
    row: u32,
}

pub(super) struct UploadImage {
    image: Rc<Image>,
    complete: bool,
}

#[derive(Default)]
pub(super) struct Images {
    entries: HashMap<ResourceHandle, ResidentImage<Rc<Image>>>,
    pending: HashMap<ResourceHandle, Pending>,
    white: Option<Rc<Image>>,
    scratch: Vec<u8>,
    retired: crate::common::resources::RetiredImages<Rc<Image>>,
}
impl Images {
    pub fn submitted(&mut self) {
        self.retired.submitted();
    }
    pub fn usage(&self) -> [u64; 3] {
        let cached = self
            .entries
            .values()
            .map(|entry| entry.image.storage.bytes)
            .sum();
        let mut retired = 0;
        let mut readers = 0;
        for image in self.retired.iter() {
            let bytes = image.storage.bytes;
            retired += bytes;
            if Rc::strong_count(image) > 1
                || image
                    .source
                    .as_ref()
                    .is_some_and(|source| !source.is_released())
            {
                readers += bytes;
            }
        }
        [cached, retired, readers]
    }
    pub fn retain_demand(&mut self, required: &[crate::common::image_plan::Required<'_>]) {
        self.entries.retain(|handle, entry| {
            Rc::strong_count(&entry.image) > 1
                || required.iter().any(|item| item.source.handle() == *handle)
        });
        self.retired.clear();
    }
    pub fn release_idle(&mut self) {
        self.scratch = Vec::new();
        self.retired.clear();
    }
    /// Validate the simultaneous image demand before issuing an upload command.
    pub fn validate(
        &self,
        required: &[crate::common::image_plan::Required<'_>],
        limit: u64,
    ) -> Result<u64, GpuError> {
        let mut resident = 0u64;
        let mut additional = 0u64;
        let mut claimed = [false; 64];
        for item in required {
            let handle = item.source.handle();
            let bytes = if let Some(image) = self.cached(&handle) {
                image.storage.bytes
            } else if let Some(pending) = self.pending.get(&handle) {
                pending.image.storage.bytes
            } else {
                let bytes = cost(item)?;
                let reusable = self
                    .retired
                    .iter()
                    .enumerate()
                    .find(|(index, image)| !claimed[*index] && recyclable(image, item, bytes));
                if let Some((index, _)) = reusable {
                    claimed[index] = true;
                } else {
                    additional = additional.checked_add(bytes).ok_or(GpuError::InvalidSize)?;
                }
                bytes
            };
            resident = resident.checked_add(bytes).ok_or(GpuError::InvalidSize)?;
        }
        crate::common::image_plan::check_residency(resident, limit)?;
        Ok(additional)
    }
    pub fn prune(&mut self) {
        for (_, entry) in self.entries.extract_if(|_, entry| {
            entry.release_retired_source();
            (Rc::strong_count(&entry.image) == 1 && entry.owns_unused_source())
                || entry
                    .image
                    .source
                    .as_ref()
                    .is_none_or(ResourceWeak::is_released)
        }) {
            let image = entry.image;
            if !image.coverage && !image.native_import {
                let uses = image.reuse_count;
                self.retired.put(image, uses);
            }
        }
        self.retired.prune_cold(reusable);
    }
    fn make_room(&mut self, budget: &BudgetPool, cost: u64) {
        if cost > budget.available(Domain::Texture) {
            self.retired.clear();
            self.entries
                .retain(|_, entry| Rc::strong_count(&entry.image) > 1);
        }
    }
    fn cached(&self, handle: &ResourceHandle) -> Option<&Rc<Image>> {
        self.entries.get(handle).map(|entry| &entry.image)
    }
    pub(super) fn complete_uploads(&mut self, uploads: &[UploadImage]) {
        for upload in uploads {
            if upload.complete {
                self.complete_upload(&upload.image);
            }
        }
    }
    pub(super) fn complete_upload(&mut self, image: &Rc<Image>) {
        if !image.discard_pending.get() {
            return;
        }
        let Some(source) = image.source.as_ref().and_then(|source| source.upgrade()) else {
            image.discard_pending.set(false);
            return;
        };
        let Some(entry) = self
            .entries
            .get_mut(&source.handle())
            .filter(|entry| Rc::ptr_eq(&entry.image, image))
        else {
            return;
        };
        let discarded = if source.pixel_discard_pending() {
            if !source.discard_uploaded_pixels() {
                return;
            }
            true
        } else {
            !source.pixels_resident()
        };
        image.discard_pending.set(false);
        if discarded {
            entry.retain_source(source);
        }
    }
    pub fn white(&mut self, gpu: &super::ownership::Device) -> Result<Rc<Image>, GpuError> {
        if let Some(image) = &self.white {
            return Ok(image.clone());
        }
        let bytes = super::super::texture_bytes([1, 1], native::TextureFormat::Rgba8)?;
        let mut storage = Textures::allocate(gpu, bytes)?;
        let texture = gpu.create_texture(
            [1, 1],
            native::TextureFormat::Rgba8,
            native::TextureMemory::Cdram,
        )?;
        gpu.upload(&texture, [0, 0], [1, 1], &[255; 4], 4)?;
        storage.planes.push(texture);
        let image = Rc::new(Image {
            storage,
            video: [[0.; 4]; 4],
            kind: 0.,
            layout: ImageLayout::identity([1, 1]),
            encoding: ColorEncoding::Linear,
            coverage: false,
            native_import: false,
            reuse_count: 0,
            discard_pending: std::cell::Cell::new(false),
            source: None,
        });
        self.white = Some(image.clone());
        Ok(image)
    }
    fn allocate(
        &mut self,
        request: FrameRequest<'_>,
        gpu: &super::ownership::Device,
        item: &crate::common::image_plan::Required<'_>,
    ) -> Result<Pending, GpuError> {
        let source = item.source;
        let mut decoded = source.take_decoded_pixels();
        let import = decoded.as_ref().is_some_and(|bytes| {
            pixels::importable(source.image_descriptor().unwrap().layout.storage_size)
                && pixels::has_private_pages(
                    bytes,
                    source.image_descriptor().unwrap().layout.storage_size,
                )
        });
        let at = item.at;
        let native_import = import
            || matches!(source.view(), reel_ui::resources::ResourceView::Yuv420(image) if native_frame(image).is_some());
        let bytes = cost(item)?;
        let (layout, encoding, kind) = if let Some(image) = source.image_descriptor() {
            (image.layout, image.encoding, 0.)
        } else if let reel_ui::resources::ResourceView::Yuv420(image) = source.view() {
            (
                ImageLayout::identity(image.size()),
                ColorEncoding::Linear,
                if image.layout() == reel_core::image::Yuv420Layout::Nv12 {
                    2.
                } else {
                    1.
                },
            )
        } else {
            return Err(GpuError::Unsupported {
                at,
                record: "non-image upload",
            });
        };
        let mut video = [[0.; 4]; 4];
        let yuv = if let reel_ui::resources::ResourceView::Yuv420(picture) = source.view() {
            video[..3].copy_from_slice(&picture.rgb_rows());
            video[3][0] =
                f32::from(picture.color().transfer == reel_core::image::YuvTransfer::Srgb);
            Some(picture)
        } else {
            None
        };
        let (storage, reuse_count) = if import {
            let pages = decoded.as_mut().unwrap();
            let bytes = pages.capacity() as u64;
            self.make_room(&gpu.pool, bytes);
            pages
                .transfer_to(&gpu.pool, Domain::Texture)
                .map_err(|_| GpuError::Pressure {
                    domain: "imported RGBA",
                    category: Some(Domain::Texture),
                    requested: bytes,
                    available: gpu.pool.available(Domain::Texture),
                })?;
            (
                Textures {
                    device: None,
                    bytes,
                    planes: SmallVec::new(),
                },
                0,
            )
        } else if let Some(image) = self
            .retired
            .take_if(|image| recyclable(image, item, bytes))
            .and_then(Rc::into_inner)
        {
            (image.storage, image.reuse_count.saturating_add(1))
        } else {
            self.make_room(&gpu.pool, bytes);
            let storage = if let Some(picture) = yuv {
                let mut storage = Textures::allocate(gpu, bytes)?;
                if let Some(shared) = native_frame(picture) {
                    storage.planes.extend(gpu.import_nv12(shared)?);
                } else {
                    for index in 0..picture.plane_count() {
                        storage.planes.push(gpu.create_texture(
                            picture.plane_size(index),
                            plane_format(picture, index),
                            native::TextureMemory::Main,
                        )?);
                    }
                }
                storage
            } else {
                Textures::rgba(gpu, layout.storage_size, bytes, encoding)?
            };
            (storage, 0)
        };
        let image = Rc::new(Image {
            storage,
            video,
            kind,
            layout,
            encoding,
            coverage: false,
            native_import,
            reuse_count,
            discard_pending: std::cell::Cell::new(
                decoded.is_some() || source.pixel_discard_pending(),
            ),
            source: Some(source.downgrade()),
        });
        Ok(Pending {
            owners: UploadOwners::new(request),
            source: source.clone(),
            raster: match decoded {
                Some(bytes) => Some(Raster::Decoded(bytes)),
                None if source.pixel_byte_len().is_some() => Some(Raster::Shared(
                    crate::common::image_plan::required_pixels(source)?,
                )),
                None => None,
            },
            image,
            plane: 0,
            row: 0,
        })
    }
    pub(super) fn prepared(&self, handle: ResourceHandle) -> bool {
        self.entries.contains_key(&handle) || self.pending.contains_key(&handle)
    }
    pub(super) fn clear_window(&mut self) {
        self.pending.retain(|_, image| image.owners.clear_window());
    }

    pub(super) fn cancel(&mut self, request: FrameRequest<'_>) {
        self.pending.retain(|_, image| image.owners.cancel(request));
    }

    /// Upload whole rows within the slice, allowing one oversized row to progress.
    /// The submission retains every touched image until the upload fence signals.
    pub fn prepare(
        &mut self,
        gpu: &super::ownership::Device,
        request: FrameRequest<'_>,
        required: &[crate::common::image_plan::Required<'_>],
        quota: &mut u64,
        output: &mut HashMap<ResourceHandle, Rc<Image>>,
        touched: &mut Vec<UploadImage>,
    ) -> Result<bool, GpuError> {
        let mut ready = true;
        self.pending.retain(|handle, image| {
            image.owners.update(
                request,
                request.holds(*handle)
                    || required.iter().any(|item| item.source.handle() == *handle),
            )
        });
        // Pin all demanded cached textures before an allocation evicts idle entries.
        for item in required {
            let source = item.source;
            if let Some(image) = self.cached(&source.handle()) {
                if source.pixel_discard_pending() {
                    image.discard_pending.set(true);
                }
                output.insert(source.handle(), image.clone());
            }
        }
        let missing = crate::common::image_plan::missing_pixels(
            required
                .iter()
                .filter(|item| {
                    !output.contains_key(&item.source.handle())
                        && !self.pending.contains_key(&item.source.handle())
                })
                .map(|item| item.source),
        );
        for item in required {
            let source = item.source;
            if output.contains_key(&source.handle())
                || missing
                    .as_ref()
                    .is_some_and(|d| d.contains(source.handle()))
            {
                continue;
            }
            if *quota == 0 {
                ready = false;
                continue;
            }
            if !self.pending.contains_key(&source.handle()) {
                // Only a complete drawing may evict older textures. Keep
                // advancing existing conversions even when a new one won't fit.
                if matches!(request, FrameRequest::Stage)
                    && cost(item)? > gpu.pool.available(Domain::Texture)
                {
                    continue;
                }
                let pending = self.allocate(request, gpu, item)?;
                self.pending.insert(source.handle(), pending);
            }
            let pending = self.pending.get_mut(&source.handle()).unwrap();
            let complete = match pending.advance(gpu, quota, &mut self.scratch) {
                Ok(done) => done,
                Err(error) => {
                    // Conversion can change the source in place. Never revisit
                    // it after failure. A retry restores the fixed version.
                    let failed = self.pending.remove(&source.handle()).unwrap();
                    touched.push(UploadImage {
                        image: failed.image,
                        complete: false,
                    });
                    return Err(error);
                }
            };
            // Imported RGBA needs no upload fence. Its first native read is
            // owned by the drawing that actually samples it.
            if pending.image.storage.device.is_some()
                && (complete || pending.row != 0 || pending.plane != 0)
            {
                touched.push(UploadImage {
                    image: pending.image.clone(),
                    complete,
                });
            }
            if complete {
                let pending = self.pending.remove(&source.handle()).unwrap();
                self.entries
                    .insert(source.handle(), ResidentImage::new(pending.image.clone()));
                // upload() copies the source into texture or staging storage
                // before returning. The flight retains that storage independently.
                drop(pending.raster);
                self.complete_upload(&pending.image);
                output.insert(source.handle(), pending.image);
            } else {
                ready = false;
            }
        }
        if ready && let Some(demand) = missing {
            return Err(GpuError::PixelsNeeded(demand));
        }
        Ok(ready)
    }
}
fn plane_format(image: &reel_core::image::Yuv420Image, index: usize) -> native::TextureFormat {
    if index == 1 && image.layout() == reel_core::image::Yuv420Layout::Nv12 {
        native::TextureFormat::LumaAlpha8
    } else {
        native::TextureFormat::Luma8
    }
}

/// Use the same native footprint for admission and allocation. CPU upload rows
/// retain their portable stride, independently of the mapped texture pitch.
fn cost(item: &crate::common::image_plan::Required<'_>) -> Result<u64, GpuError> {
    if let Some(image) = item.source.image_descriptor() {
        let size = image.layout.storage_size;
        let native = super::super::texture_bytes(size, native::TextureFormat::Rgba8)?;
        Ok(
            if pixels::importable(size) && item.source.pixel_discard_pending() {
                native.max(pixels::artwork_capacity(size) as u64)
            } else {
                native
            },
        )
    } else if let reel_ui::resources::ResourceView::Yuv420(image) = item.source.view() {
        if native_frame(image).is_some() {
            return Ok(0);
        }
        let mut bytes = 0_u64;
        for index in 0..image.plane_count() {
            let plane =
                super::super::texture_bytes(image.plane_size(index), plane_format(image, index))?;
            bytes = bytes.checked_add(plane).ok_or(GpuError::InvalidSize)?;
        }
        Ok(bytes)
    } else {
        unreachable!("common image demand validates resource kinds")
    }
}

fn reusable(image: &Rc<Image>) -> bool {
    Rc::strong_count(image) == 1
        && image
            .source
            .as_ref()
            .is_some_and(|source| source.is_released())
}

fn recyclable(
    image: &Rc<Image>,
    item: &crate::common::image_plan::Required<'_>,
    bytes: u64,
) -> bool {
    // Flights and prepared frames retain their Image references through the
    // completion fence. The final reader and source lease must both be gone.
    reusable(image)
        && image.storage.bytes == bytes
        && !image.coverage
        && !image.native_import
        && !matches!(item.source.view(), reel_ui::resources::ResourceView::Yuv420(source) if native_frame(source).is_some())
        && if let Some(source) = item.source.image_descriptor() {
            image.kind == 0.
                && image.encoding == source.encoding
                && image.layout.storage_size == source.layout.storage_size
        } else if let reel_ui::resources::ResourceView::Yuv420(source) = item.source.view() {
            image.layout.storage_size == source.size()
                && image.storage.planes.len() == source.plane_count()
                && image.kind
                    == if source.layout() == reel_core::image::Yuv420Layout::Nv12 {
                        2.
                    } else {
                        1.
                    }
        } else {
            false
        }
}

impl Pending {
    fn advance(
        &mut self,
        gpu: &super::ownership::Device,
        quota: &mut u64,
        scratch: &mut Vec<u8>,
    ) -> Result<bool, GpuError> {
        let Some(Raster::Decoded(bytes)) = &mut self.raster else {
            return progress(gpu, self, quota, scratch);
        };
        let descriptor = self.source.image_descriptor().unwrap();
        let [width, height] = descriptor.layout.storage_size;
        let start = self.row;
        let done = pixels::convert(
            bytes,
            descriptor,
            self.image.native_import,
            &mut self.row,
            quota,
        );
        if self.image.native_import {
            if done {
                let Some(Raster::Decoded(bytes)) = self.raster.take() else {
                    unreachable!()
                };
                let pages = Arc::new(bytes);
                let size = [width, height];
                let image = Rc::get_mut(&mut self.image).unwrap();
                match pixels::import(gpu, &pages, size, image.encoding) {
                    Ok(texture) => image.storage.planes.push(texture),
                    // No command was submitted. If mapping was refused, feed
                    // these prepared rows to the ordinary upload.
                    Err(native::Error::Sdk(..)) => {
                        gpu.refresh();
                        gpu.check()?;
                        let bytes =
                            super::super::texture_bytes(size, native::TextureFormat::Rgba8)?;
                        image.storage = Textures::rgba(gpu, size, bytes, image.encoding)?;
                        image.native_import = false;
                        self.raster = Some(Raster::Prepared(pages));
                        self.row = 0;
                        return Ok(false);
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        } else {
            let stride = width as usize * 4;
            gpu.upload(
                &self.image.storage.planes[0],
                [0, start],
                [width, self.row - start],
                &bytes.as_slice()[start as usize * stride..],
                stride,
            )?;
        }
        Ok(done)
    }
}

fn progress(
    gpu: &super::ownership::Device,
    pending: &mut Pending,
    quota: &mut u64,
    scratch: &mut Vec<u8>,
) -> Result<bool, GpuError> {
    if pending.image.native_import {
        return Ok(true);
    }
    loop {
        let (size, stride, pixels, convert, alpha) =
            if let Some(image) = pending.source.image_descriptor() {
                let [width, height] = image.layout.storage_size;
                let (bytes, stride, convert) = match pending.raster.as_ref().unwrap() {
                    Raster::Shared(reader) => (reader.bytes(), width as usize * 4, true),
                    Raster::Prepared(pages) => (
                        pages.as_slice(),
                        pages.as_slice().len() / height as usize,
                        false,
                    ),
                    Raster::Decoded(_) => unreachable!(),
                };
                (
                    image.layout.storage_size,
                    stride,
                    bytes,
                    convert,
                    image.alpha_type,
                )
            } else if let reel_ui::resources::ResourceView::Yuv420(image) = pending.source.view() {
                if pending.plane >= image.plane_count() {
                    return Ok(true);
                }
                (
                    image.plane_size(pending.plane),
                    image.row_stride(pending.plane) as usize,
                    image.plane(pending.plane),
                    false,
                    ImageAlphaType::AlphaPremultiplied,
                )
            } else {
                unreachable!()
            };
        if pending.row == size[1] {
            if pending.image.kind != 0. {
                pending.plane += 1;
                pending.row = 0;
                continue;
            }
            return Ok(true);
        }
        if *quota == 0 {
            return Ok(false);
        }
        let row = if let reel_ui::resources::ResourceView::Yuv420(image) = pending.source.view() {
            image.row_bytes(pending.plane) as usize
        } else {
            stride
        };
        let rows = ((*quota / row as u64).max(1).min(u64::from(u32::MAX)) as u32)
            .min(size[1] - pending.row);
        let texture = &pending.image.storage.planes[pending.plane];
        if convert {
            let bytes = rows as usize * row;
            scratch.resize(bytes, 0);
            let data = scratch.as_mut_slice();
            let start = pending.row as usize * stride;
            for (source, target) in pixels[start..start + rows as usize * stride]
                .as_chunks::<4>()
                .0
                .iter()
                .zip(data.as_chunks_mut::<4>().0.iter_mut())
            {
                *target = crate::common::resources::rgba8(source, pending.image.encoding, alpha);
            }
            gpu.upload(texture, [0, pending.row], [size[0], rows], data, row)?;
            pending.row += rows;
            *quota = quota.saturating_sub(bytes as u64);
        } else {
            let start = pending.row as usize * stride;
            let span = (rows as usize - 1) * stride + row;
            gpu.upload(
                texture,
                [0, pending.row],
                [size[0], rows],
                &pixels[start..start + span],
                stride,
            )?;
            pending.row += rows;
            *quota = quota.saturating_sub(u64::from(rows) * row as u64);
        }
    }
}

fn native_frame(image: &reel_core::image::Yuv420Image) -> Option<&vita_native::video::SharedNv12> {
    let shared = image
        .native_storage()?
        .downcast_ref::<vita_native::video::SharedNv12>()?;
    (image.layout() == reel_core::image::Yuv420Layout::Nv12
        && image.size() == shared.size()
        && (0..2).all(|index| {
            image.row_stride(index) == shared.strides()[index]
                && std::ptr::eq(image.plane(index), shared.plane(index))
        }))
    .then_some(shared)
}
