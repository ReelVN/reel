//! Actual device regressions; counters are compiled only into the library test build.
use super::super::*;
use crate::test_support::r01_fixture;
use r01_fixture::*;
use reel_core::identity::FrameId;
use reel_ui::frame::{FrameBuild, FrameInfo};
use reel_ui::{
    imaging::{
        Composite,
        record::{Draw, Geometry, Group, Scene},
    },
    kurbo::{Affine, Rect},
    peniko::Color,
};
use std::time::{Duration, Instant};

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
fn scene(color: Color) -> Scene {
    let mut scene = Scene::new();
    scene.draw(Draw::Fill {
        transform: Affine::IDENTITY,
        fill_rule: Default::default(),
        brush: color.into(),
        brush_transform: None,
        shape: Geometry::Rect(Rect::new(0., 0., 400., 300.)),
        composite: Composite::default(),
    });
    scene
}
fn frame(scene: Scene, size: [u32; 2], pool: &BudgetPool) -> RenderFrame {
    let mut widget = RecordWidget::new(scene);
    widget.clip = false;
    let mut bridge = widget_bridge(widget, Affine::IDENTITY);
    let mut build = FrameBuild::new(
        bridge.record(FrameId(1)).unwrap(),
        empty_snapshot(pool),
        FrameInfo {
            logical_size: [400., 300.],
            physical_size: size,
        },
        limits(),
        pool,
    )
    .unwrap();
    while !build.step(step_budget()).unwrap().complete {}
    build.finish().unwrap()
}
#[test]
fn nv12_submit_holds_producers_until_completion_across_format_changes() {
    use reel_core::{
        budget::BudgetTicket,
        identity::{AssetKey, ContentVersion, ResourceVersion},
        image::{Yuv420Image, Yuv420Layout, Yuv420Storage, YuvColor, YuvMatrix, YuvTransfer},
    };
    use reel_ui::{
        core::NewWidget,
        frame::ImageAlphaLayout,
        kurbo::{Point, Size},
        resources::{ResourceRegistry, ResourceSnapshot},
        widgets::Image,
    };
    #[derive(Debug)]
    struct Pixels {
        planes: [Vec<u8>; 3],
        _ticket: BudgetTicket,
    }
    impl Yuv420Storage for Pixels {
        fn plane(&self, i: usize) -> &[u8] {
            &self.planes[i]
        }
    }
    let pool = pool();
    let make_frame = |layout, version| {
        let (planes, strides) = match layout {
            Yuv420Layout::Planar => ([vec![16; 32], vec![128; 8], vec![128; 8]], [4, 2, 2]),
            // Last rows intentionally have no trailing padding.
            Yuv420Layout::Nv12 => ([vec![16; 60], vec![128; 28], vec![]], [8, 8, 0]),
        };
        let bytes = planes.iter().map(|p| p.len() as u64).sum();
        let pixels = Arc::new(Pixels {
            planes,
            _ticket: pool.reserve(bytes).unwrap(),
        });
        let weak = Arc::downgrade(&pixels);
        let image = Yuv420Image::with_layout(
            [4, 8],
            YuvColor {
                matrix: YuvMatrix::Bt601,
                full_range: false,
                transfer: YuvTransfer::Bt709,
            },
            layout,
            strides,
            pixels,
        )
        .unwrap();
        let mut registry = ResourceRegistry::new(1, 64 << 10).unwrap();
        let handle = registry
            .register_yuv420(
                ResourceVersion {
                    key: AssetKey(format!("video-{version}")),
                    version: ContentVersion([version; 32]),
                },
                image,
            )
            .unwrap();
        let mut widget = RecordWidget::new(Scene::new());
        widget.inner.add(
            NewWidget::new(
                Image::from_resource(registry.acquire(handle).unwrap())
                    .with_alpha_layout(ImageAlphaLayout::TopBottom),
            ),
            Point::ZERO,
            Size::new(400., 300.),
        );
        let mut bridge = widget_bridge(widget, Affine::IDENTITY);
        let snapshot =
            ResourceSnapshot::capture([registry.acquire(handle)].into_iter(), &pool).unwrap();
        let mut build = FrameBuild::new(
            bridge.record(FrameId(version.into())).unwrap(),
            snapshot,
            FrameInfo {
                logical_size: [400., 300.],
                physical_size: [400, 300],
            },
            limits(),
            &pool,
        )
        .unwrap();
        while !build.step(step_budget()).unwrap().complete {}
        (build.finish().unwrap(), weak)
    };
    // Keep two submitted pictures and their upload batches alive together.
    let mut renderer = renderer(crate::gpu::GpuLimits {
        max_inflight: 4,
        ..Default::default()
    });
    let (first, first_pixels) = make_frame(Yuv420Layout::Nv12, 1u8);
    let prepared = renderer.prepare(&first).unwrap();
    renderer.submit(prepared).unwrap();
    drop(first);
    assert!(
        first_pixels.upgrade().is_some(),
        "submission owns the producer lease"
    );
    let (second, second_pixels) = make_frame(Yuv420Layout::Nv12, 2);
    let prepared = renderer.prepare(&second).unwrap();
    renderer.submit(prepared).unwrap();
    drop(second);
    renderer
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    renderer.poll().unwrap();
    assert!(first_pixels.upgrade().is_none());
    assert!(second_pixels.upgrade().is_none());
    let (planar, _) = make_frame(Yuv420Layout::Planar, 3);
    let prepared = renderer.prepare(&planar).unwrap();
    renderer.submit(prepared).unwrap();
    drop(planar);
    renderer
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    renderer.poll().unwrap();
    let (third, third_pixels) = make_frame(Yuv420Layout::Nv12, 4);
    let settled = renderer.usage().transient;
    let prepared = renderer.prepare(&third).unwrap();
    renderer.submit(prepared).unwrap();
    drop(third);
    renderer
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    renderer.poll().unwrap();
    assert!(third_pixels.upgrade().is_none());
    assert!(!renderer.has_pending_image_uploads());
    assert_eq!(renderer.usage().transient, settled);
    renderer.images.clear_staging_and_retired();
    assert!(renderer.usage().transient < settled);
    assert_eq!(pool.usage().bytes, 0);
}

#[test]
fn zero_progress_transition_prepares_custom_mask_before_acceptance() {
    use reel_ui::{
        core::PaintImageMask,
        frame::{FrameTransition, RetainBuild},
        stage::{MaskOp, MaskProgram},
    };
    let mut renderer = renderer(Default::default());
    let pool = pool();
    let old = frame(scene(Color::BLACK), [400, 300], &pool);
    let mut retain = RetainBuild::new(&old, None, limits(), &pool).unwrap();
    while !retain.step(step_budget()).unwrap().complete {}
    let previous = retain.finish().unwrap();
    let program = MaskProgram::new(vec![MaskOp::Parameter(0)], vec![]).unwrap();
    let build_transition = |progress| {
        let mut widget = RecordWidget::new(scene(Color::WHITE));
        widget.clip = false;
        let mut bridge = widget_bridge(widget, Affine::IDENTITY);
        let mut build = FrameBuild::new(
            bridge.record(FrameId(1)).unwrap(),
            empty_snapshot(&pool),
            FrameInfo {
                logical_size: [400., 300.],
                physical_size: [400, 300],
            },
            limits(),
            &pool,
        )
        .unwrap();
        build
            .set_transitions(vec![FrameTransition {
                root: None,
                previous: previous.clone(),
                progress,
                mask: Some(PaintImageMask {
                    program: program.clone(),
                    images: Vec::new().into(),
                    bounds: Rect::new(0., 0., 400., 300.),
                    parameters: [0.; 5],
                }),
            }])
            .unwrap();
        while !build.step(step_budget()).unwrap().complete {}
        build.finish().unwrap()
    };
    let prepare = |renderer: &mut Renderer, frame: &RenderFrame| {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            match renderer.prepare(frame) {
                Ok(prepared) => break prepared,
                Err(GpuError::Preparing) if Instant::now() < deadline => {
                    renderer
                        .gpu
                        .device
                        .poll(wgpu::PollType::wait_indefinitely())
                        .unwrap();
                    renderer.poll().unwrap();
                }
                Err(error) => panic!("transition preparation failed: {error:?}"),
            }
        }
    };
    let zero = build_transition(0.);
    let prepared = prepare(&mut renderer, &zero);
    let quality = prepared.quality();
    drop(prepared);
    let pipelines = renderer.pipelines.get(&renderer.gpu, quality).unwrap();
    assert_eq!(
        pipelines.masks.len(),
        1,
        "the zero-progress candidate must already own its compiled mask"
    );
    let first = pipelines
        .masks
        .get(
            &renderer.gpu,
            quality,
            &program,
            [0.; 5],
            crate::gpu::mask::Pass::Transition,
            &renderer.budgets.resources,
        )
        .unwrap();
    let middle = build_transition(0.5);
    drop(prepare(&mut renderer, &middle));
    let second = pipelines
        .masks
        .get(
            &renderer.gpu,
            quality,
            &program,
            [0.; 5],
            crate::gpu::mask::Pass::Transition,
            &renderer.budgets.resources,
        )
        .unwrap();
    assert!(Arc::ptr_eq(&first.pipeline, &second.pipeline));
    let overlay = pipelines
        .masks
        .get(
            &renderer.gpu,
            quality,
            &program,
            [0.; 5],
            crate::gpu::mask::Pass::SourceOver,
            &renderer.budgets.resources,
        )
        .unwrap();
    assert!(
        !Arc::ptr_eq(&first.pipeline, &overlay.pipeline),
        "an overlay cannot reuse the transition's replacement blend state"
    );
    drop((zero, middle));
    drop(program);
    pipelines.masks.prune();
    assert_eq!(
        pipelines.masks.len(),
        0,
        "custom programs still release their cache metadata"
    );
}

#[test]
fn subtree_blend_pixels_preserve_transparency_and_nested_opacity() {
    use reel_ui::peniko::{BlendMode, Compose, Mix};
    let pool = pool();
    let mut renderer = renderer(Default::default());
    eprintln!("blend adapter={:?}", renderer.gpu.adapter.get_info());
    let linear = |v: f32| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    for backdrop_alpha in [0, 64, 192, 255] {
        for (blend, mode) in [
            (BlendMode::default(), 0),
            (BlendMode::new(Mix::Normal, Compose::PlusLighter), 1),
            (Mix::Multiply.into(), 2),
            (Mix::Screen.into(), 3),
            (Mix::Difference.into(), 9),
        ] {
            let mut drawing = Scene::new();
            drawing.push_group(Group {
                composite: Composite {
                    alpha: 0.5,
                    ..Default::default()
                },
                ..Default::default()
            });
            drawing.append_transformed(
                &scene(Color::from_rgba8(64, 128, 192, backdrop_alpha)),
                Affine::IDENTITY,
            );
            drawing.push_group(Group {
                composite: Composite { alpha: 0.75, blend },
                ..Default::default()
            });
            drawing.append_transformed(
                &scene(Color::from_rgba8(192, 96, 32, 192)),
                Affine::IDENTITY,
            );
            drawing.pop_group();
            drawing.pop_group();
            let frame = frame(drawing, [400, 300], &pool);
            let pixels = renderer
                .readback(renderer.prepare(&frame).unwrap())
                .unwrap();
            let sa = 192. / 255. * 0.75;
            let da = backdrop_alpha as f32 / 255.;
            let expected: [f32; 4] = std::array::from_fn(|i| {
                if i == 3 {
                    return 0.5
                        * if mode == 1 {
                            (sa + da).min(1.)
                        } else {
                            sa + da * (1. - sa)
                        };
                }
                let s = linear([192., 96., 32.][i] / 255.) * sa;
                let d = linear([64., 128., 192.][i] / 255.) * da;
                0.5 * match mode {
                    0 => s + d * (1. - sa),
                    1 => (s + d).min(1.),
                    2 => s * d + s * (1. - da) + d * (1. - sa),
                    3 => s + d - s * d,
                    9 => (s * da - d * sa).abs() + s * (1. - da) + d * (1. - sa),
                    _ => unreachable!(),
                }
            });
            for pixel in pixels {
                for i in 0..4 {
                    assert!(
                        (pixel[i] - expected[i]).abs() < 0.006,
                        "mode={mode} alpha={backdrop_alpha}: {pixel:?} != {expected:?}"
                    );
                }
            }
        }
    }
    empty(&renderer);
}
fn empty(renderer: &Renderer) {
    super::empty(renderer);
}

#[test]
fn subtree_blend_mask_clip_and_backdrop_fit_the_planned_target_budget() {
    use reel_ui::{
        imaging::{
            MaskMode,
            record::{AppliedMask, Clip, Mask},
        },
        peniko::Mix,
    };
    let pool = pool();
    for masked in [false, true] {
        for clipped in [false, true] {
            let mut drawing = scene(Color::from_rgb8(255, 0, 0));
            let mask = masked.then(|| {
                drawing.define_mask(Mask::new(
                    MaskMode::Alpha,
                    scene(Color::from_rgba8(255, 255, 255, 128)),
                ))
            });
            drawing.push_group(Group {
                composite: Composite {
                    alpha: 0.5,
                    blend: Mix::Screen.into(),
                },
                mask: mask.map(AppliedMask::new),
                clip: clipped.then_some(Clip::Fill {
                    transform: Affine::IDENTITY,
                    shape: Geometry::Rect(Rect::new(0., 0., 200., 300.)),
                    fill_rule: Default::default(),
                }),
                ..Default::default()
            });
            drawing.append_transformed(&scene(Color::from_rgb8(0, 0, 255)), Affine::IDENTITY);
            drawing.pop_group();
            let frame = frame(drawing, [400, 300], &pool);
            let expected_targets = if masked || clipped { 4 } else { 3 };
            let planned = crate::gpu::targets::target_pixels(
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
                |_| Ok(()),
            )
            .unwrap();
            assert_eq!(planned, expected_targets * 400 * 300);
            // Bound the physical replay by the ordinary single-sample plan.
            // The selected format can use less storage to fit padded targets.
            let target_bytes = planned * 8;
            let mut renderer = renderer(crate::gpu::GpuLimits {
                target_bytes,
                ..Default::default()
            });
            let prepared = renderer.prepare(&frame).unwrap();
            assert_eq!(prepared.quality().samples, 1);
            assert!(renderer.usage().targets <= target_bytes);
            let pixels = renderer.readback(prepared).unwrap();
            let coverage = 0.5 * if masked { 128. / 255. } else { 1. };
            for (index, pixel) in pixels.iter().enumerate() {
                let blue = if clipped && index % 400 >= 200 {
                    0.
                } else {
                    coverage
                };
                for (actual, expected) in pixel.iter().zip([1., 0., blue, 1.]) {
                    assert!(
                        (*actual - expected).abs() < 0.006,
                        "{pixel:?}, mask={masked}, clip={clipped}"
                    );
                }
            }
            empty(&renderer);
        }
    }
}

#[test]
fn subtree_invert_pixels_preserve_alpha_nesting_and_siblings() {
    use reel_ui::{
        core::Widget,
        kurbo::{Point, Size},
    };
    let pool = pool();
    let mut renderer = renderer(Default::default());
    eprintln!("invert adapter={:?}", renderer.gpu.adapter.get_info());
    let build_widget = |widget| {
        let mut bridge = widget_bridge(widget, Affine::IDENTITY);
        build(
            bridge.record(FrameId(1)).unwrap(),
            empty_snapshot(&pool),
            &pool,
        )
    };
    // Two overlapping translucent children must be inverted after composition.
    let mut painted = scene(Color::from_rgba8(128, 64, 32, 128));
    painted.append_transformed(
        &scene(Color::from_rgba8(32, 128, 64, 128)),
        Affine::IDENTITY,
    );
    let mut widget = RecordWidget::new(painted);
    widget.clip = false;
    widget.opacity = 0.5;
    widget.invert = 1.;
    let frame = build_widget(widget);
    assert_eq!(
        frame
            .commands()
            .iter()
            .filter(|c| matches!(c.op, reel_ui::frame::FrameOp::PushGroup(_)))
            .count(),
        1,
        "opacity and inversion share one compositing group"
    );
    let pixels = renderer
        .readback(renderer.prepare(&frame).unwrap())
        .unwrap();
    let linear = |v: f32| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let encoded = |v: f32| {
        if v <= 0.0031308 {
            v * 12.92
        } else {
            1.055 * v.powf(1. / 2.4) - 0.055
        }
    };
    let a = 128. / 255.;
    let alpha = a + a * (1. - a);
    let expected: [f32; 4] = std::array::from_fn(|i| {
        if i == 3 {
            return alpha * 0.5;
        }
        let first = [128., 64., 32.][i] / 255.;
        let second = [32., 128., 64.][i] / 255.;
        let composed = (linear(second) * a + linear(first) * a * (1. - a)) / alpha;
        linear(1. - encoded(composed)) * alpha * 0.5
    });
    for pixel in &pixels {
        for i in 0..4 {
            assert!(
                (pixel[i] - expected[i]).abs() < 0.006,
                "{pixel:?} != {expected:?}"
            );
        }
    }
    let mut outer = RecordWidget::new(Scene::new());
    outer.clip = false;
    let mut parent = RecordWidget::new(Scene::new());
    parent.clip = false;
    parent.invert = 1.;
    let mut child = RecordWidget::new(scene(Color::from_rgb8(128, 64, 32)));
    child.clip = true;
    child.inner.clip = Rect::new(0., 0., 100., 100.);
    child.invert = 1.;
    parent
        .inner
        .add(child.prepare(), Point::ZERO, Size::new(100., 100.));
    outer
        .inner
        .add(parent.prepare(), Point::ZERO, Size::new(100., 100.));
    let mut sibling = RecordWidget::new(scene(Color::from_rgb8(32, 128, 64)));
    sibling.clip = true;
    sibling.inner.clip = Rect::new(0., 0., 100., 100.);
    outer.inner.add(
        sibling.prepare(),
        Point::new(200., 0.),
        Size::new(100., 100.),
    );
    let frame = build_widget(outer);
    let pixels = renderer
        .readback(renderer.prepare(&frame).unwrap())
        .unwrap();
    for (x, rgb) in [(50, [128., 64., 32.]), (250, [32., 128., 64.])] {
        let p = pixels[50 * 400 + x];
        for i in 0..3 {
            assert!(
                (p[i] - linear(rgb[i] / 255.)).abs() < 0.006,
                "nested/sibling {p:?}"
            );
        }
        assert!((p[3] - 1.).abs() < 0.006);
    }
    assert_eq!(
        pixels[150 * 400 + 150],
        [0.; 4],
        "transparent pixels stay transparent"
    );
}

#[test]
fn subtree_invert_and_image_threshold_share_composite() {
    use reel_core::{
        budget::OwnedBytes,
        identity::{AssetKey, ContentVersion, ResourceVersion},
    };
    use reel_ui::{
        core::PaintImageMask,
        peniko::{ImageAlphaType, ImageFormat},
        resources::{ColorEncoding, ResourceRegistry},
    };
    let pool = pool();
    let mut registry = ResourceRegistry::new(1, 65536).unwrap();
    let handle = registry
        .register_image(
            ResourceVersion {
                key: AssetKey("invert-mask".into()),
                version: ContentVersion([1; 32]),
            },
            OwnedBytes::new(vec![48, 96, 192, 128], pool.reserve(4).unwrap()).unwrap(),
            [1, 1],
            ImageFormat::Rgba8,
            ImageAlphaType::Alpha,
            ColorEncoding::Srgb,
        )
        .unwrap();
    let lease = registry.acquire(handle).unwrap();
    let mut renderer = renderer(Default::default());
    let program = reel_ui::stage::MaskProgram::image("mask".into());
    for (progress, invert) in [
        (0., false),
        (0.2, false),
        (0.5, false),
        (0.5, true),
        (1., false),
    ] {
        let mut widget = RecordWidget::new(scene(Color::from_rgb8(255, 0, 0)));
        widget.clip = false;
        widget.invert = 1.;
        widget.opacity = 0.5;
        widget.mask = Some(PaintImageMask {
            program: program.clone(),
            images: vec![lease.clone()].into(),
            bounds: Rect::new(0., 0., 400., 300.),
            parameters: [progress, 0., 0., 0., f32::from(invert)],
        });
        let mut bridge = widget_bridge(widget, Affine::IDENTITY);
        let frame = build(
            bridge.record(FrameId(1)).unwrap(),
            registry.freeze(&[handle], &pool).unwrap(),
            &pool,
        );
        assert_eq!(
            frame
                .commands()
                .iter()
                .filter(|c| matches!(c.op, reel_ui::frame::FrameOp::PushGroup(_)))
                .count(),
            usize::from(progress != 0.),
            "zero progress suppresses the subtree; otherwise all effects share one group"
        );
        let pixels = renderer
            .readback(renderer.prepare(&frame).unwrap())
            .unwrap();
        let coverage = if progress == 0. || progress == 0.2 || invert {
            0.
        } else if progress == 1. {
            0.5
        } else {
            0.5 * 128. / 255.
        };
        for p in pixels {
            assert!(p[0].abs() < 0.006);
            assert!(
                p[1..].iter().all(|v| (*v - coverage).abs() < 0.006),
                "{p:?} at progress {progress}"
            );
        }
    }
}

#[test]
fn composed_masks_transform_sample_animate_and_retire() {
    use reel_core::{
        budget::OwnedBytes,
        identity::{AssetKey, ContentVersion, ResourceVersion},
    };
    use reel_ui::{
        core::PaintImageMask,
        peniko::{ImageAlphaType, ImageFormat},
        resources::{ColorEncoding, ResourceRegistry},
        stage::{MaskChannel, MaskOp, MaskProgram},
    };
    use std::sync::Arc;
    let pool = pool();
    let mut registry = ResourceRegistry::new(2, 65536).unwrap();
    let mut handles = Vec::new();
    let mut images = Vec::new();
    let alphas = [[0_u8, 128, 192, 255], [255_u8, 64, 128, 0]];
    for (index, values) in alphas.iter().enumerate() {
        let bytes = values
            .iter()
            .flat_map(|&a| [19, 231, 75, a])
            .collect::<Vec<_>>();
        let version = ResourceVersion {
            key: AssetKey(format!("mask-{index}")),
            version: ContentVersion([index as u8; 32]),
        };
        let handle = registry
            .register_image(
                version,
                OwnedBytes::new(bytes, pool.reserve(16).unwrap()).unwrap(),
                [2, 2],
                ImageFormat::Rgba8,
                ImageAlphaType::Alpha,
                ColorEncoding::Srgb,
            )
            .unwrap();
        images.push(registry.acquire(handle).unwrap());
        handles.push(handle);
    }
    let c = |v: f32| MaskOp::Constant(v.to_bits());
    let program = MaskProgram::new(
        vec![
            c(0.),
            c(1.),
            c(-1.),
            MaskOp::Parameter(2),
            MaskOp::Parameter(0),
            MaskOp::Sample {
                image: 0,
                channel: MaskChannel::Alpha,
                coordinates: [3, 0, 1, 1],
                repeat: 1,
            },
            MaskOp::Sample {
                image: 1,
                channel: MaskChannel::Alpha,
                coordinates: [0, 1, 1, 2],
                repeat: 0,
            },
            MaskOp::Pow(5, 2_f32.to_bits()),
            MaskOp::Multiply(6, 4),
            MaskOp::Add(7, 8),
            MaskOp::Clamp(9, 0_f32.to_bits(), 1_f32.to_bits()),
            c(0.25),
            c(0.75),
            MaskOp::Smoothstep(11, 12, 10),
            c(0.7),
            MaskOp::Multiply(13, 14),
        ],
        vec!["a".into(), "b".into()],
    )
    .unwrap();
    let transform =
        Affine::translate((20., 30.)) * Affine::rotate(0.2) * Affine::scale_non_uniform(0.75, 0.6);
    let frame = |progress, offset| {
        let mut widget = RecordWidget::new(scene(Color::WHITE));
        widget.clip = false;
        widget.mask = Some(PaintImageMask {
            program: program.clone(),
            images: images.clone().into(),
            bounds: Rect::new(0., 0., 400., 300.),
            parameters: [progress, 0., offset, 0., 0.],
        });
        let mut bridge = widget_bridge(widget, transform);
        build(
            bridge.record(FrameId(1)).unwrap(),
            registry.freeze(&handles, &pool).unwrap(),
            &pool,
        )
    };
    let sample = |values: [u8; 4], [u, v]: [f64; 2], repeat: bool| {
        // Wrap the logical coordinate before clamping the sampling footprint
        // to the source image. Atlas neighbors must not contribute at a seam.
        let x = (if repeat { u.rem_euclid(1.) } else { u }) * 2. - 0.5;
        let y = v * 2. - 0.5;
        let ix = x.floor() as i32;
        let iy = y.floor() as i32;
        let at =
            |x: i32, y: i32| values[(y.clamp(0, 1) * 2 + x.clamp(0, 1)) as usize] as f64 / 255.;
        let top = at(ix, iy) * (1. - x.fract().rem_euclid(1.))
            + at(ix + 1, iy) * x.fract().rem_euclid(1.);
        let bottom = at(ix, iy + 1) * (1. - x.fract().rem_euclid(1.))
            + at(ix + 1, iy + 1) * x.fract().rem_euclid(1.);
        top * (1. - (y - y.floor())) + bottom * (y - y.floor())
    };
    let mut renderer = renderer(Default::default());
    eprintln!("mask adapter={:?}", renderer.gpu.adapter.get_info());
    let quality = renderer.gpu.quality([400, 300]).unwrap();
    let pipelines = renderer.pipelines.get(&renderer.gpu, quality).unwrap();
    let mut pipeline_identity = None;
    for (progress, offset) in [(0., 0.), (0.4, 0.25), (1., 0.75)] {
        let frame = frame(progress, offset);
        let start = Instant::now();
        let prepared = renderer.prepare(&frame).unwrap();
        eprintln!(
            "mask prepare progress={progress} elapsed_us={}",
            start.elapsed().as_micros()
        );
        let compiled = pipelines
            .masks
            .get(
                &renderer.gpu,
                quality,
                &program,
                [0.; 5],
                crate::gpu::mask::Pass::SourceOver,
                &renderer.budgets.resources,
            )
            .unwrap();
        if let Some(weak) = &pipeline_identity {
            assert!(Arc::ptr_eq(
                &compiled.pipeline,
                &std::sync::Weak::upgrade(weak).unwrap()
            ));
        } else {
            pipeline_identity = Some(Arc::downgrade(&compiled.pipeline));
        }
        assert_eq!(pipelines.masks.len(), 1);
        let pixels = renderer.readback(prepared).unwrap();
        for y in (8..290).step_by(19) {
            for x in (8..390).step_by(23) {
                let local = transform.inverse()
                    * reel_ui::kurbo::Point::new(x as f64 + 0.5, y as f64 + 0.5);
                let uv = [local.x / 400., local.y / 300.];
                if uv
                    .iter()
                    .any(|v| v.abs() < 0.015 || (*v - 1.).abs() < 0.015)
                {
                    continue;
                }
                let expected = if uv.iter().any(|v| !(0. ..=1.).contains(v)) {
                    0.
                } else {
                    let a = sample(alphas[0], [uv[0] + offset as f64, uv[1]], true);
                    let b = sample(alphas[1], [uv[0], 1. - uv[1]], false);
                    let t = ((a * a + b * progress as f64 - 0.25) / 0.5).clamp(0., 1.);
                    t * t * (3. - 2. * t) * 0.7
                };
                assert!(
                    pixels[y * 400 + x]
                        .iter()
                        .all(|v| (*v as f64 - expected).abs() < 0.008),
                    "pixel ({x},{y}) uv={uv:?} actual={:?} expected={expected}",
                    pixels[y * 400 + x]
                );
            }
        }
    }
    let equivalent =
        MaskProgram::new(program.operations().to_vec(), vec!["c".into(), "d".into()]).unwrap();
    let compiled = pipelines
        .masks
        .get(
            &renderer.gpu,
            quality,
            &equivalent,
            [0.; 5],
            crate::gpu::mask::Pass::SourceOver,
            &renderer.budgets.resources,
        )
        .unwrap();
    assert!(
        Arc::ptr_eq(
            &compiled.pipeline,
            &pipeline_identity.as_ref().unwrap().upgrade().unwrap()
        ),
        "changing image paths preserves a shared structure pipeline"
    );
    drop(compiled);
    drop(equivalent);
    let last = frame(1., 0.75);
    let held = renderer.prepare(&last).unwrap();
    drop(last);
    drop(program);
    drop(images);
    pipelines.masks.prune();
    assert_eq!(pipelines.masks.len(), 1, "prepared frame owns the program");
    drop(held);
    let before = renderer.usage().resources;
    pipelines.masks.prune();
    assert_eq!(pipelines.masks.len(), 0);
    assert!(pipeline_identity.unwrap().upgrade().is_none());
    assert!(
        renderer.usage().resources < before,
        "released pipeline metadata refunds its ticket"
    );
    for handle in handles {
        registry.retire(handle);
    }
    renderer.poll().unwrap();
    empty(&renderer);
}

#[test]
fn mask_expression_math_edges_and_budget_admission() {
    use reel_ui::{
        core::PaintImageMask,
        stage::{MaskOp, MaskProgram},
    };
    let mut renderer = renderer(Default::default());
    let pool = pool();
    let c = |v: f32| MaskOp::Constant(v.to_bits());
    let cases = [
        (vec![c(-2.), MaskOp::Pow(0, 2_f32.to_bits())], 0.),
        (vec![c(0.), MaskOp::Pow(0, 0_f32.to_bits())], 1.),
        (
            vec![c(1.), c(0.), c(0.25), MaskOp::Smoothstep(0, 1, 2)],
            0.84375,
        ),
        (vec![c(0.5), MaskOp::Smoothstep(0, 0, 0)], 1.),
        (vec![c(0.5), c(0.49), MaskOp::Smoothstep(0, 0, 1)], 0.),
    ];
    let quality = renderer.gpu.quality([400, 300]).unwrap();
    let pipelines = renderer.pipelines.get(&renderer.gpu, quality).unwrap();
    for (operations, expected) in cases {
        let program = MaskProgram::new(operations, vec![]).unwrap();
        let mut widget = RecordWidget::new(scene(Color::WHITE));
        widget.clip = false;
        widget.mask = Some(PaintImageMask {
            program,
            images: Vec::new().into(),
            bounds: Rect::new(0., 0., 400., 300.),
            parameters: [1., 0., 0., 0., 0.],
        });
        let mut bridge = widget_bridge(widget, Affine::IDENTITY);
        let frame = build(
            bridge.record(FrameId(1)).unwrap(),
            empty_snapshot(&pool),
            &pool,
        );
        let pixels = renderer
            .readback(renderer.prepare(&frame).unwrap())
            .unwrap();
        assert!(
            pixels[150 * 400 + 200]
                .iter()
                .all(|v| (v - expected).abs() < 0.006),
            "{expected} {:?}",
            pixels[150 * 400 + 200]
        );
    }
    pipelines.masks.prune();
    assert_eq!(pipelines.masks.len(), 0);
    let program = MaskProgram::new(vec![c(0.5)], vec![]).unwrap();
    let empty = reel_core::budget::BudgetPool::new(
        reel_core::budget::BudgetCategory::GpuResource,
        reel_core::budget::QueueLimits {
            max_requests: 100,
            max_bytes: 1,
        },
    );
    assert!(matches!(
        pipelines.masks.get(
            &renderer.gpu,
            quality,
            &program,
            [0.; 5],
            crate::gpu::mask::Pass::SourceOver,
            &empty
        ),
        Err(GpuError::Budget { .. })
    ));
    assert_eq!(empty.usage().bytes, 0);
    assert_eq!(pipelines.masks.len(), 0);
    let too_many = renderer
        .gpu
        .device
        .limits()
        .max_sampled_textures_per_shader_stage as usize;
    let program = MaskProgram::new(
        vec![c(0.5)],
        (0..too_many).map(|i| format!("image{i}").into()).collect(),
    )
    .unwrap();
    assert!(matches!(
        pipelines
            .masks
            .get(
                &renderer.gpu,
                quality,
                &program,
                [0.; 5], crate::gpu::mask::Pass::SourceOver,
                &renderer.budgets.resources
            ),
        Err(GpuError::Budget {
            domain: "mask texture bindings",
            category: None,
            requested,
            available,
        }) if requested == too_many as u64 + 3 && available == too_many as u64
    ));
    assert_eq!(pipelines.masks.len(), 0);
    // Admission rejection leaves the renderer usable for the previously accepted content.
    let plain = frame(scene(Color::WHITE), [400, 300], &pool);
    let pixels = renderer
        .readback(renderer.prepare(&plain).unwrap())
        .unwrap();
    assert!(pixels[0].iter().all(|v| (*v - 1.).abs() < 0.006));
}
