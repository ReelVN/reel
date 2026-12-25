//! Resource ownership, presentation and pixel regressions.
use super::*;
use reel_core::budget::BudgetPool;
use crate::test_support::r01_fixture;
use r01_fixture::*;
use reel_core::identity::FrameId;
use reel_ui::frame::{FrameInfo};
use reel_ui::{
    imaging::{
        Composite,
        record::{Draw, Geometry, Scene},
    },
    kurbo::{Affine, Rect},
    peniko::Brush,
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
use reel_ui::{
    imaging::record::{Group, Clip},
    kurbo::Shape,
    peniko::Color,
};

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
#[cfg(feature = "gpu-tests")]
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
#[cfg(feature = "gpu-tests")]
fn white_scene() -> Scene {
    let mut scene = Scene::new();
    fill(&mut scene, Color::WHITE);
    scene
}
#[cfg(feature = "gpu-tests")]
fn frame(scene: Scene) -> RenderFrame {
    frame_with_snapshot(scene, empty_snapshot())
}
#[cfg(feature = "gpu-tests")]
fn frame_with_snapshot(
    scene: Scene,
    snapshot: reel_ui::resources::ResourceSnapshot,
) -> RenderFrame {
    frame_from_widget(RecordWidget::new(scene), snapshot)
}
#[cfg(feature = "gpu-tests")]
fn frame_from_widget(
    mut widget: RecordWidget,
    snapshot: reel_ui::resources::ResourceSnapshot,
) -> RenderFrame {
    widget.clip = false;
    let mut bridge = widget_bridge(widget, Affine::IDENTITY);
    bridge
        .record(FrameId(1))
        .unwrap()
        .compile(
            snapshot,
            FrameInfo {
                logical_size: [400., 300.],
                physical_size: [64, 48],
            },
            &[],
        )
        .unwrap()
}

fn font_fixture(
    bytes: &[u8],
) -> (
    reel_ui::peniko::Blob<u8>,
    reel_ui::resources::ResourceRegistry,
    reel_ui::resources::ResourceHandle,
) {
    use reel_ui::resources::{ResourceData, ResourceRegistry};
    let font = reel_ui::peniko::Blob::from(bytes.to_vec());
    let mut registry = ResourceRegistry::new(4).unwrap();
    let handle = registry
        .register(
            reel_core::identity::ResourceVersion {
                key: reel_core::identity::AssetKey("label-font".into()),
                version: reel_core::identity::ContentVersion([1; 32]),
            },
            ResourceData::Font(font.clone()),
        )
        .unwrap();
    (font, registry, handle)
}

fn label_bridge(
    label: reel_ui::core::NewWidget<reel_ui::widgets::Label>,
    font: &reel_ui::peniko::Blob<u8>,
) -> reel_ui::bridge::PresentationBridge {
    use reel_ui::{
        app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
        core::DefaultProperties,
        dpi::PhysicalSize,
    };
    r01_fixture::bridge(RenderRoot::new(
        label,
        |_| {},
        RenderRootOptions {
            default_properties: Arc::new(DefaultProperties::new()),
            use_system_fonts: false,
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(400, 300),
            scale_factor: 1.,
            default_font: Some(font.clone()),
        },
    ))
}

#[cfg(feature = "gpu-tests")]
fn long_text_fixture() -> (
    reel_ui::resources::ResourceRegistry,
    reel_ui::resources::ResourceHandle,
    RenderFrame,
    reel_ui::bridge::PresentationBridge,
) {
    use reel_ui::core::*;
    let (font, registry, handle) = font_fixture(crate::test_support::LATIN_FONT);
    let text = "Chat history: office ffi Reel 0123456789. ".repeat(160);
    let mut bridge = label_bridge(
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
        &font,
    );
    let frame = build(
        bridge.record(FrameId(1)).unwrap(),
        registry.freeze(&[handle]).unwrap(),
    );
    (registry, handle, frame, bridge)
}

#[cfg(feature = "gpu-tests")]
fn empty(renderer: &Renderer) {
    assert!(renderer.inflight.is_empty());
    assert!(renderer.retained.pending.lock().unwrap().is_empty());
    renderer.retained.inputs.clear();
    renderer.effect_results.clear();
    renderer.uniforms.clear();
    renderer.targets.clear();
    renderer.coverage_targets.clear();
    renderer.geometry.clear();
    renderer.images.clear_staging_and_retired();
    let white = renderer
        .white
        .lock()
        .unwrap()
        .as_ref()
        .map_or(0, |_| super::super::resources::WhiteTexture::BYTES);
    assert_eq!(renderer.usage().targets, 0);
    assert_eq!(renderer.usage().resources, white);
    assert_eq!(Arc::strong_count(&renderer.owner), 1);
}

#[test]
#[cfg(feature = "gpu-tests")]
fn rectangle_clips_share_targets_and_preserve_group_opacity() {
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
    let prepared = renderer.prepare(&frame(scene)).unwrap();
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

#[cfg(feature = "gpu-tests")]
fn image_restore_fixture(
    size: [u32; 2],
) -> (
    RenderFrame,
    reel_ui::resources::ResourceRegistry,
    Vec<reel_ui::resources::ResourceHandle>,
) {
    use reel_core::{
        budget::OwnedBytes,
        identity::{AssetKey, ContentVersion, ResourceVersion},
    };
    use reel_ui::{
        peniko::{ImageAlphaType, ImageFormat},
        resources::ResourceRegistry,
    };
    let pool = pool();
    let mut registry = ResourceRegistry::new(3).unwrap();
    let mut handles = Vec::new();
    let mut widget = RecordWidget::new(Scene::new());
    for (index, pixel) in [[255, 0, 0, 255], [0, 255, 0, 255], [0, 0, 255, 255]]
        .into_iter()
        .enumerate()
    {
        let bytes = pixel.repeat((size[0] * size[1]) as usize);
        let version = ResourceVersion {
            key: AssetKey(format!("cache-{index}")),
            version: ContentVersion([index as u8; 32]),
        };
        let bytes = OwnedBytes::new(bytes, &pool, reel_core::budget::Domain::Image).unwrap();
        let handle = registry
            .register_image(
                version,
                bytes,
                size,
                ImageFormat::Rgba8,
                ImageAlphaType::Alpha,
                reel_ui::resources::ColorEncoding::Linear,
            )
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
    let frame = frame_from_widget(widget, registry.freeze(&handles).unwrap());
    (frame, registry, handles)
}

#[test]
#[cfg(feature = "gpu-tests")]
fn alternating_frame_quality_reuses_targets_and_preserves_pixels() {
    let plain = frame(white_scene());
    let mut nested = white_scene();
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
    let nested = frame(nested);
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
        assert!(renderer.usage().targets <= renderer.gpu.limits.target_bytes);
    }
    renderer.gpu.check().unwrap();
}

#[test]
#[cfg(feature = "gpu-tests")]
fn retained_transition_reuploads_retired_images_and_releases_them_after_completion() {
    use reel_ui::frame::{FrameTransition, RetainBuild};
    let (old, mut registry, handles) = image_restore_fixture([4, 4]);
    let mut retaining = RetainBuild::new(&old, None).unwrap();
    let mut budget = step_budget();
    loop {
        let progress = retaining.step(budget).unwrap();
        if progress.complete {
            break;
        }
        budget.max_units = budget.max_units.max(progress.minimum_units);
    }
    let previous = retaining.finish().unwrap();
    let saved = previous.snapshot(|_| None).unwrap();
    let mut restore = saved.restore_begin().unwrap();
    let mut budget = step_budget();
    loop {
        let progress = restore.step(budget).unwrap();
        if progress.build.complete {
            break;
        }
        budget.max_units = budget.max_units.max(progress.build.minimum_units);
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
    let frame = bridge
        .record(FrameId(1))
        .unwrap()
        .compile(
            empty_snapshot(),
            FrameInfo {
                logical_size: [400., 300.],
                physical_size: [64, 48],
            },
            &[FrameTransition {
                root: None,
                previous: restored,
                progress: 0.5,
                mask: None,
            }],
        )
        .unwrap();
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
    let pool = renderer.budgets.clone();
    drop(renderer);
    assert_eq!(pool.usage().bytes, 0);
}

mod text;
#[cfg(feature = "gpu-tests")]
mod uploads;
