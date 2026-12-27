//! Resource uploads, restoration and retirement.
use super::*;

#[test]
fn cold_restore_batches_survive_cancel_with_exact_texture_capacity() {
    let size = [1920, 1080];
    let (frame, mut registry, handles) = image_restore_fixture(size);
    let resident = u64::from(size[0]) * u64::from(size[1]) * 4;
    let mut renderer = renderer(crate::gpu::GpuLimits {
        resource_bytes: 3 * resident,
        image_upload_bytes_per_prepare: 2 * resident,
        ..Default::default()
    });
    assert!(matches!(renderer.prepare(&frame), Err(GpuError::Preparing)));
    assert_eq!(renderer.usage().resources, 2 * resident);
    assert!(
        renderer.has_pending(),
        "upload progress must wake a frame which was never submitted"
    );
    renderer.release_idle();
    renderer
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    assert!(
        renderer.poll().unwrap().is_empty(),
        "uploads have no presentation identity"
    );
    renderer.release_idle();
    assert_eq!(renderer.usage().resources, 2 * resident);
    let first = renderer.prepare(&frame).unwrap();
    drop(first); // Cancelled rendering retains independently submitted uploads.
    let second = renderer.prepare(&frame).unwrap();
    renderer.submit(second).unwrap();
    renderer
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    assert_eq!(renderer.poll().unwrap().len(), 1);
    assert_eq!(renderer.usage().resources, 3 * resident);
    let reused = renderer.prepare(&frame).unwrap();
    let pixels = renderer.readback(reused).unwrap();
    assert!(pixels.iter().enumerate().all(|(index, p)| {
        let mut expected = [0., 0., 0., 1.];
        expected[((index % 64) / 20).min(2)] = 1.;
        p.iter().zip(expected).all(|(a, b)| (*a - b).abs() < 0.006)
    }));
    let retained = renderer.prepare(&frame).unwrap();
    for handle in handles {
        assert!(registry.retire(handle));
    }
    drop(frame);
    renderer.poll().unwrap();
    assert_eq!(renderer.usage().resources, 3 * resident);
    drop(retained);
    renderer.poll().unwrap();
    empty(&renderer);
}

#[test]
fn window_and_capture_share_only_the_uploads_they_still_need() {
    use reel_core::wake::WakeSignal;

    fn drain(renderer: &mut Renderer) {
        renderer
            .gpu
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        renderer.poll().unwrap();
    }

    let (window, _, _) = image_restore_fixture([64, 64]);
    let (screenshot, _, _) = image_restore_fixture([64, 64]);
    let mut renderer = renderer(crate::gpu::GpuLimits {
        image_upload_bytes_per_prepare: 512, // Two rows per turn.
        ..Default::default()
    });
    let output = pool();
    let capture = |renderer: &mut Renderer, frame: &RenderFrame| {
        assert!(matches!(
            renderer.capture(frame, [64, 64], &output, WakeSignal::new(|| {})),
            Err(GpuError::Preparing)
        ));
    };
    // Alternating two disjoint requests must advance both uploads.
    assert!(matches!(
        renderer.prepare(&window),
        Err(GpuError::Preparing)
    ));
    drain(&mut renderer);
    capture(&mut renderer, &screenshot);
    drain(&mut renderer);
    assert!(matches!(
        renderer.prepare(&window),
        Err(GpuError::Preparing)
    ));
    drain(&mut renderer);
    capture(&mut renderer, &screenshot);
    let submitted = renderer.usage().resources;
    renderer.cancel_capture_preparation(&screenshot);
    assert_eq!(renderer.usage().resources, submitted);
    drain(&mut renderer);
    renderer.images.clear_staging_and_retired();
    assert_eq!(renderer.usage().resources, 64 * 64 * 4);

    // Both consumers now request identical pixels. A stale cancellation
    // and the window giving up cannot revoke the screenshot's lease.
    capture(&mut renderer, &window);
    renderer.cancel_capture_preparation(&screenshot);
    renderer.cancel_preparation(&window);
    drain(&mut renderer);
    capture(&mut renderer, &window);
    renderer.cancel_capture_preparation(&window);
    drain(&mut renderer);
    renderer.images.clear_staging_and_retired();
    assert_eq!(renderer.usage().resources, 0);
}

#[test]
fn retired_sources_keep_uploaded_pixels_for_old_frames_and_capture() {
    use reel_core::wake::WakeSignal;

    let mut renderer = renderer(Default::default());
    let (source, mut registry, handles) = image_restore_fixture([8, 8]);
    let weak = source.resources().leases()[0].downgrade();
    for image in source.resources().leases() {
        image.permit_pixel_reload();
    }
    let prepared = renderer.prepare(&source).unwrap();
    renderer.submit(prepared).unwrap();
    renderer
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    renderer.poll().unwrap();
    assert!(
        source
            .resources()
            .leases()
            .iter()
            .all(|image| !image.pixels_resident())
    );
    for handle in handles {
        assert!(registry.retire(handle));
        assert!(registry.acquire(handle).is_err());
    }
    renderer.poll().unwrap();
    assert!(weak.upgrade().is_none());
    assert!(!weak.is_released(), "the old frame owns its leases");
    let blank = frame(Scene::new());
    for _ in 0..32 {
        let prepared = renderer.prepare(&blank).unwrap();
        renderer.submit(prepared).unwrap();
        renderer
            .gpu
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        renderer.poll().unwrap();
    }
    assert_eq!(renderer.usage().cached_images, 3 * 8 * 8 * 4);
    assert_eq!(renderer.usage().retired_images, 0);
    let mut capture = renderer
        .capture(&source, [64, 48], &pool(), WakeSignal::new(|| {}))
        .expect("capture can read retired textures without fetching CPU pixels");
    drop(source);
    drop(registry);
    assert!(!weak.is_released(), "the capture submission owns the frame");
    renderer
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    renderer.poll().unwrap();
    let pixels = renderer
        .poll_capture(&mut capture, u64::MAX)
        .unwrap()
        .unwrap();
    assert_eq!(
        &pixels.rgba.as_slice()[4 * (24 * 64 + 8)..][..4],
        &[255, 0, 0, 255]
    );
    assert!(weak.is_released());
    assert_eq!(renderer.usage().cached_images, 0);
    assert_eq!(renderer.usage().retired_images, 3 * 8 * 8 * 4);
    renderer.release_idle();
    assert_eq!(renderer.usage().retired_images, 0);
    empty(&renderer);
}

#[test]
fn submitted_cached_images_release_and_restore_before_reupload() {
    use reel_core::{
        budget::OwnedBytes,
        identity::{AssetKey, ContentVersion, ResourceVersion},
    };
    use reel_ui::{
        peniko::ImageAlphaType,
        resources::{ColorEncoding, ResourceData, ResourceLease, ResourceSnapshot},
    };
    fn prepare_full(
        renderer: &mut Renderer,
        frame: &RenderFrame,
        source: &ResourceLease,
    ) -> Prepared {
        loop {
            match renderer.prepare(frame) {
                Ok(prepared) => return prepared,
                Err(GpuError::Preparing | GpuError::Pressure { .. }) => {
                    renderer
                        .gpu
                        .device
                        .poll(wgpu::PollType::wait_indefinitely())
                        .unwrap();
                    renderer.poll().unwrap();
                    assert!(
                        source.pixels_resident(),
                        "partial upload must retain the CPU reader"
                    );
                }
                Err(error) => panic!("image preparation: {error}"),
            }
        }
    }
    let pool = pool();
    let version = ResourceVersion {
        key: AssetKey("reloadable-test".into()),
        version: ContentVersion([9; 32]),
    };
    let pixels = || {
        ResourceData::image(
            reel_ui::resources::ImageDescriptor {
                layout: reel_core::texture::ImageLayout::identity([1024, 1024]),
                alpha_type: ImageAlphaType::Alpha,
                encoding: ColorEncoding::Srgb,
            },
            OwnedBytes::new(
                vec![255; 4 * 1024 * 1024],
                &pool,
                reel_core::budget::Domain::Image,
            )
            .unwrap(),
        )
    };
    let lease = ResourceLease::from_owned(version.clone(), pixels()).unwrap();
    let handle = lease.handle();
    lease.permit_pixel_reload();
    let mut widget = RecordWidget::new(Scene::new());
    widget.resource_draws.push((
        lease.clone(),
        Rect::new(0., 0., 400., 300.),
        Affine::IDENTITY,
        Default::default(),
    ));
    let snapshot = ResourceSnapshot::capture(std::iter::once(Ok(lease.clone()))).unwrap();
    let frame = frame_from_widget(widget, snapshot);
    let before = pool.usage().bytes;
    let mut renderer = renderer(Default::default());
    let prepared = prepare_full(&mut renderer, &frame, &lease);
    renderer.release_idle();
    renderer.submit(prepared).unwrap();
    renderer.release_idle();
    assert!(
        lease.pixels_resident(),
        "submitted work must retain pixels before completion"
    );
    renderer
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    renderer.poll().unwrap();
    assert!(
        !lease.pixels_resident(),
        "completed cached texture releases reloadable pixels"
    );
    let released = before - pool.usage().bytes;
    assert_eq!(released, 1024 * 1024 * 4);
    eprintln!(
        "completed 1024x1024 image: CPU bytes before={before}, after={}, released={released}",
        pool.usage().bytes
    );
    renderer.release_idle();
    assert!(
        renderer.prepare(&frame).is_ok(),
        "a memory warning preserves a displayed texture without reloading its pixels"
    );
    renderer.images.retain_demand(&[]);
    let demand = match renderer.prepare(&frame) {
        Err(GpuError::PixelsNeeded(demand)) => demand,
        _ => panic!("cache miss must request exact source pixels"),
    };
    assert_eq!(demand.resources()[0].handle(), handle);
    drop(demand);
    lease.restore_owned_pixels(&version, pixels()).unwrap();
    assert_eq!(lease.handle(), handle);
    assert_eq!(pool.usage().bytes, before);
    // Stage upload releases the raster before the remaining sources arrive.
    // The real frame must then reuse the texture without another decode.
    loop {
        let upload =
            renderer.prepare_images(frame.geometry().root_id(), std::slice::from_ref(&lease));
        if upload.is_ok() {
            assert_eq!(pool.usage().bytes, before - released);
            break;
        }
        assert!(matches!(upload, Err(GpuError::Preparing)));
        assert!(lease.pixels_resident());
        renderer
            .gpu
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        renderer.poll().unwrap();
    }
    let prepared = prepare_full(&mut renderer, &frame, &lease);
    renderer.submit(prepared).unwrap();
    renderer
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    renderer.poll().unwrap();
    assert!(!lease.pixels_resident());
    let weak = lease.downgrade();
    drop(frame);
    drop(lease);
    assert!(weak.upgrade().is_some());
    renderer.release_idle();
    assert!(weak.is_released());
    assert_eq!(renderer.usage().cached_images, 0);
}
