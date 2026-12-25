// Copyright 2026 Reel contributors
// SPDX-License-Identifier: Apache-2.0

//! Immutable pixel storage and publication.
use super::*;

impl ResourceData {
    /// Keep the original decoded allocation alive through all CPU readers.
    pub fn image(descriptor: ImageDescriptor, pixels: OwnedBytes) -> Self {
        Self::Image {
            image: ImageData {
                width: descriptor.layout.storage_size[0],
                height: descriptor.layout.storage_size[1],
                format: ImageFormat::Rgba8,
                alpha_type: descriptor.alpha_type,
                data: Blob::new(Arc::new(pixels)),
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
        self.install_pixels(Arc::new(pixels))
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
