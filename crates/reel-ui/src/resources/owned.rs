// Copyright 2026 Reel contributors
// SPDX-License-Identifier: Apache-2.0

//! Immutable pixel storage and publication.
use super::*;

impl ResourceData {
    /// Keep the original decoded allocation alive through all CPU readers.
    pub fn image(descriptor: ImageDescriptor, pixels: OwnedBytes) -> Self {
        Self::rgba(descriptor, Arc::new(pixels))
    }

    fn rgba(descriptor: ImageDescriptor, pixels: Arc<OwnedBytes>) -> Self {
        Self::Image {
            image: ImageData {
                width: descriptor.layout.storage_size[0],
                height: descriptor.layout.storage_size[1],
                format: ImageFormat::Rgba8,
                alpha_type: descriptor.alpha_type,
                data: Blob::new(pixels),
            },
            layout: descriptor.layout,
            encoding: descriptor.encoding,
        }
    }
    /// Share a shader program and its parameter schema.
    pub fn effect_shader(descriptor: EffectShaderDescriptor, bytes: OwnedBytes) -> Self {
        Self::EffectShader {
            descriptor,
            bytes: Blob::new(Arc::new(bytes)),
        }
    }
    /// Share a font's storage across every cloned face and glyph run.
    pub fn font(bytes: OwnedBytes) -> Self {
        Self::Font(Blob::new(Arc::new(bytes)))
    }

    fn into_stored(self) -> (StoredResource, Option<Blob<u8>>) {
        match self {
            Self::Image {
                image,
                encoding,
                layout,
            } => (
                StoredResource::Image(ImageDescriptor {
                    layout,
                    alpha_type: image.alpha_type,
                    encoding,
                }),
                Some(image.data),
            ),
            other => (StoredResource::Other(other), None),
        }
    }

    pub(super) fn validate(&self) -> Result<(), ResourceError> {
        if let ResourceData::EffectShader { descriptor, bytes } = self
            && (!descriptor.matches_bytes(bytes.data())
                || (descriptor.format == EffectShaderFormat::Wgsl
                    && std::str::from_utf8(bytes.data()).is_err()))
        {
            return Err(ResourceError::InvalidData);
        }
        if let ResourceData::Image { image, layout, .. } = self
            && (!layout.valid()
                || [image.width, image.height] != layout.storage_size
                || image.format != ImageFormat::Rgba8
                || image.format.size_in_bytes(image.width, image.height) != Some(image.data.len()))
        {
            return Err(ResourceError::InvalidData);
        }
        Ok(())
    }
}

impl ResourceLease {
    /// Restore the same immutable version without changing pixel identity.
    pub fn restore_owned_pixels(
        &self,
        version: &ResourceVersion,
        resource: ResourceData,
    ) -> Result<(), ResourceError> {
        let (data, pixels) = resource.into_stored();
        let pixels = pixels.ok_or(ResourceError::InvalidData)?;
        self.check_pixel_source(version, &data, Some(pixels.len()))?;
        self.install_pixels(Arc::new(pixels), Weak::new())
    }

    /// Publish a decoder allocation that can be handed to a renderer after
    /// its fixed source version is marked reloadable.
    pub fn from_decoded(
        version: ResourceVersion,
        descriptor: ImageDescriptor,
        pixels: OwnedBytes,
    ) -> Result<Self, ResourceError> {
        let pixels = Arc::new(pixels);
        let decoded = Arc::downgrade(&pixels);
        let lease = Self::from_owned(version, ResourceData::rgba(descriptor, pixels))?;
        lease.0.pixels.as_ref().unwrap().lock().unwrap().decoded = decoded;
        Ok(lease)
    }

    /// Move a reconstructible raster to a device. An existing CPU reader or
    /// a second identity sharing its pixels prevents the transfer. Aborting
    /// the upload leaves the same version eligible for ordinary recovery.
    pub fn take_decoded_pixels(&self) -> Option<OwnedBytes> {
        let mut state = self.reload_target().ok()?;
        let resident = state.resident.as_ref()?;
        if Arc::strong_count(resident) != 1 || resident.strong_count() != 1 {
            return None;
        }
        let allocation = state.decoded.upgrade()?;
        let id = resident.id();
        state.resident = None;
        match Arc::try_unwrap(allocation) {
            Ok(pixels) => {
                self.0.pixel_discard_pending.store(false, Ordering::Release);
                Some(pixels)
            }
            Err(aliased) => {
                // A weak Blob reader acquired the allocation during handoff.
                state.resident = Some(Arc::new(Blob::from_raw_parts(aliased, id)));
                None
            }
        }
    }

    /// Publish one immutable resource without a version registry. Each call creates
    /// a distinct identity, including a reload of an existing version's pixels.
    pub fn from_owned(
        version: ResourceVersion,
        owned: ResourceData,
    ) -> Result<Self, ResourceError> {
        owned.validate()?;
        let handle = ResourceHandle {
            registry: next_registry_id()?,
            slot: 0,
            generation: 1,
        };
        Ok(Self::from_validated(handle, version, owned))
    }

    pub(super) fn from_validated(
        handle: ResourceHandle,
        version: ResourceVersion,
        data: ResourceData,
    ) -> Self {
        let source_blob_id = data.blob().map(Blob::id);
        let (data, pixels) = data.into_stored();
        let pixel_bytes = pixels.as_ref().map(Blob::len);
        let pixels = pixels.map(|blob| Mutex::new(PixelState::new(blob)));
        Self(Arc::new(Resource {
            handle,
            version,
            data,
            pixels,
            source_blob_id,
            pixel_bytes,
            retired: AtomicBool::new(false),
            pixel_discard_pending: AtomicBool::new(false),
        }))
    }
}
