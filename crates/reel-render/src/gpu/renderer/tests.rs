//! Resource ownership, presentation and pixel regressions.
use super::*;
use crate::test_support::r01_fixture;
use r01_fixture::*;
#[cfg(feature = "gpu-tests")]
use reel_core::budget::BudgetCategory;
use reel_core::identity::FrameId;
use reel_ui::frame::{FrameBuild, FrameInfo};
use reel_ui::{
    imaging::{
        Composite,
        record::{Clip, Draw, Geometry, Scene},
    },
    kurbo::{Affine, Rect, Shape},
    peniko::{Brush, Color},
};

#[cfg(feature = "gpu-tests")]
mod atlas;
#[cfg(feature = "gpu-tests")]
mod captures;
mod nine_slice;
#[cfg(feature = "gpu-tests")]
mod pipelines;
#[cfg(feature = "gpu-tests")]
mod textures;

#[cfg(feature = "gpu-tests")]
use reel_ui::imaging::record::Group;

mod synthesis;

#[cfg(feature = "gpu-tests")]
mod glyph_gradient;

#[cfg(feature = "gpu-tests")]
fn renderer(limits: crate::gpu::GpuLimits) -> Renderer {
    Renderer::new(
        pollster::block_on(Gpu::request(
            &wgpu::Instance::default(),
            None,
            crate::gpu::DeviceGeneration(1),
            limits,
        ))
        .expect("actual adapter required"),
    )
}
fn fill(scene: &mut Scene, color: Color) {
    scene.draw(Draw::Fill {
        transform: Affine::IDENTITY,
        fill_rule: Default::default(),
        brush: color.into(),
        brush_transform: None,
        shape: Geometry::Rect(Rect::new(0., 0., 400., 300.)),
        composite: Composite::default(),
    });
}
fn workload(solids: usize, clips: usize, color: Color) -> Scene {
    let mut scene = Scene::new();
    for _ in 0..solids {
        fill(&mut scene, color);
    }
    for _ in 0..clips {
        scene.push_clip(Clip::Fill {
            transform: Affine::IDENTITY,
            // Exercise coverage textures independently of rectangular scissor clips.
            shape: Geometry::Path(Rect::new(0., 0., 400., 300.).to_path(0.1)),
            fill_rule: Default::default(),
        });
        scene.pop_clip();
    }
    scene
}
#[cfg(feature = "gpu-tests")]
fn frame(scene: Scene, pool: &BudgetPool) -> RenderFrame {
    frame_with_snapshot(scene, empty_snapshot(pool), pool)
}
#[cfg(feature = "gpu-tests")]
fn frame_with_snapshot(
    scene: Scene,
    snapshot: reel_ui::resources::ResourceSnapshot,
    pool: &BudgetPool,
) -> RenderFrame {
    frame_from_widget(RecordWidget::new(scene), snapshot, pool)
}
fn frame_from_widget(
    mut widget: RecordWidget,
    snapshot: reel_ui::resources::ResourceSnapshot,
    pool: &BudgetPool,
) -> RenderFrame {
    widget.clip = false;
    let mut bridge = widget_bridge(widget, Affine::IDENTITY);
    let mut build = FrameBuild::new(
        bridge.record(FrameId(1)).unwrap(),
        snapshot,
        FrameInfo {
            logical_size: [400., 300.],
            physical_size: [64, 48],
        },
        limits(),
        pool,
    )
    .unwrap();
    while !build.step(step_budget()).unwrap().complete {}
    build.finish().unwrap()
}

#[cfg(feature = "gpu-tests")]
fn long_text_fixture() -> (
    BudgetPool,
    reel_ui::resources::ResourceRegistry,
    reel_ui::resources::ResourceHandle,
    RenderFrame,
    reel_ui::bridge::PresentationBridge,
) {
    use reel_ui::{
        app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
        core::*,
        dpi::PhysicalSize,
        peniko::Blob,
        resources::{ResourceData, ResourceRegistry},
    };
    let pool = pool();
    let bytes = crate::test_support::LATIN_FONT.to_vec();
    let reservation = pool.reserve(bytes.len() as u64).unwrap();
    let font = Blob::from(bytes);
    let mut registry = ResourceRegistry::new(4, 65264).unwrap();
    let handle = registry
        .register(
            reel_core::identity::ResourceVersion {
                key: reel_core::identity::AssetKey("atlas-font".into()),
                version: reel_core::identity::ContentVersion([1; 32]),
            },
            ResourceData::Font(font.clone()),
            reservation,
        )
        .unwrap();
    let text = "Chat history: office ffi Reel 0123456789. ".repeat(160);
    let root = RenderRoot::new(
        NewWidget::new(
            reel_ui::widgets::Label::new(text)
                // Keep thousands of painted glyphs in the viewport now that Label
                // culls offscreen lines. Preserve the atlas/batching workload.
                .with_style(StyleProperty::FontSize(8.))
                .with_style(StyleProperty::FontStyle(
                    reel_ui::reel_text::FontStyle::Italic,
                ))
                .with_outline(Some(TextOutline {
                    width: 1.,
                    color: Color::from_rgb8(255, 0, 0),
                })),
        )
        .with_props((
            reel_ui::properties::LineBreaking::WordWrap,
            reel_ui::properties::ContentColor::new(Color::WHITE),
        )),
        |_| {},
        RenderRootOptions {
            default_properties: Arc::new(DefaultProperties::new()),
            use_system_fonts: false,
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(400, 300),
            scale_factor: 1.,
            default_font: Some(font),
        },
    );
    let mut bridge = r01_fixture::bridge(root);
    let frame = build(
        bridge.record(FrameId(1)).unwrap(),
        registry.freeze(&[handle], &pool).unwrap(),
        &pool,
    );
    (pool, registry, handle, frame, bridge)
}

#[cfg(feature = "gpu-tests")]
fn usage(renderer: &Renderer) -> [u64; 3] {
    let u = renderer.usage();
    [u.targets, u.resources, u.transient]
}

#[cfg(feature = "gpu-tests")]
fn empty(renderer: &Renderer) {
    assert!(renderer.inflight.is_empty());
    assert!(renderer.retained.pending.lock().unwrap().entries.is_empty());
    renderer.retained.inputs.clear();
    renderer.effect_results.clear();
    renderer.effect_uniforms.clear();
    renderer.targets.clear();
    renderer.coverage_targets.clear();
    renderer.geometry.clear();
    renderer.images.clear_staging_and_retired();
    let (white, brush) = renderer
        .white
        .lock()
        .unwrap()
        .as_ref()
        .map_or((0, 0), |white| {
            (
                super::super::resources::WhiteTexture::BYTES,
                white.brush.bytes(),
            )
        });
    assert_eq!(usage(renderer), [0, white, brush]);
    assert_eq!(renderer.admission.usage().tickets, 0);
    assert_eq!(
        renderer.budgets.resources.usage().tickets,
        u32::from(white != 0)
    );
}

#[test]
#[cfg(feature = "gpu-tests")]
fn rectangle_clips_share_targets_and_preserve_group_opacity() {
    let pool = pool();
    let mut scene = Scene::new();
    fill(&mut scene, Color::from_rgb8(255, 0, 0));
    for rect in [
        Rect::new(0., 0., 400., 300.),
        Rect::new(100., 50., 300., 250.),
    ] {
        scene.push_clip(Clip::Fill {
            transform: Affine::IDENTITY,
            shape: Geometry::Rect(rect),
            fill_rule: Default::default(),
        });
    }
    scene.push_group(Group {
        composite: Composite {
            alpha: 0.5,
            ..Default::default()
        },
        ..Default::default()
    });
    fill(&mut scene, Color::from_rgb8(0, 0, 255));
    scene.push_clip(Clip::Fill {
        transform: Affine::IDENTITY,
        shape: Geometry::Rect(Rect::new(150., 100., 250., 200.)),
        fill_rule: Default::default(),
    });
    fill(&mut scene, Color::from_rgb8(0, 255, 0));
    scene.pop_clip();
    scene.pop_group();
    scene.pop_clip();
    scene.pop_clip();
    scene.draw(Draw::Fill {
        transform: Affine::IDENTITY,
        fill_rule: Default::default(),
        brush: Color::WHITE.into(),
        brush_transform: None,
        shape: Geometry::Rect(Rect::new(0., 0., 50., 50.)),
        composite: Composite::default(),
    });
    let mut renderer = renderer(Default::default());
    let prepared = renderer.prepare(&frame(scene, &pool)).unwrap();
    let quality = renderer.gpu.quality([64, 48]).unwrap();
    let viewport = crate::gpu::targets::target_bytes([64, 48], quality).unwrap();
    let cropped_group = crate::gpu::targets::target_bytes([32, 32], quality).unwrap();
    assert_eq!(
        renderer.usage().targets,
        viewport + cropped_group,
        "only output and isolated opacity group need targets"
    );
    let pixels = renderer.readback(prepared).unwrap();
    for (i, pixel) in pixels.iter().enumerate() {
        let (x, y) = (i % 64, i / 64);
        let expected = if x < 8 && y < 8 {
            [1., 1., 1., 1.]
        } else if (24..40).contains(&x) && (16..32).contains(&y) {
            [0.5, 0.5, 0., 1.]
        } else if (16..48).contains(&x) && (8..40).contains(&y) {
            [0.5, 0., 0.5, 1.]
        } else {
            [1., 0., 0., 1.]
        };
        assert!(
            pixel
                .iter()
                .zip(expected)
                .all(|(a, b)| (*a - b).abs() < 0.006),
            "pixel {x},{y}: {pixel:?}"
        );
    }
    *renderer.white.lock().unwrap() = None;
    empty(&renderer);
}

fn image_restore_fixture(
    size: [u32; 2],
    capture_included: bool,
) -> (
    RenderFrame,
    reel_ui::resources::ResourceRegistry,
    Vec<reel_ui::resources::ResourceHandle>,
) {
    image_restore_fixture_with_encoding(
        size,
        capture_included,
        reel_ui::resources::ColorEncoding::Linear,
    )
}

fn image_restore_fixture_with_encoding(
    size: [u32; 2],
    capture_included: bool,
    encoding: reel_ui::resources::ColorEncoding,
) -> (
    RenderFrame,
    reel_ui::resources::ResourceRegistry,
    Vec<reel_ui::resources::ResourceHandle>,
) {
    image_restore_fixture_with_packed([size; 3], capture_included, encoding, None)
}

fn image_restore_fixture_with_packed(
    sizes: [[u32; 2]; 3],
    capture_included: bool,
    encoding: reel_ui::resources::ColorEncoding,
    packed: Option<usize>,
) -> (
    RenderFrame,
    reel_ui::resources::ResourceRegistry,
    Vec<reel_ui::resources::ResourceHandle>,
) {
    use reel_core::{
        budget::OwnedBytes,
        identity::{AssetKey, ContentVersion, ResourceVersion},
        texture::{
            TextureDescriptor, TextureFormat, TextureLayout, TexturePayload, TextureStorageLayout,
        },
    };
    use reel_ui::{
        peniko::{ImageAlphaType, ImageFormat},
        resources::ResourceRegistry,
    };
    let pool = pool();
    let mut registry = ResourceRegistry::new(3, 65264).unwrap();
    let mut handles = Vec::new();
    let mut widget = RecordWidget::new(Scene::new());
    for (index, (size, pixel)) in sizes
        .into_iter()
        .zip([[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]])
        .enumerate()
    {
        let bytes = pixel.repeat((size[0] * size[1]) as usize);
        let ticket = pool.reserve(bytes.len() as u64).unwrap();
        let version = ResourceVersion {
            key: AssetKey(format!("cache-{index}")),
            version: ContentVersion([index as u8; 32]),
        };
        let bytes = OwnedBytes::new(bytes, ticket).unwrap();
        let handle = if packed == Some(index) {
            let descriptor = TextureDescriptor {
                format: TextureFormat::Rgba8,
                layout: TextureLayout::identity(size),
                mip_count: 1,
                source_encoding: encoding,
                storage_layout: TextureStorageLayout::Linear,
            };
            registry.register_texture(version, TexturePayload::new(descriptor, bytes).unwrap())
        } else {
            registry.register_image(
                version,
                bytes,
                size,
                ImageFormat::Rgba8,
                ImageAlphaType::Alpha,
                encoding,
            )
        }
        .unwrap();
        let lease = registry.acquire(handle).unwrap();
        // Keep all three resources visible so occlusion culling cannot remove
        // the uploads and retirement work exercised by this fixture.
        let left = index as f64 * 125.;
        let right = if index == 2 { 400. } else { left + 125. };
        widget.resource_draws.push((
            lease,
            Rect::new(left, 0., right, 300.),
            Affine::IDENTITY,
            Default::default(),
        ));
        handles.push(handle);
    }
    widget.capture_included = capture_included;
    let frame = frame_from_widget(widget, registry.freeze(&handles, &pool).unwrap(), &pool);
    (frame, registry, handles)
}

#[test]
fn capture_plans_omit_excluded_image_uploads_and_isolated_targets() {
    let (frame, _, handles) = image_restore_fixture([4, 4], false);
    let normal = crate::gpu::image_plan::collect(
        [&frame].into_iter(),
        4096,
        false,
        &Default::default(),
        |_| Ok(()),
    )
    .unwrap();
    let captured = crate::gpu::image_plan::collect(
        [&frame].into_iter(),
        4096,
        true,
        &Default::default(),
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(normal.images.len(), handles.len());
    assert!(captured.images.is_empty());
    assert!(!frame.commands().is_empty());

    let pool = pool();
    let mut widget = RecordWidget::new(workload(1, 1, Color::WHITE));
    widget.opacity = 0.5;
    widget.capture_included = false;
    let frame = frame_from_widget(widget, empty_snapshot(&pool), &pool);
    assert!(
        crate::gpu::targets::target_pixels(
            &frame,
            None,
            [400, 300],
            false,
            4,
            u32::MAX,
            &crate::common::glyph_plan::Plan::default(),
            &crate::common::offscreen::Plan::default(),
            crate::common::target_plan::MaskExecution::Inline,
            &Default::default(),
            |_| Ok(())
        )
        .unwrap()
            > 400 * 300
    );
    assert_eq!(
        crate::gpu::targets::target_pixels(
            &frame,
            None,
            [400, 300],
            true,
            4,
            u32::MAX,
            &crate::common::glyph_plan::Plan::default(),
            &crate::common::offscreen::Plan::default(),
            crate::common::target_plan::MaskExecution::Inline,
            &Default::default(),
            |_| Ok(())
        )
        .unwrap(),
        400 * 300
    );
}

#[test]
#[cfg(feature = "gpu-tests")]
fn alternating_frame_quality_reuses_targets_and_preserves_pixels() {
    let pool = pool();
    let plain = frame(workload(1, 0, Color::WHITE), &pool);
    let mut nested = workload(1, 0, Color::WHITE);
    nested.push_group(Group {
        composite: Composite {
            alpha: 0.5,
            ..Default::default()
        },
        ..Default::default()
    });
    fill(&mut nested, Color::WHITE);
    nested.push_group(Group {
        composite: Composite {
            alpha: 0.5,
            ..Default::default()
        },
        ..Default::default()
    });
    fill(&mut nested, Color::WHITE);
    fill(&mut nested, Color::WHITE);
    nested.pop_group();
    fill(&mut nested, Color::WHITE);
    nested.pop_group();
    let nested = frame(nested, &pool);
    let mut renderer = renderer(crate::gpu::GpuLimits {
        target_bytes: 2 * 64 * 48 * 40,
        ..Default::default()
    });
    renderer.prepare_viewport([64, 48]).unwrap();
    let initial = renderer.usage().targets;
    assert!(
        initial > 64 * 48 * 40,
        "viewport prepares another admitted tier"
    );
    renderer.prepare_viewport([64, 48]).unwrap();
    assert_eq!(
        renderer.usage().targets,
        initial,
        "repeated configuration reuses storage"
    );
    let mut owners: [Vec<std::sync::Weak<super::super::target_cache::Allocation>>; 2] =
        Default::default();
    for iteration in 0..12 {
        let index = iteration % 2;
        let prepared = renderer
            .prepare(if index == 0 { &plain } else { &nested })
            .unwrap();
        assert_eq!(prepared.quality().samples, if index == 0 { 4 } else { 1 });
        if owners[index].is_empty() {
            owners[index] = prepared.targets.iter().map(Arc::downgrade).collect();
        } else {
            assert_eq!(owners[index].len(), prepared.targets.len());
            for (old, new) in owners[index].iter().zip(&prepared.targets) {
                assert!(
                    old.upgrade().is_some_and(|old| Arc::ptr_eq(&old, new)),
                    "returning quality recreated its target"
                );
            }
        }
        let pixels = renderer.readback(prepared).unwrap();
        assert!(pixels.iter().flatten().all(|c| (*c - 1.).abs() < 0.002));
        assert!(renderer.budgets.targets.usage().bytes <= renderer.gpu.limits.target_bytes);
    }
    renderer.gpu.check().unwrap();
}

#[test]
fn capture_global_transition_keeps_old_content_when_new_content_is_excluded() {
    use reel_ui::frame::{FrameTransition, RetainBuild};
    let pool = pool();
    let (old, _registry, _handles) = image_restore_fixture([4, 4], true);
    let mut retain = RetainBuild::new(&old, None, limits(), &pool).unwrap();
    let mut budget = step_budget();
    loop {
        let progress = retain.step(budget).unwrap();
        if progress.complete {
            break;
        }
        budget.max_units = budget.max_units.max(progress.minimum_units);
        budget.max_bytes = budget.max_bytes.max(progress.minimum_bytes);
    }
    let mut scene = Scene::new();
    fill(&mut scene, Color::WHITE);
    let mut widget = RecordWidget::new(scene);
    widget.capture_included = false;
    let mut bridge = widget_bridge(widget, Affine::IDENTITY);
    let mut build = FrameBuild::new(
        bridge.record(FrameId(1)).unwrap(),
        empty_snapshot(&pool),
        FrameInfo {
            logical_size: [400., 300.],
            physical_size: [64, 48],
        },
        limits(),
        &pool,
    )
    .unwrap();
    build
        .set_transitions(vec![FrameTransition {
            root: None,
            previous: retain.finish().unwrap(),
            progress: 0.5,
            mask: None,
        }])
        .unwrap();
    while !build.step(step_budget()).unwrap().complete {}
    let frame = build.finish().unwrap();
    let images = crate::gpu::image_plan::collect(
        std::iter::once(&frame),
        8192,
        true,
        &Default::default(),
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(
        images.images.len(),
        3,
        "old accepted drawing remains an input to the blend"
    );
    assert!(
        crate::gpu::targets::target_pixels(
            &frame,
            None,
            [64, 48],
            true,
            4,
            u32::MAX,
            &crate::common::glyph_plan::Plan::default(),
            &crate::common::offscreen::Plan::default(),
            crate::common::target_plan::MaskExecution::Inline,
            &Default::default(),
            |_| Ok(())
        )
        .unwrap()
            > 64 * 48
    );
}

#[test]
#[cfg(feature = "gpu-tests")]
fn retained_transition_reuploads_retired_images_and_releases_them_after_completion() {
    use reel_ui::frame::{FrameTransition, RetainBuild};
    let pool = pool();
    let (old, mut registry, handles) = image_restore_fixture([4, 4], true);
    let mut retaining = RetainBuild::new(&old, None, limits(), &pool).unwrap();
    let mut budget = step_budget();
    loop {
        let progress = retaining.step(budget).unwrap();
        if progress.complete {
            break;
        }
        budget.max_units = budget.max_units.max(progress.minimum_units);
        budget.max_bytes = budget.max_bytes.max(progress.minimum_bytes);
    }
    let previous = retaining.finish().unwrap();
    let saved = previous.snapshot(|_| None).unwrap();
    let mut restore = saved.restore_begin(limits(), &pool).unwrap();
    let mut budget = step_budget();
    loop {
        let progress = restore.step(budget).unwrap();
        if progress.build.complete {
            break;
        }
        budget.max_units = budget.max_units.max(progress.build.minimum_units);
        budget.max_bytes = budget.max_bytes.max(progress.build.minimum_bytes);
    }
    let restored = restore.finish().unwrap();
    for handle in handles {
        registry.retire(handle);
    }
    drop(old);
    drop(previous);
    drop(saved);
    drop(registry);
    let mut scene = Scene::new();
    fill(&mut scene, Color::from_rgba8(255, 0, 0, 128));
    let mut widget = RecordWidget::new(scene);
    widget.clip = false;
    let mut bridge = widget_bridge(widget, Affine::IDENTITY);
    let mut build = FrameBuild::new(
        bridge.record(FrameId(1)).unwrap(),
        empty_snapshot(&pool),
        FrameInfo {
            logical_size: [400., 300.],
            physical_size: [64, 48],
        },
        limits(),
        &pool,
    )
    .unwrap();
    build
        .set_transitions(vec![FrameTransition {
            root: None,
            previous: restored,
            progress: 0.5,
            mask: None,
        }])
        .unwrap();
    while !build.step(step_budget()).unwrap().complete {}
    let frame = build.finish().unwrap();
    let mut renderer = renderer(Default::default());
    assert!(matches!(renderer.prepare(&frame), Err(GpuError::Preparing)));
    renderer
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    renderer.poll().unwrap();
    let prepared = renderer.prepare(&frame).unwrap();
    assert_eq!(prepared.transition_reads.len(), 1);
    let retained_owner = prepared.transition_reads[0].allocation().clone();
    renderer.cancel_preparations();
    assert!(retained_owner.is_pinned());
    let pixels = renderer.readback(prepared).unwrap();
    assert!(!retained_owner.is_pinned());
    drop(retained_owner);
    assert!(pixels.iter().enumerate().all(|(index, pixel)| {
        let mut expected = [128. / 255. * 0.5, 0., 0., (128. / 255. + 1.) * 0.5];
        expected[((index % 64) / 20).min(2)] += 0.5;
        pixel
            .iter()
            .zip(expected)
            .all(|(a, b)| (*a - b).abs() < 0.006)
    }));
    drop(frame);
    renderer.poll().unwrap();
    renderer.images.clear_staging_and_retired();
    assert_eq!(renderer.usage().resources, 8);
    // Retained preparation keeps reusable targets and queue capacity until teardown.
    let budgets = [
        renderer.budgets.targets.clone(),
        renderer.budgets.resources.clone(),
        renderer.budgets.transient.clone(),
    ];
    drop(renderer);
    for budget in budgets {
        assert_eq!(budget.usage().bytes, 0);
        assert_eq!(budget.usage().tickets, 0);
    }
}

mod text;
mod uploads;
