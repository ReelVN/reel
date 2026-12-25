// Copyright 2026 Reel contributors
// SPDX-License-Identifier: Apache-2.0

//! Immutable pixel storage, coverage and publication.

use super::*;
use reel_core::prepared_atlas::PreparedAtlasView;

/// An immutable resource and its precomputed pixel coverage.
pub struct PreparedResource {
    resource: ResourceData,
    image_coverage: Option<reel_core::image_coverage::ImageCoverage>,
}

impl ResourceData {
    /// Keep the original decoded allocation alive through all CPU readers.
    pub fn image(descriptor: ImageDescriptor, pixels: OwnedBytes) -> Self {
        Self::Image {
            image: ImageData {
                width: descriptor.width,
                height: descriptor.height,
                format: descriptor.format,
                alpha_type: descriptor.alpha_type,
                data: Blob::new(Arc::new(pixels)),
            },
            encoding: descriptor.encoding,
        }
    }
    /// Bind the original texture storage without copying its blocks.
    pub fn texture(payload: TexturePayload) -> Self {
        let (descriptor, pixels) = payload.into_parts();
        Self::Texture {
            descriptor,
            bytes: Blob::new(Arc::new(pixels)),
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

    /// Bind a decoded atlas layout to its physical page.
    pub fn atlas_view(view: PreparedAtlasView, backing: ResourceLease) -> Self {
        Self::AtlasView {
            image: view.image,
            encoding: view.encoding,
            backing,
            repacked: view.repacked,
        }
    }
    /// Measure immutable pixel coverage before delivery to the publishing thread.
    /// Other resource kinds pass through without a scan. Publication still validates
    /// the descriptor and any dependencies, including the backing of an atlas view.
    pub fn prepare(self) -> PreparedResource {
        let image_coverage = match &self {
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
}
impl PreparedResource {
    /// Validate the resource at publication and assign a fresh standalone
    /// identity. Pixel coverage travels with the payload and is never rescanned.
    pub fn publish(self, version: ResourceVersion) -> Result<ResourceLease, ResourceError> {
        self.resource.validate()?;
        let handle = ResourceHandle {
            registry: next_registry_id()?,
            slot: 0,
            generation: 1,
        };
        Ok(ResourceLease::from_validated(handle, version, self))
    }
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
    /// Restore the same immutable version from [`ResourceData::image`] or
    /// [`ResourceData::texture`]. The original descriptor, pixel identity and
    /// coverage remain in use. The supplied storage must match that version.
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
        owned.prepare().publish(version)
    }

    pub(super) fn from_validated(
        handle: ResourceHandle,
        version: ResourceVersion,
        prepared: PreparedResource,
    ) -> Self {
        let PreparedResource {
            resource: data,
            image_coverage,
        } = prepared;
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
            image_coverage,
            retired: AtomicBool::new(false),
            pixel_discard_pending: AtomicBool::new(false),
        }))
    }
}
