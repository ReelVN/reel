use super::*;
use reel_core::identity::{AssetKey, ContentVersion};
use reel_core::budget::{BudgetCategory, BudgetPool, QueueLimits};
fn pool() -> BudgetPool {
    BudgetPool::new(
        BudgetCategory::Snapshot,
        QueueLimits {
            max_requests: 10000,
            max_bytes: 64 << 20,
        },
    )
}
fn version(i: usize) -> ResourceVersion {
    ResourceVersion {
        key: AssetKey(format!("resource/{i}")),
        version: ContentVersion([i as u8; 32]),
    }
}
fn external(registry: &mut ResourceRegistry, i: usize) -> ResourceLease {
    let h = registry
        .register(version(i), ResourceData::External { token: i as u64 })
        .unwrap();
    registry.acquire(h).unwrap()
}

#[test]
fn indexed_slots_preserve_versions_until_last_lease_and_recover_after_rejection() {
    let mut registry = ResourceRegistry::new(1).unwrap();
    let first = external(&mut registry, 1);
    let register = |registry: &mut ResourceRegistry, i| {
        registry.register(version(i), ResourceData::External { token: i as u64 })
    };
    assert_eq!(register(&mut registry, 1), Ok(first.handle()));
    assert!(registry.release(first.handle()));
    assert!(!registry.release(first.handle()));
    assert_eq!(register(&mut registry, 1), Ok(first.handle()));
    assert_eq!(register(&mut registry, 2), Err(ResourceError::Capacity));
    let old = first.handle();
    drop(first);
    let second = external(&mut registry, 2);
    assert_eq!(second.handle().slot, old.slot);
    assert_ne!(second.handle().generation, old.generation);
    assert!(registry.acquire(old).is_err());
    assert!(registry.retire(second.handle()));
    assert_eq!(
        register(&mut registry, 2),
        Err(ResourceError::RetiredOrForeign)
    );
    assert_eq!(register(&mut registry, 3), Err(ResourceError::Capacity));
    drop(second);
    assert!(register(&mut registry, 3).is_ok());
}
fn capture(values: &[ResourceLease]) -> Result<ResourceSnapshot, ResourceError> {
    ResourceSnapshot::capture(values.iter().cloned().map(Ok))
}
#[test]
fn snapshot_resolves_handles_when_source_order_differs() {
    let mut registry = ResourceRegistry::new(32).unwrap();
    let mut leases: Vec<_> = (0..20).map(|i| external(&mut registry, i)).collect();
    let font = registry
        .register(
            version(20),
            ResourceData::Font(Blob::new(Arc::new([0u8; 4]))),
        )
        .unwrap();
    leases.push(registry.acquire(font).unwrap());

    let snapshot = capture(&leases).unwrap();
    assert_eq!(snapshot.leases()[0].handle(), font);
    assert!(registry.retire(font));
    for lease in &leases {
        let resolved = snapshot.lease(lease.handle()).unwrap();
        assert_eq!(resolved.version(), lease.version());
    }
    let missing = ResourceHandle {
        generation: font.generation + 1,
        ..font
    };
    assert!(snapshot.lease(missing).is_none());
}

#[test]
fn indexed_capture_distinguishes_source_aliases_and_blob_id_collisions() {
    let mut a = ResourceRegistry::new(40).unwrap();
    let mut b = ResourceRegistry::new(4).unwrap();
    let mut values: Vec<_> = (0..20).map(|i| external(&mut a, i)).collect();
    let one: Arc<dyn AsRef<[u8]> + Send + Sync> = Arc::new([1u8, 2, 3, 4]);
    let two: Arc<dyn AsRef<[u8]> + Send + Sync> = Arc::new([5u8, 6, 7, 8]);
    let blob_a = Blob::from_raw_parts(one, 7);
    let blob_b = Blob::from_raw_parts(two, 7);
    let h1 = a
        .register(version(100), ResourceData::Font(blob_a.clone()))
        .unwrap();
    let h2 = b
        .register(version(101), ResourceData::Font(blob_b))
        .unwrap();
    let h3 = b
        .register(version(102), ResourceData::Font(blob_a))
        .unwrap();
    values.push(a.acquire(h1).unwrap());
    values.push(b.acquire(h2).unwrap());
    assert!(
        capture(&values).is_ok(),
        "same blob ID does not imply equal source"
    );
    values.push(b.acquire(h3).unwrap());
    assert_eq!(
        capture(&values).unwrap_err(),
        ResourceError::ConflictingVersion
    );
}

#[derive(Debug)]
struct Planes([Vec<u8>; 3]);
impl reel_core::image::Yuv420Storage for Planes {
    fn plane(&self, index: usize) -> &[u8] {
        &self.0[index]
    }
}
#[test]
fn indexed_capture_matches_image_encoding_and_yuv_storage_rules() {
    use reel_core::image::{Yuv420Image, YuvColor, YuvMatrix, YuvTransfer};
    let mut a = ResourceRegistry::new(32).unwrap();
    let mut b = ResourceRegistry::new(8).unwrap();
    let prefix: Vec<_> = (0..20).map(|i| external(&mut a, i)).collect();
    let image = ImageData {
        data: Blob::new(Arc::new([255u8; 4])),
        format: ImageFormat::Rgba8,
        alpha_type: ImageAlphaType::Alpha,
        width: 1,
        height: 1,
    };
    let h1 = a
        .register(
            version(100),
            ResourceData::Image {
                image: image.clone(),
                encoding: ColorEncoding::Srgb,
            },
        )
        .unwrap();
    let h2 = b
        .register(
            version(101),
            ResourceData::Image {
                image,
                encoding: ColorEncoding::Linear,
            },
        )
        .unwrap();
    let mut values = prefix.clone();
    values.push(a.acquire(h1).unwrap());
    values.push(b.acquire(h2).unwrap());
    assert_eq!(
        capture(&values).unwrap_err(),
        ResourceError::ConflictingVersion
    );
    let color = YuvColor {
        matrix: YuvMatrix::Bt601,
        full_range: false,
        transfer: YuvTransfer::Bt709,
    };
    let make = || {
        Yuv420Image::new(
            [2, 2],
            color,
            Arc::new(Planes([vec![0; 4], vec![0; 1], vec![0; 1]])),
        )
        .unwrap()
    };
    let one = make();
    let other = make();
    let y1 = a.register_yuv420(version(102), one.clone()).unwrap();
    let y2 = b.register_yuv420(version(103), other).unwrap();
    let y3 = b.register_yuv420(version(104), one).unwrap();
    values = prefix;
    values.push(a.acquire(y1).unwrap());
    values.push(b.acquire(y2).unwrap());
    assert!(capture(&values).is_ok());
    values.push(b.acquire(y3).unwrap());
    assert_eq!(
        capture(&values).unwrap_err(),
        ResourceError::ConflictingVersion
    );
}

#[test]
fn image_pixel_reader_retains_original_storage_after_resource_retirement() {
    let pool = pool();
    let mut registry = ResourceRegistry::new(1).unwrap();
    let handle = registry
        .register_image(
            version(999),
            OwnedBytes::new(vec![17; 16], pool.reserve(16).unwrap()).unwrap(),
            [2, 2],
            ImageFormat::Rgba8,
            ImageAlphaType::Alpha,
            ColorEncoding::Srgb,
        )
        .unwrap();
    let lease = registry.acquire(handle).unwrap();
    let reader = lease.read_pixels().unwrap();
    assert!(registry.retire(handle));
    drop(lease);
    drop(registry);
    assert_eq!(pool.usage().bytes, 16);
    assert_eq!(reader.bytes(), &[17; 16]);
    drop(reader);
    assert_eq!(pool.usage().bytes, 0);
}

#[test]
fn reloadable_pixels_release_only_after_readers_and_restore_identity() {
    let p = pool();
    let mut first = ResourceRegistry::new(8).unwrap();
    let mut second = ResourceRegistry::new(8).unwrap();
    let register = |registry: &mut ResourceRegistry, fill| {
        registry
            .register_image(
                version(42),
                OwnedBytes::new(vec![fill; 16], p.reserve(16).unwrap()).unwrap(),
                [2, 2],
                ImageFormat::Rgba8,
                ImageAlphaType::Alpha,
                ColorEncoding::Srgb,
            )
            .unwrap()
    };
    let handle = register(&mut first, 7);
    let image = first.acquire(handle).unwrap();
    assert!(
        !image.discard_uploaded_pixels(),
        "generated content remains resident"
    );
    image.permit_pixel_reload();
    let reader = image.read_pixels().unwrap();
    let id = reader.blob().id();
    assert!(
        !image.discard_uploaded_pixels(),
        "active reader owns pixel bytes"
    );
    drop(reader);
    assert!(image.discard_uploaded_pixels());
    assert_eq!(p.usage().bytes, 0);
    assert!(image.read_pixels().is_none());
    assert_eq!(image.image_size(), Some([2, 2]));
    let wrong_handle = second
        .register_image(
            version(43),
            OwnedBytes::new(vec![7; 16], p.reserve(16).unwrap()).unwrap(),
            [2, 2],
            ImageFormat::Rgba8,
            ImageAlphaType::Alpha,
            ColorEncoding::Srgb,
        )
        .unwrap();
    let wrong = second.acquire(wrong_handle).unwrap();
    assert_eq!(
        image.restore_pixels(&wrong),
        Err(ResourceError::ConflictingVersion)
    );
    assert!(image.read_pixels().is_none());
    second.release(wrong_handle);
    drop(wrong);
    let replacement_handle = register(&mut second, 7);
    let replacement = second.acquire(replacement_handle).unwrap();
    image.restore_pixels(&replacement).unwrap();
    let restored = image.read_pixels().unwrap();
    assert_eq!(restored.bytes(), &[7; 16]);
    assert_eq!(restored.blob().id(), id);
    assert_eq!(image.handle(), handle);
    assert!(
        !image.discard_uploaded_pixels(),
        "restored reader remains live"
    );
    drop(restored);
    drop(replacement);
    assert!(second.release(replacement_handle));
    assert!(image.discard_uploaded_pixels());
    assert_eq!(p.usage().bytes, 0);

    let pixels = ResourceData::image(
        ImageDescriptor {
            width: 2,
            height: 2,
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::Alpha,
            encoding: ColorEncoding::Srgb,
        },
        OwnedBytes::new(vec![7; 16], p.reserve(16).unwrap()).unwrap(),
    );
    image.restore_owned_pixels(&version(42), pixels).unwrap();
    assert_eq!(image.read_pixels().unwrap().blob().id(), id);
    assert!(image.discard_uploaded_pixels());

    let cached = image.retain_uploaded_image().unwrap();
    let weak = image.downgrade();
    assert!(first.release(handle));
    assert!(!cached.is_only_owner());
    drop(image);
    assert!(cached.is_only_owner());
    drop(cached);
    assert!(weak.is_released());
}

#[test]
fn atlas_views_with_shared_page_keep_distinct_snapshot_identity() {
    use reel_core::texture::{
        ImageView, TextureDescriptor, TextureFormat, TextureLayout, TexturePayload,
    };
    let p = pool();
    let mut registry = ResourceRegistry::new(32).unwrap();
    let descriptor = TextureDescriptor {
        storage_layout: Default::default(),
        mip_count: 1,
        format: TextureFormat::Rgba8,
        layout: TextureLayout::identity([128, 8]),
        source_encoding: ColorEncoding::Srgb,
    };
    let bytes = vec![255; 128 * 8 * 4];
    let size = bytes.len() as u64;
    let page = registry
        .register_texture(
            version(0),
            TexturePayload::new(
                descriptor,
                OwnedBytes::new(bytes, p.reserve(size).unwrap()).unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
    let page = registry.acquire(page).unwrap();
    let mut views = Vec::new();
    for i in 0..20 {
        let image = ImageView {
            logical_size: [4, 4],
            content_origin: [i * 4, 0],
            content_size: [4, 4],
        };
        let h = registry
            .register_atlas_view(
                version(i as usize + 1),
                image,
                ColorEncoding::Srgb,
                page.clone(),
            )
            .unwrap();
        views.push(registry.acquire(h).unwrap());
    }
    let snapshot = capture(&views).unwrap();
    assert_eq!(snapshot.leases().len(), 20);
    assert!(
        snapshot
            .leases()
            .iter()
            .all(|view| view.image_backing().handle() == page.handle())
    );
    assert_eq!(snapshot.leases()[0].image_size(), Some([4, 4]));
    assert_eq!(
        capture(&[views[0].clone(), views[0].clone()]).unwrap_err(),
        ResourceError::ConflictingVersion
    );
    views.push(views[0].clone());
    assert_eq!(
        capture(&views).unwrap_err(),
        ResourceError::ConflictingVersion
    );
}

#[test]
fn shifted_yuv_atlas_views_fit_after_the_leading_column() {
    use reel_core::texture::{TextureFormat, TextureLayout, TextureStorageLayout};
    let p = pool();
    let mut registry = ResourceRegistry::new(4).unwrap();
    let descriptor = TextureDescriptor {
        format: TextureFormat::Yuv422,
        storage_layout: TextureStorageLayout::Yuv422Shifted,
        mip_count: 1,
        layout: TextureLayout {
            storage_size: [8, 2],
            ..TextureLayout::identity([7, 2])
        },
        source_encoding: ColorEncoding::Srgb,
    };
    let len = descriptor.byte_len().unwrap();
    let bytes = OwnedBytes::new(vec![0; len as usize], p.reserve(len).unwrap()).unwrap();
    let handle = registry
        .register_texture(version(0), TexturePayload::new(descriptor, bytes).unwrap())
        .unwrap();
    let backing = registry.acquire(handle).unwrap();
    let mut view = ImageView {
        logical_size: [1, 1],
        content_origin: [6, 0],
        content_size: [1, 1],
    };
    registry
        .register_atlas_view(version(1), view, ColorEncoding::Srgb, backing.clone())
        .unwrap();
    view.content_origin[0] = 7;
    assert_eq!(
        registry.register_atlas_view(version(2), view, ColorEncoding::Srgb, backing),
        Err(ResourceError::InvalidData)
    );
}
