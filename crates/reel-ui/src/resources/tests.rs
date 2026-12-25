use super::*;
use reel_core::identity::{AssetKey, ContentVersion};
use reel_core::budget::{Domain, BudgetPool};
fn pool() -> BudgetPool {
    BudgetPool::new(64 << 20)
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
                layout: ImageLayout::identity([1, 1]),
                image: image.clone(),
                encoding: ColorEncoding::Srgb,
            },
        )
        .unwrap();
    let h2 = b
        .register(
            version(101),
            ResourceData::Image {
                layout: ImageLayout::identity([1, 1]),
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
            OwnedBytes::new(vec![17; 16], &pool, Domain::Image).unwrap(),
            [2, 2],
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
                OwnedBytes::new(vec![fill; 16], &p, Domain::Image).unwrap(),
                [2, 2],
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
            OwnedBytes::new(vec![7; 16], &p, Domain::Image).unwrap(),
            [2, 2],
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
            layout: ImageLayout::identity([2, 2]),
            alpha_type: ImageAlphaType::Alpha,
            encoding: ColorEncoding::Srgb,
        },
        OwnedBytes::new(vec![7; 16], &p, Domain::Image).unwrap(),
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
