// Copyright 2026 Reel contributors
// SPDX-License-Identifier: Apache-2.0

//! Accounting and validation shared by standalone resources and registry slots.

use super::*;
use reel_core::prepared_atlas::PreparedAtlasView;

/// Input backed by owned bytes or by an already accounted producer.
/// The descriptor pool covers the metadata that outlives those bytes.
pub struct OwnedResource {
    pub(super) data: ResourceData,
    descriptors: BudgetPool,
    storage: Storage,
}

/// Metadata reserved before admitting an image job. The completed pixels and
/// their weak identity share the same reservation after publication.
pub struct PixelReservation {
    descriptors: BudgetPool,
    ticket: BudgetTicket,
}

/// An immutable resource and its precomputed pixel coverage. Keeping them
/// together prevents applying a scan to a different payload or descriptor.
pub struct PreparedResource {
    resource: OwnedResource,
    image_coverage: Option<reel_core::image_coverage::ImageCoverage>,
}

enum Storage {
    /// The producer already owns the storage (for example a video frame or a page).
    Resident,
    /// Both the pixel blob and its weak identity own the same allocation charge.
    Pixels(Arc<BudgetTicket>),
    /// The atlas layout and its dynamic pieces travel with this reservation.
    Layout(BudgetTicket),
    /// Frozen reference to storage imported from a foreign producer.
    Reference(BudgetTicket),
}

impl OwnedResource {
    /// Metadata for a font or shader blob that always owns its bytes.
    pub const BLOB_METADATA_BYTES: u64 =
        (size_of::<AccountedBlob<BudgetTicket>>() + 2 * size_of::<usize>()) as u64;
    /// Metadata for a pixel blob and the allocation shared with its weak identity.
    pub const PIXEL_METADATA_BYTES: u64 = (size_of::<AccountedBlob<Arc<BudgetTicket>>>()
        + size_of::<BudgetTicket>()
        + 4 * size_of::<usize>()) as u64;

    /// Fixed standalone descriptor charge with its owned key. Shader parameters
    /// and repacked atlas layouts are charged separately at publication.
    pub fn base_descriptor_bytes(key_capacity: usize) -> u64 {
        (size_of::<Resource>() + size_of::<BudgetTicket>() + 4 * size_of::<usize>() + key_capacity)
            as u64
    }

    /// Additional bytes needed for publication, after any layout reservation
    /// already held in this pool. Hosts can release optional caches first.
    pub fn additional_descriptor_bytes(&self, version: &ResourceVersion) -> u64 {
        let held = match &self.storage {
            Storage::Layout(ticket) if ticket.charged_to(&self.descriptors) => ticket.bytes(),
            _ => 0,
        };
        self.data.descriptor_bytes(version).saturating_sub(held)
    }

    pub(super) fn new(descriptors: &BudgetPool, data: ResourceData) -> Self {
        Self {
            data,
            descriptors: descriptors.clone(),
            storage: Storage::Resident,
        }
    }

    pub(super) fn imported(
        descriptors: &BudgetPool,
        data: ResourceData,
        ticket: BudgetTicket,
    ) -> Result<Self, ResourceError> {
        if data.bytes() as u64 > ticket.bytes() {
            return Err(ResourceError::Bytes);
        }
        Ok(Self {
            data,
            descriptors: descriptors.clone(),
            storage: Storage::Reference(ticket),
        })
    }

    /// Transfer an image and its existing pixel reservation.
    pub fn image(
        descriptors: &BudgetPool,
        pixels: OwnedBytes,
        size: [u32; 2],
        format: ImageFormat,
        alpha_type: ImageAlphaType,
        encoding: ColorEncoding,
    ) -> Result<Self, ResourceError> {
        Ok(PixelReservation::new(descriptors)?.image(
            ImageDescriptor {
                width: size[0],
                height: size[1],
                format,
                alpha_type,
                encoding,
            },
            pixels,
        ))
    }

    /// Transfer the original prepared texture allocation, including its header capacity.
    pub fn texture(
        descriptors: &BudgetPool,
        payload: TexturePayload,
    ) -> Result<Self, ResourceError> {
        Ok(PixelReservation::new(descriptors)?.texture(payload))
    }

    /// Measure immutable pixel coverage before delivery to the publishing thread.
    /// Other resource kinds pass through without a scan. Publication still validates
    /// the descriptor and any dependencies, including the backing of an atlas view.
    pub fn prepare(self) -> PreparedResource {
        let image_coverage = match &self.data {
            ResourceData::Image { image, .. } if image.format == ImageFormat::Rgba8 => {
                reel_core::image_coverage::ImageCoverage::rgba8(
                    [image.width, image.height],
                    image.data.data(),
                )
            }
            ResourceData::Texture { descriptor, bytes } => {
                reel_core::image_coverage::ImageCoverage::texture(*descriptor, bytes.data())
            }
            _ => None,
        };
        PreparedResource {
            resource: self,
            image_coverage,
        }
    }

    /// Transfer a complete shader payload and its parameter schema.
    pub fn effect_shader(
        descriptors: &BudgetPool,
        descriptor: EffectShaderDescriptor,
        bytes: OwnedBytes,
    ) -> Result<Self, ResourceError> {
        let bytes = owned_blob(descriptors, bytes)?;
        Ok(Self::new(
            descriptors,
            ResourceData::EffectShader { descriptor, bytes },
        ))
    }

    /// Keep a font file or collection charged through every cloned font blob.
    pub fn font(descriptors: &BudgetPool, bytes: OwnedBytes) -> Result<Self, ResourceError> {
        Ok(Self::new(
            descriptors,
            ResourceData::Font(owned_blob(descriptors, bytes)?),
        ))
    }

    /// Keep the video producer's storage alive through the final frame lease.
    pub fn yuv420(descriptors: &BudgetPool, image: reel_core::image::Yuv420Image) -> Self {
        Self::new(descriptors, ResourceData::Yuv420(image))
    }

    /// Retain the physical page and move the decoded layout's reservation into the view.
    pub fn atlas_view(
        descriptors: &BudgetPool,
        view: PreparedAtlasView,
        backing: ResourceLease,
        storage: BudgetTicket,
    ) -> Self {
        let data = ResourceData::AtlasView {
            image: view.image,
            encoding: view.encoding,
            backing,
            repacked: view.repacked,
        };
        Self {
            data,
            descriptors: descriptors.clone(),
            storage: Storage::Layout(storage),
        }
    }
}

impl PixelReservation {
    /// Reserve the metadata of one pixel allocation without copying or
    /// allocating the payload. Dropping the reservation returns the credit.
    pub fn new(descriptors: &BudgetPool) -> Result<Self, ResourceError> {
        let ticket = descriptors
            .reserve(OwnedResource::PIXEL_METADATA_BYTES)
            .map_err(|_| ResourceError::Bytes)?;
        Ok(Self {
            descriptors: descriptors.clone(),
            ticket,
        })
    }

    /// Bind a decoded image to its existing payload and metadata reservations.
    pub fn image(self, descriptor: ImageDescriptor, pixels: OwnedBytes) -> OwnedResource {
        self.attach(pixels, |data| ResourceData::Image {
            image: ImageData {
                width: descriptor.width,
                height: descriptor.height,
                format: descriptor.format,
                alpha_type: descriptor.alpha_type,
                data,
            },
            encoding: descriptor.encoding,
        })
    }

    /// Bind a validated texture without copying its backing allocation.
    pub fn texture(self, payload: TexturePayload) -> OwnedResource {
        let (descriptor, pixels) = payload.into_parts();
        self.attach(pixels, |bytes| ResourceData::Texture { descriptor, bytes })
    }

    fn attach(
        self,
        bytes: OwnedBytes,
        build: impl FnOnce(Blob<u8>) -> ResourceData,
    ) -> OwnedResource {
        let storage = Arc::new(self.ticket);
        let blob = Blob::new(Arc::new(AccountedBlob {
            bytes,
            _storage: storage.clone(),
        }));
        OwnedResource {
            data: build(blob),
            descriptors: self.descriptors,
            storage: Storage::Pixels(storage),
        }
    }
}

impl PreparedResource {
    /// Additional descriptor credit needed to publish this version.
    pub fn additional_descriptor_bytes(&self, version: &ResourceVersion) -> u64 {
        self.resource.additional_descriptor_bytes(version)
    }

    /// Validate the resource at publication and assign a fresh standalone
    /// identity. Pixel coverage travels with the payload and is never rescanned.
    pub fn publish(self, version: ResourceVersion) -> Result<ResourceLease, ResourceError> {
        self.resource.data.validate()?;
        let handle = ResourceHandle {
            registry: next_registry_id()?,
            slot: 0,
            generation: 1,
        };
        ResourceLease::from_validated(handle, version, self)
    }
}

fn owned_blob(descriptors: &BudgetPool, bytes: OwnedBytes) -> Result<Blob<u8>, ResourceError> {
    let storage = descriptors
        .reserve(OwnedResource::BLOB_METADATA_BYTES)
        .map_err(|_| ResourceError::Bytes)?;
    Ok(Blob::new(Arc::new(AccountedBlob {
        bytes,
        _storage: storage,
    })))
}

impl ResourceData {
    fn into_stored(self) -> (StoredResource, Option<Blob<u8>>) {
        match self {
            Self::Image { image, encoding } => (
                StoredResource::Image(ImageDescriptor {
                    width: image.width,
                    height: image.height,
                    format: image.format,
                    alpha_type: image.alpha_type,
                    encoding,
                }),
                Some(image.data),
            ),
            Self::Texture { descriptor, bytes } => {
                (StoredResource::Texture(descriptor), Some(bytes))
            }
            other => (StoredResource::Other(other), None),
        }
    }

    fn descriptor_bytes(&self, version: &ResourceVersion) -> u64 {
        OwnedResource::base_descriptor_bytes(version.key.0.capacity())
            + match self {
                ResourceData::EffectShader { descriptor, .. } => {
                    descriptor.parameters.capacity() * size_of::<crate::stage::effect::EffectType>()
                }
                ResourceData::AtlasView {
                    repacked: Some(layout),
                    ..
                } => {
                    layout.pieces.capacity() * size_of::<reel_core::prepared_atlas::RepackedPiece>()
                }
                _ => 0,
            } as u64
    }

    pub(super) fn validate(&self) -> Result<(), ResourceError> {
        if let ResourceData::EffectShader { descriptor, bytes } = self
            && (!descriptor.matches_bytes(bytes.data())
                || (descriptor.format == EffectShaderFormat::Wgsl
                    && std::str::from_utf8(bytes.data()).is_err()))
        {
            return Err(ResourceError::InvalidData);
        }
        if let ResourceData::Texture { descriptor, bytes } = self {
            descriptor
                .validate(bytes.len())
                .map_err(|_| ResourceError::InvalidData)?;
        }
        if let ResourceData::Image { image, .. } = self
            && (image.width == 0
                || image.height == 0
                || image.format.size_in_bytes(image.width, image.height) != Some(image.data.len()))
        {
            return Err(ResourceError::InvalidData);
        }
        if let ResourceData::AtlasView {
            image,
            backing,
            repacked,
            ..
        } = self
        {
            if backing.is_retired() {
                return Err(ResourceError::RetiredOrForeign);
            }
            let ResourceView::Texture { descriptor } = backing.view() else {
                return Err(ResourceError::InvalidData);
            };
            let origin = descriptor.storage_layout.content_origin();
            let available =
                std::array::from_fn(|axis| descriptor.layout.storage_size[axis] - origin[axis]);
            image
                .validate(available)
                .map_err(|_| ResourceError::InvalidData)?;
            if let Some(layout) = repacked {
                layout
                    .validate(*image)
                    .map_err(|_| ResourceError::InvalidData)?;
                if !matches!(
                    descriptor.format,
                    TextureFormat::Rgba8 | TextureFormat::SrgbRgba8
                ) || descriptor.mip_count != 1
                    || image.content_size != descriptor.layout.content_size
                    || descriptor.layout.logical_size != image.content_size
                {
                    return Err(ResourceError::InvalidData);
                }
            }
        }
        Ok(())
    }
}

impl ResourceLease {
    /// Restore the same immutable version from [`OwnedResource::image`] or
    /// [`OwnedResource::texture`]. The original descriptor, pixel identity and
    /// coverage remain in use. The supplied storage must match that version.
    pub fn restore_owned_pixels(
        &self,
        version: &ResourceVersion,
        resource: OwnedResource,
    ) -> Result<(), ResourceError> {
        let Storage::Pixels(allocation) = resource.storage else {
            return Err(ResourceError::InvalidData);
        };
        let (data, pixels) = resource.data.into_stored();
        let pixels = pixels.ok_or(ResourceError::InvalidData)?;
        self.check_pixel_source(version, &data, Some(pixels.len()))?;
        self.install_pixels(ResidentPixels::Direct(pixels), Some(allocation))
    }

    /// Publish one immutable resource without a version registry. Each call creates
    /// a distinct identity, including a reload of an existing version's pixels.
    pub fn from_owned(
        version: ResourceVersion,
        owned: OwnedResource,
    ) -> Result<Self, ResourceError> {
        owned.prepare().publish(version)
    }

    pub(super) fn from_validated(
        handle: ResourceHandle,
        version: ResourceVersion,
        prepared: PreparedResource,
    ) -> Result<Self, ResourceError> {
        let PreparedResource {
            resource,
            image_coverage,
        } = prepared;
        let OwnedResource {
            data,
            descriptors,
            storage,
        } = resource;
        let bytes = data.descriptor_bytes(&version);
        let reserve = || descriptors.reserve(bytes).map_err(|_| ResourceError::Bytes);
        let (descriptor, reference, pixel_storage) = match storage {
            Storage::Resident => (reserve()?, None, None),
            Storage::Pixels(ticket) => (reserve()?, None, Some(ticket)),
            Storage::Reference(ticket) => (reserve()?, Some(ticket), None),
            Storage::Layout(mut reservation) => {
                // The page path has been dropped. Transfer the existing layout
                // credit before growing it to include the full descriptor.
                if bytes < reservation.bytes() {
                    reservation
                        .resize(bytes)
                        .map_err(|_| ResourceError::Bytes)?;
                }
                reservation
                    .transfer_to(&descriptors)
                    .map_err(|_| ResourceError::Bytes)?;
                if bytes > reservation.bytes() {
                    reservation
                        .resize(bytes)
                        .map_err(|_| ResourceError::Bytes)?;
                }
                (reservation, None, None)
            }
        };
        let source_blob_id = data.blob().map(Blob::id);
        let (data, pixels) = data.into_stored();
        let pixel_bytes = pixels.as_ref().map(Blob::len);
        let pixels =
            pixels.map(|blob| Mutex::new(PixelState::new(blob, descriptors, pixel_storage)));
        Ok(Self(Arc::new(Resource {
            handle,
            version,
            data,
            pixels,
            source_blob_id,
            pixel_bytes,
            image_coverage,
            retired: AtomicBool::new(false),
            pixel_discard_pending: AtomicBool::new(false),
            _reference_ticket: reference,
            descriptor_ticket: Arc::new(descriptor),
        })))
    }
}
