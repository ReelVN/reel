//! Resource uploads, restoration and retirement.
use super::*;

#[test]
#[cfg(feature = "gpu-tests")]
fn retired_decoded_images_reuse_completed_storage_across_resource_versions() {
    let mut renderer = renderer(Default::default());
    for _ in 0..8 {
        let (frame, mut registry, handles) = image_restore_fixture([8, 8], true);
        let prepared = renderer.prepare(&frame).unwrap();
        for image in prepared.images.values() {
            assert_eq!(image.texture.format(), wgpu::TextureFormat::Rgba16Float);
            assert_eq!(image.residency.as_ref().unwrap().bytes(), 8 * 8 * 8);
        }
        assert_eq!(renderer.gpu.upload_creations.snapshot()[0], 3);
        renderer.submit(prepared).unwrap();
        for handle in handles {
            registry.retire(handle);
        }
        drop(frame);
        drop(registry);
        renderer
            .gpu
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        renderer.poll().unwrap();
    }
    assert_eq!(renderer.usage().cached_images, 0);
    assert_eq!(renderer.usage().retired_images, 3 * 8 * 8 * 8);
    assert_eq!(renderer.usage().retired_image_readers, 0);
    for _ in 0..100 {
        renderer.poll().unwrap();
    }
    assert_eq!(renderer.usage().retired_images, 3 * 8 * 8 * 8);
    let blank = frame(Scene::new(), &pool());
    for age in 1..=16 {
        let prepared = renderer.prepare(&blank).unwrap();
        renderer.submit(prepared).unwrap();
        renderer
            .gpu
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        renderer.poll().unwrap();
        assert_eq!(
            renderer.usage().retired_images,
            if age < 16 { 3 * 8 * 8 * 8 } else { 0 }
        );
    }
    empty(&renderer);
    eprintln!(
        "decoded RGBA: 8 three-image sets create3 textures instead of24; 100 polls preserve reuse; 16 cold submissions retire1536B without pressure"
    );
}

#[test]
fn image_plan_deduplicates_both_transition_inputs_before_admission() {
    let (frame, _, handles) =
        image_restore_fixture_with_encoding([4, 4], true, reel_ui::resources::ColorEncoding::Srgb);
    let plan = crate::gpu::image_plan::collect(
        [&frame, &frame].into_iter(),
        4096,
        false,
        &Default::default(),
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(plan.images.len(), handles.len());
    for item in &plan.images {
        assert!(handles.contains(&item.source.handle()));
        assert_eq!(item.resident, 4 * 4 * 4);
        assert_eq!(item.staging, 4 * 256);
    }
    assert!(matches!(
        crate::gpu::image_plan::collect(
            [&frame].into_iter(),
            2,
            false,
            &Default::default(),
            |_| Ok(())
        ),
        Err(GpuError::InvalidSize)
    ));
}

#[test]
#[cfg(feature = "gpu-tests")]
fn raster_uploads_share_one_mapped_buffer_without_overwriting_spans() {
    use reel_ui::resources::ColorEncoding;

    for (encoding, row_bytes, packed) in [
        (ColorEncoding::Linear, 512, None),
        (ColorEncoding::Srgb, 256, None),
        (ColorEncoding::Srgb, 256, Some(2)),
    ] {
        for (warm_rows, creations) in [(12, [3, 2, 3]), (2, [3, 4, 4]), (5, [3, 3, 5])] {
            let (frame, _, _) =
                image_restore_fixture_with_packed([[64, 4]; 3], true, encoding, packed);
            let mut renderer = renderer(Default::default());
            renderer
                .images
                .prepare_staging(&renderer.gpu, &renderer.budgets, warm_rows * row_bytes)
                .unwrap();
            let prepared = renderer.prepare(&frame).unwrap();
            assert_eq!(renderer.gpu.upload_creations.snapshot(), creations);
            let pixels = renderer.readback(prepared).unwrap();
            assert!(pixels.iter().enumerate().all(|(index, pixel)| {
                let mut expected = [0., 0., 0., 1.];
                expected[((index % 64) / 20).min(2)] = 1.;
                pixel
                    .iter()
                    .zip(expected)
                    .all(|(actual, channel)| (*actual - channel).abs() < 0.006)
            }));
        }
    }
}

#[test]
#[cfg(feature = "gpu-tests")]
fn smallest_cold_images_take_whole_spans_before_large_images_split() {
    let (frame, _, _) = image_restore_fixture_with_packed(
        [[64, 24], [64, 2], [64, 2]],
        true,
        reel_ui::resources::ColorEncoding::Srgb,
        Some(2),
    );
    let mut renderer = renderer(Default::default());
    renderer
        .images
        .prepare_staging(&renderer.gpu, &renderer.budgets, 6 * 256)
        .unwrap();
    let prepared = renderer.prepare(&frame).unwrap();
    // One copy per thumbnail, then two remaining warm spans and a fresh allocation.
    assert_eq!(renderer.gpu.upload_creations.snapshot(), [3, 3, 5]);
    renderer.submit(prepared).unwrap();
}

#[test]
#[cfg(feature = "gpu-tests")]
fn sparse_raster_rows_are_zero_on_fresh_and_recycled_storage() {
    use reel_core::{
        budget::OwnedBytes,
        identity::{AssetKey, ContentVersion, ResourceVersion},
    };
    use reel_ui::{
        peniko::{Extend, ImageAlphaType, ImageFormat, ImageQuality, ImageSampler},
        resources::{ColorEncoding, ResourceRegistry},
    };

    for (stage_rows, mapped_rows, active_rows) in [
        (8, None, [8..12, 30..34]),
        (28, None, [2..28, 20..46]),
        (48, Some(14), [2..28, 20..46]),
    ] {
        let size = [64, 48];
        let pool = pool();
        let mut registry = ResourceRegistry::new(2, 65536).unwrap();
        let mut renderer = renderer(crate::gpu::GpuLimits {
            image_upload_bytes_per_prepare: u64::from(stage_rows) * 64 * 8,
            ..Default::default()
        });
        if let Some(mapped_rows) = mapped_rows {
            renderer
                .images
                .prepare_staging(&renderer.gpu, &renderer.budgets, mapped_rows * 64 * 8)
                .unwrap();
        }
        for (index, active) in (0..).zip(active_rows) {
            let version = ResourceVersion {
                key: AssetKey(format!("sparse-raster-{index}")),
                version: ContentVersion([index; 32]),
            };
            let bytes: Vec<u8> = (0..size[1])
                .flat_map(|y| [255, 0, 0, if active.contains(&y) { 255 } else { 0 }].repeat(64))
                .collect();
            let ticket = pool.reserve(bytes.capacity() as u64).unwrap();
            let handle = registry
                .register_image(
                    version,
                    OwnedBytes::new(bytes, ticket).unwrap(),
                    size,
                    ImageFormat::Rgba8,
                    ImageAlphaType::Alpha,
                    ColorEncoding::Linear,
                )
                .unwrap();
            let mut widget = RecordWidget::new(Scene::new());
            widget.resource_draws.push((
                registry.acquire(handle).unwrap(),
                Rect::new(0., 0., 64., 48.),
                Affine::scale(6.25),
                // Keep the full quad so pixel readback sees every skipped row.
                ImageSampler {
                    y_extend: Extend::Repeat,
                    quality: ImageQuality::Low,
                    ..Default::default()
                },
            ));
            let frame =
                frame_from_widget(widget, registry.freeze(&[handle], &pool).unwrap(), &pool);

            // The effective full upload exceeds the work quota or the warm space.
            // Existing storage still must overwrite all rows when the band moves.
            let deferrals = if index == 0 {
                0
            } else {
                (size[1] - 1) / stage_rows
            };
            for _ in 0..deferrals {
                assert!(matches!(renderer.prepare(&frame), Err(GpuError::Preparing)));
                renderer
                    .gpu
                    .device
                    .poll(wgpu::PollType::wait_indefinitely())
                    .unwrap();
                renderer.poll().unwrap();
            }
            let prepared = renderer.prepare(&frame).unwrap();
            let creations = renderer.gpu.upload_creations.snapshot();
            assert_eq!(creations[0], 1);
            if index == 0 && mapped_rows.is_some() {
                assert_eq!(creations, [1, 2, 2]);
            }
            let pixels = renderer.readback(prepared).unwrap();
            for (y, row) in pixels.as_chunks::<64>().0.iter().enumerate() {
                let red = if active.contains(&(y as u32)) { 1. } else { 0. };
                assert!(row.iter().all(|pixel| pixel[0] == red), "row {y}");
            }
            registry.retire(handle);
            drop(frame);
        }
    }
}

#[test]
#[cfg(feature = "gpu-tests")]
fn opaque_srgb_upload_matches_linear_reference_on_a_scaled_dark_gradient() {
    use reel_core::{
        budget::OwnedBytes,
        identity::{AssetKey, ContentVersion, ResourceVersion},
    };
    use reel_ui::{
        peniko::{ImageAlphaType, ImageBrush, ImageFormat},
        resources::{ColorEncoding, ResourceRegistry},
    };

    let pool = pool();
    let mut registry = ResourceRegistry::new(6, 65536).unwrap();
    let mut images = Vec::new();
    let size = [64, 4]; // The opaque rows match WGPU's copy alignment.
    let bytes = size.into_iter().product::<u32>() as usize * 4;
    for alpha in [255, 128] {
        let mut pixels = (0..bytes / 4)
            .flat_map(|i| {
                let i = ((i % size[0] as usize + i / size[0] as usize * 8) % 32) as u8;
                [i * 3, i * 2, i, 255]
            })
            .collect::<Vec<_>>();
        // The translucent texel lies outside the sampled and filtered source window.
        pixels[bytes - 1] = alpha;
        let handle = registry
            .register_image(
                ResourceVersion {
                    key: AssetKey(format!("scaled-gradient-{alpha}")),
                    version: ContentVersion([alpha; 32]),
                },
                OwnedBytes::new(pixels, pool.reserve(bytes as u64).unwrap()).unwrap(),
                size,
                ImageFormat::Rgba8,
                ImageAlphaType::Alpha,
                ColorEncoding::Srgb,
            )
            .unwrap();
        let mut scene = Scene::new();
        scene.draw(Draw::Fill {
            transform: Affine::scale(20.),
            fill_rule: Default::default(),
            brush: Brush::Image(ImageBrush::new(crate::test_support::image_data(
                &registry.acquire(handle).unwrap(),
            )))
            .into(),
            brush_transform: None,
            shape: Geometry::Rect(Rect::new(0., 0., 4., 3.)),
            composite: Composite::default(),
        });
        let frame = frame_from_widget(
            RecordWidget::new(scene),
            registry.freeze(&[handle], &pool).unwrap(),
            &pool,
        );
        let mut renderer = renderer(Default::default());
        let prepared = renderer.prepare(&frame).unwrap();
        let image = &prepared.images[&handle];
        let expected = if alpha == 255 {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba16Float
        };
        assert_eq!(image.texture.format(), expected);
        assert_eq!(
            image.residency.as_ref().unwrap().bytes(),
            u64::from(size.into_iter().product::<u32>() * expected.block_copy_size(None).unwrap())
        );
        images.push(renderer.readback(prepared).unwrap());
    }
    let [compact, reference] = images.as_slice() else {
        unreachable!()
    };
    assert!(
        reference.iter().any(|pixel| pixel[0] > 0.01),
        "the reference must draw the gradient"
    );
    let max_delta = compact
        .iter()
        .zip(reference)
        .flat_map(|(a, b)| a.iter().zip(b).map(|(a, b)| (a - b).abs()))
        .fold(0., f32::max);
    eprintln!("aligned opaque image upload max_linear_delta={max_delta}");
    assert!(max_delta <= 0.002, "linear color error {max_delta}");
}

#[test]
#[cfg(feature = "gpu-tests")]
fn cold_restore_batches_survive_cancel_and_release_only_completed_staging() {
    let size = [1920, 1080];
    let (frame, mut registry, handles) = image_restore_fixture(size, true);
    let resident = u64::from(size[0]) * u64::from(size[1]) * 8;
    let mut renderer = renderer(crate::gpu::GpuLimits {
        resource_bytes: 64 << 20,
        // Exercise residency pressure independently of the per-prepare work quota.
        image_upload_bytes_per_prepare: 3 * resident,
        ..Default::default()
    });
    assert!(matches!(
        renderer.prepare(&frame),
        Err(GpuError::Pressure { .. })
    ));
    counts(&renderer, 2);
    assert_eq!(renderer.usage().resources, 4 * resident);
    assert!(
        renderer.has_pending(),
        "upload progress must wake a frame which was never submitted"
    );
    assert!(matches!(
        renderer.prepare(&frame),
        Err(GpuError::Pressure { .. })
    ));
    counts(&renderer, 2); // Retrying before completion does not recreate textures.
    renderer.release_idle();
    assert_eq!(renderer.usage().resources, 4 * resident);
    renderer
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    assert_eq!(
        renderer.usage().resources,
        4 * resident,
        "callbacks do not retire accounting"
    );
    assert!(
        renderer.poll().unwrap().is_empty(),
        "uploads have no presentation identity"
    );
    assert_eq!(renderer.usage().resources, 4 * resident);
    renderer.release_idle(); // Completed staging is now cached and reclaimable.
    assert_eq!(renderer.usage().resources, 2 * resident);
    let first = renderer.prepare(&frame).unwrap();
    counts(&renderer, 3);
    drop(first); // Cancelled rendering retains independently submitted uploads.
    let second = renderer.prepare(&frame).unwrap();
    counts(&renderer, 3);
    renderer.submit(second).unwrap();
    renderer
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    assert_eq!(renderer.poll().unwrap().len(), 1);
    assert_eq!(renderer.usage().resources, 4 * resident);
    renderer.images.clear_staging_and_retired();
    assert_eq!(renderer.usage().resources, 3 * resident);
    let reused = renderer.prepare(&frame).unwrap();
    let pixels = renderer.readback(reused).unwrap();
    assert!(pixels.iter().enumerate().all(|(index, p)| {
        let mut expected = [0., 0., 0., 1.];
        expected[((index % 64) / 20).min(2)] = 1.;
        p.iter().zip(expected).all(|(a, b)| (*a - b).abs() < 0.006)
    }));
    counts(&renderer, 3);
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
#[cfg(feature = "gpu-tests")]
fn cold_upload_progress_with_one_submission_slot() {
    let (frame, mut registry, handles) = image_restore_fixture([4, 4], true);
    // Retirement prevents new registry leases, not rendering with the immutable
    // frame's existing leases. A transition/capture can require exactly this.
    for handle in handles {
        assert!(registry.retire(handle));
    }
    let mut renderer = renderer(crate::gpu::GpuLimits {
        max_inflight: 1,
        ..Default::default()
    });
    assert!(matches!(renderer.prepare(&frame), Err(GpuError::Busy)));
    counts(&renderer, 3);
    renderer
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    assert!(renderer.poll().unwrap().is_empty());
    renderer.submit(renderer.prepare(&frame).unwrap()).unwrap();
    renderer
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    assert_eq!(renderer.poll().unwrap().len(), 1);
    counts(&renderer, 3);
    drop(frame);
    renderer.poll().unwrap();
    empty(&renderer); // The cache does not own decoded pixels after completion.
}

#[test]
#[cfg(all(feature = "gpu-tests", not(target_arch = "wasm32")))]
fn adaptive_uploads_warm_one_initial_batch_per_buffer_and_resume_the_partial_image() {
    let mut renderer = renderer(crate::gpu::GpuLimits {
        image_upload_bytes_per_prepare: 8 << 20,
        ..Default::default()
    });
    // Make the conversion fit the time target on any device.
    renderer.set_image_upload_target(Some(std::time::Duration::MAX));
    renderer
        .images
        .prepare_staging(&renderer.gpu, &renderer.budgets, 8 << 20)
        .unwrap();
    assert_eq!(renderer.usage().resources, 2 * (4 << 20));

    // Three 3 MiB images. The initial 4 MiB batch splits the second image.
    let (frame, _, _) = image_restore_fixture([768, 512], true);
    assert!(matches!(renderer.prepare(&frame), Err(GpuError::Preparing)));
    renderer.release_idle();
    renderer
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    renderer.poll().unwrap();
    // A repeated display report must preserve the estimate for the remaining 5 MiB.
    renderer.set_image_upload_target(Some(std::time::Duration::MAX));
    let prepared = renderer.prepare(&frame).unwrap();
    assert_eq!(prepared.images.len(), 3);
    assert_eq!(renderer.gpu.upload_creations.snapshot()[0], 3);
}

#[test]
#[cfg(feature = "gpu-tests")]
fn image_upload_slices_share_one_prepare_quota_and_release_abandoned_work() {
    let (frame, mut registry, handles) = image_restore_fixture([64, 64], true);
    let mut renderer = renderer(crate::gpu::GpuLimits {
        max_inflight: 1,
        image_upload_bytes_per_prepare: 1024, // Two 512-byte rows, across all images.
        ..Default::default()
    });
    let mut attempts = 0;
    loop {
        attempts += 1;
        let before = renderer.gpu.upload_creations.snapshot();
        let result = renderer.prepare(&frame);
        let after = renderer.gpu.upload_creations.snapshot();
        assert!(
            after[1] - before[1] <= 1,
            "one slice, even at image boundaries"
        );
        match result {
            Ok(prepared) => {
                drop(prepared);
                break;
            }
            Err(error) => assert!(
                matches!(error, GpuError::Preparing | GpuError::Busy),
                "work slicing must not reclaim caches: {error:?}"
            ),
        }
        assert!(renderer.has_pending());
        assert!(renderer.has_pending_image_uploads());
        renderer
            .gpu
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        renderer.poll().unwrap();
        assert!(!renderer.has_pending_image_uploads());
        assert!(attempts <= 97);
    }
    assert_eq!(attempts, 97); // 96 slices followed by the admitted ready frame.
    assert_eq!(renderer.gpu.upload_creations.snapshot(), [3, 1, 96]);
    assert_eq!(
        renderer
            .gpu
            .upload_creations
            .geometry_retries
            .load(Ordering::Relaxed),
        0,
        "normal upload progress must not rebuild plans or clear rendering caches"
    );
    for handle in handles {
        assert!(registry.retire(handle));
    }
    drop(frame);
    renderer.poll().unwrap();
    renderer.images.clear_staging_and_retired();
    assert_eq!(renderer.usage().resources, 0);
    assert_eq!(renderer.usage().transient, 0);

    let (candidate, _, _) = image_restore_fixture([64, 64], true);
    assert!(matches!(
        renderer.prepare(&candidate),
        Err(GpuError::Preparing)
    ));
    assert!(renderer.usage().resources > 0);
    // Replacing the candidate drops its Partial; submitted staging lives only to completion.
    let plain = frame_from_widget(
        RecordWidget::new(Scene::new()),
        empty_snapshot(&pool()),
        &pool(),
    );
    assert!(matches!(renderer.prepare(&plain), Err(GpuError::Busy)));
    drop(candidate);
    renderer
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    renderer.poll().unwrap();
    renderer.images.clear_staging_and_retired();
    assert_eq!(renderer.usage().resources, 0);
    assert_eq!(renderer.usage().transient, 0);
}

#[test]
#[cfg(feature = "gpu-tests")]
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

    let (window, _, _) = image_restore_fixture([64, 64], true);
    let (screenshot, _, _) = image_restore_fixture([64, 64], true);
    let mut renderer = renderer(crate::gpu::GpuLimits {
        image_upload_bytes_per_prepare: 1024, // Two rows per turn.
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
    assert_eq!(renderer.gpu.upload_creations.snapshot()[0], 2);
    let submitted = renderer.usage().resources;
    renderer.cancel_capture_preparation(&screenshot);
    assert_eq!(renderer.usage().resources, submitted);
    drain(&mut renderer);
    renderer.images.clear_staging_and_retired();
    assert_eq!(renderer.usage().resources, 64 * 64 * 8);

    // Both consumers now request identical pixels. A stale cancellation
    // and the window giving up cannot revoke the screenshot's lease.
    capture(&mut renderer, &window);
    renderer.cancel_capture_preparation(&screenshot);
    renderer.cancel_preparation(&window);
    drain(&mut renderer);
    capture(&mut renderer, &window);
    assert_eq!(renderer.gpu.upload_creations.snapshot()[0], 2);
    renderer.cancel_capture_preparation(&window);
    drain(&mut renderer);
    renderer.images.clear_staging_and_retired();
    assert_eq!(renderer.usage().resources, 0);
    assert_eq!(renderer.usage().transient, 0);
}

#[test]
#[cfg(feature = "gpu-tests")]
fn retired_sources_keep_uploaded_pixels_for_old_frames_and_capture() {
    use reel_core::wake::WakeSignal;

    let mut renderer = renderer(Default::default());
    let (source, mut registry, handles) = image_restore_fixture([8, 8], true);
    let metadata = pool();
    let weak = source.resources().leases()[0].downgrade();
    for image in source.resources().leases() {
        image.permit_pixel_reload(Some(&metadata));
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
    assert!(
        metadata.usage().bytes > 0,
        "the device retained the uploaded sources"
    );
    for handle in handles {
        assert!(registry.retire(handle));
        assert!(registry.acquire(handle).is_err());
    }
    renderer.poll().unwrap();
    assert_eq!(metadata.usage().bytes, 0, "release the cache's own leases");
    assert!(weak.upgrade().is_none());
    assert!(!weak.is_released(), "the old frame owns its leases");
    let blank = frame(Scene::new(), &pool());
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
    assert_eq!(renderer.usage().cached_images, 3 * 8 * 8 * 8);
    assert_eq!(renderer.usage().retired_images, 0);
    let uploads = renderer.gpu.upload_creations.snapshot()[0];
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
    assert_eq!(renderer.gpu.upload_creations.snapshot()[0], uploads);
    assert!(weak.is_released());
    assert_eq!(renderer.usage().cached_images, 0);
    assert_eq!(renderer.usage().retired_images, 3 * 8 * 8 * 8);
    renderer.release_idle();
    assert_eq!(renderer.usage().retired_images, 0);
    empty(&renderer);
}

#[test]
#[cfg(feature = "gpu-tests")]
fn submitted_cached_images_release_and_restore_before_reupload() {
    use reel_core::{
        budget::OwnedBytes,
        identity::{AssetKey, ContentVersion, ResourceVersion},
    };
    use reel_ui::{
        peniko::{ImageAlphaType, ImageFormat},
        resources::{ColorEncoding, OwnedResource, ResourceLease, ResourceSnapshot},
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
    let metadata = BudgetPool::new(
        BudgetCategory::Metadata,
        QueueLimits {
            max_requests: u32::MAX,
            max_bytes: 65536,
        },
    );
    let version = ResourceVersion {
        key: AssetKey("reloadable-test".into()),
        version: ContentVersion([9; 32]),
    };
    let pixels = || {
        OwnedResource::image(
            &metadata,
            OwnedBytes::new(
                vec![255; 4 * 1024 * 1024],
                pool.reserve(4 * 1024 * 1024).unwrap(),
            )
            .unwrap(),
            [1024, 1024],
            ImageFormat::Rgba8,
            ImageAlphaType::Alpha,
            ColorEncoding::Srgb,
        )
        .unwrap()
    };
    let lease = ResourceLease::from_owned(version.clone(), pixels()).unwrap();
    let handle = lease.handle();
    let descriptor = lease.descriptor_bytes();
    let resident = descriptor + OwnedResource::PIXEL_METADATA_BYTES;
    assert_eq!(metadata.usage().bytes, resident);
    lease.permit_pixel_reload(Some(&metadata));
    let mut widget = RecordWidget::new(Scene::new());
    widget.resource_draws.push((
        lease.clone(),
        Rect::new(0., 0., 400., 300.),
        Affine::IDENTITY,
        Default::default(),
    ));
    let snapshot = ResourceSnapshot::capture(std::iter::once(Ok(lease.clone())), &pool).unwrap();
    let frame = frame_from_widget(widget, snapshot, &pool);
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
    assert_eq!(metadata.usage().bytes, resident);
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
    assert_eq!(metadata.usage().bytes, resident);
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
    assert_eq!(metadata.usage().bytes, resident);
    renderer.release_idle();
    assert!(weak.is_released());
    assert_eq!(metadata.usage().bytes, descriptor);
    drop(weak);
    assert_eq!(metadata.usage().bytes, 0);
    assert_eq!(renderer.usage().cached_images, 0);
}
