#[cfg(feature = "gpu-tests")]
use crate::gpu::{DeviceGeneration, Gpu, GpuLimits, Renderer};
use crate::test_support::r01_fixture;
use reel_core::{
    budget::OwnedBytes,
    identity::{AssetKey, ContentVersion, FrameId, ResourceVersion},
};
use reel_ui::{
    core::PaintEffect,
    frame::{FrameBuild, FrameInfo},
    imaging::record::{Draw, Geometry, Scene},
    kurbo::{Affine, Rect},
    peniko::Color,
    resources::{EffectShaderDescriptor, EffectShaderFormat, ResourceRegistry},
    stage::effect::*,
};

#[test]
#[cfg(feature = "gpu-tests")]
fn terminal_effect_submission_preserves_visible_sources_and_culls_invisible_outputs() {
    let pool = r01_fixture::pool();
    let program = crate::test_support::source_sample_program(vec![]);
    let fragment =
        crate::effect::compile_fragment(&program, crate::effect::Language::Wgsl, 16384).unwrap();
    let descriptor = EffectShaderDescriptor::with_textures(
        [4; 32],
        EffectShaderFormat::Wgsl,
        vec![],
        0,
        true,
        EffectType::Vec4,
        fragment.source.as_bytes(),
    )
    .unwrap();
    let mut registry = ResourceRegistry::new(1, 16384).unwrap();
    let handle = registry
        .register_effect_shader(
            ResourceVersion {
                key: AssetKey("terminal-contract".into()),
                version: ContentVersion(descriptor.shader_key),
            },
            descriptor,
            OwnedBytes::new(
                fragment.source.clone().into_bytes(),
                pool.reserve(fragment.source.len() as u64).unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
    for transform in [Affine::IDENTITY, Affine::translate((2000., 0.))] {
        let bounds = Rect::new(0., 0., 160., 120.);
        let mut scene = Scene::new();
        scene.draw(Draw::Fill {
            transform: Affine::IDENTITY,
            fill_rule: Default::default(),
            brush: Color::WHITE.into(),
            brush_transform: None,
            shape: Geometry::Rect(bounds),
            composite: Default::default(),
        });
        let mut widget = r01_fixture::RecordWidget::new(scene);
        widget.clip = false;
        widget.opacity = 0.37;
        widget.effect = Some(PaintEffect {
            instance: EffectInstance::new([4; 32], program.clone(), vec![]).unwrap(),
            shader: registry.acquire(handle).unwrap(),
            images: vec![],
            bounds,
            coverage_invert: false,
            resolution_scale: 1.,
        });
        let mut bridge = r01_fixture::widget_bridge(widget, transform);
        let mut build = FrameBuild::new(
            bridge.record(FrameId(1)).unwrap(),
            registry.freeze(&[handle], &pool).unwrap(),
            FrameInfo {
                logical_size: [160., 120.],
                physical_size: [160, 120],
            },
            r01_fixture::limits(),
            &pool,
        )
        .unwrap();
        while !build.step(r01_fixture::step_budget()).unwrap().complete {}
        let frame = build.finish().unwrap();
        for (format, stride) in [
            (wgpu::TextureFormat::Rgba16Float, 8),
            (wgpu::TextureFormat::Rgba8Unorm, 4),
        ] {
            let targets = if transform == Affine::IDENTITY { 2 } else { 1 };
            let bytes = targets * 160 * 120 * stride;
            let gpu = pollster::block_on(Gpu::request(
                &wgpu::Instance::default(),
                None,
                DeviceGeneration(1),
                GpuLimits {
                    target_bytes: bytes,
                    ..Default::default()
                },
            ))
            .unwrap();
            eprintln!(
                "terminal adapter={:?} f16={}",
                gpu.adapter.get_info(),
                gpu.device.features().contains(wgpu::Features::SHADER_F16)
            );
            let mut renderer = Renderer::new(gpu);
            renderer.prepare_pipelines().unwrap();
            let prepared = renderer.prepare(&frame).unwrap();
            assert_eq!(prepared.quality().format, format);
            assert_eq!(prepared.quality().samples, 1);
            assert!(renderer.usage().targets <= bytes);
            let submission = renderer.submit(prepared).unwrap();
            renderer
                .gpu()
                .device
                .poll(wgpu::PollType::wait_indefinitely())
                .unwrap();
            assert!(renderer.poll().unwrap().contains(&submission));
            eprintln!(
                "terminal transform={transform:?} format={format:?} target_bytes={bytes} completed={submission}"
            );
        }
    }
}

fn coverage_frame(variant: bool) -> reel_ui::frame::RenderFrame {
    coverage_frame_variant(variant, false, false)
}

#[test]
#[cfg(feature = "gpu-tests")]
fn effect_blend_variants_share_the_shader_and_layouts() {
    use reel_ui::frame::FrameOp;
    let frame = coverage_frame(false);
    let (effect, at) = frame
        .commands()
        .iter()
        .find_map(|command| {
            let FrameOp::PushGroup(group) = command.op else {
                return None;
            };
            group
                .effect
                .as_ref()
                .map(|effect| (effect, command.origin.at))
        })
        .unwrap();
    let shader = super::effect_plan::shader(frame.drawing(), effect, at).unwrap();
    let pool = r01_fixture::pool();
    let gpu = pollster::block_on(Gpu::request(
        &wgpu::Instance::default(),
        None,
        DeviceGeneration(1),
        GpuLimits::default(),
    ))
    .unwrap();
    let quality = crate::gpu::Quality {
        format: wgpu::TextureFormat::Rgba16Float,
        samples: 1,
        degraded: false,
    };
    let cache = super::Cache::default();
    let ordinary = cache
        .get(
            &gpu, quality, false, false, false, false, &shader, &pool, at,
        )
        .unwrap();
    let blended = cache
        .get(&gpu, quality, false, true, false, false, &shader, &pool, at)
        .unwrap();
    assert!(std::sync::Arc::ptr_eq(&ordinary.shader, &blended.shader));
}
fn coverage_frame_variant(
    variant: bool,
    full: bool,
    materialized: bool,
) -> reel_ui::frame::RenderFrame {
    let program = crate::test_support::source_sample_program(vec![]);
    coverage_program_frame(program, variant, full, materialized, |_| {})
}

fn coverage_program_frame(
    program: std::sync::Arc<EffectProgram>,
    variant: bool,
    full: bool,
    materialized: bool,
    paint: impl FnOnce(&mut Scene),
) -> reel_ui::frame::RenderFrame {
    let pool = r01_fixture::pool();
    let fragment =
        crate::effect::compile_fragment(&program, crate::effect::Language::Wgsl, 32768).unwrap();
    // The full variant fixture rejects an accidental ordinary-program selection.
    let mut code = if full {
        b"full-target variant required".to_vec()
    } else {
        fragment.source.as_bytes().to_vec()
    };
    let offset = code.len() as u32;
    if variant {
        code.extend_from_slice(
            crate::effect::compile_fragment_with_tail(
                &program,
                crate::effect::Language::Wgsl,
                crate::effect::OutputTail::AlphaCoverage,
                16384,
            )
            .unwrap()
            .source
            .as_bytes(),
        );
    }
    let full_offset = full.then(|| {
        let offset = code.len() as u32;
        code.extend_from_slice(
            crate::effect::compile_fragment_variant(
                &program,
                crate::effect::Language::Wgsl,
                crate::effect::OutputTail::Ordinary,
                crate::effect::FragmentCoverage::FullTarget,
                16384,
            )
            .unwrap()
            .source
            .as_bytes(),
        );
        offset
    });
    let descriptor = EffectShaderDescriptor::with_textures(
        [4; 32],
        EffectShaderFormat::Wgsl,
        program.parameters().iter().map(|p| p.ty).collect(),
        0,
        true,
        EffectType::Vec4,
        &code,
    )
    .unwrap();
    let descriptor = if variant {
        descriptor.with_coverage_variant(offset, &code).unwrap()
    } else {
        descriptor
    };
    let descriptor = if let Some(offset) = full_offset {
        descriptor.with_full_target_variant(offset, &code).unwrap()
    } else {
        descriptor
    };
    let mut registry = ResourceRegistry::new(1, 32768).unwrap();
    let handle = registry
        .register_effect_shader(
            ResourceVersion {
                key: AssetKey("terminal-contract".into()),
                version: ContentVersion(descriptor.shader_key),
            },
            descriptor,
            OwnedBytes::new(code.clone(), pool.reserve(code.len() as u64).unwrap()).unwrap(),
        )
        .unwrap();
    let height = if materialized { 128. } else { 120. };
    let bounds = Rect::new(0., 0., 160., height);
    let mut scene = Scene::new();
    scene.draw(Draw::Fill {
        transform: Affine::IDENTITY,
        fill_rule: Default::default(),
        brush: Color::WHITE.into(),
        brush_transform: None,
        shape: Geometry::Rect(bounds),
        composite: Default::default(),
    });
    paint(&mut scene);
    let mut widget = r01_fixture::RecordWidget::new(scene);
    widget.clip = !materialized;
    widget.invert = if materialized { 0.1 } else { 0. };
    widget.inner.clip = bounds;
    widget.opacity = 0.37;
    let values = program
        .parameters()
        .iter()
        .map(|p| p.default.expect("fixture parameter value"))
        .collect();
    widget.effect = Some(PaintEffect {
        instance: EffectInstance::new([4; 32], program, values).unwrap(),
        shader: registry.acquire(handle).unwrap(),
        images: vec![],
        bounds: if materialized {
            bounds
        } else {
            Rect::new(0., 0., 64., 48.)
        },
        coverage_invert: false,
        resolution_scale: 1.,
    });
    let mut bridge = r01_fixture::widget_bridge(
        widget,
        if materialized {
            Affine::translate((80., 64.)) * Affine::rotate(0.5) * Affine::translate((-80., -64.))
        } else {
            Affine::rotate(0.17)
        },
    );
    let mut build = FrameBuild::new(
        bridge.record(FrameId(1)).unwrap(),
        registry.freeze(&[handle], &pool).unwrap(),
        FrameInfo {
            logical_size: [160., height],
            physical_size: [160, height as u32],
        },
        r01_fixture::limits(),
        &pool,
    )
    .unwrap();
    while !build.step(r01_fixture::step_budget()).unwrap().complete {}
    build.finish().unwrap()
}

#[test]
fn coverage_plan_retains_source_and_preserves_mask_grid() {
    for variant in [false, true] {
        let frame = coverage_frame(variant);
        let effect_group = frame
            .commands()
            .iter()
            .find_map(|c| {
                if let reel_ui::frame::FrameOp::PushGroup(g) = c.op {
                    g.effect.as_ref().map(|_| g)
                } else {
                    None
                }
            })
            .unwrap();
        assert!(effect_group.clip.is_none());
        assert_eq!(
            crate::common::effect_plan::clipped_effect(
                frame.drawing(),
                frame.commands(),
                1,
                1,
                false
            )
            .is_some(),
            variant
        );
        for (samples, boundary) in [(4, false), (1, true)] {
            assert!(
                crate::common::effect_plan::clipped_effect(
                    frame.drawing(),
                    frame.commands(),
                    1,
                    samples,
                    boundary
                )
                .is_none()
            );
        }
        let mut same_group = effect_group.clone();
        if let reel_ui::frame::FrameOp::PushClip(clip) = frame.commands().at(0).op {
            same_group.clip = Some(clip.clone());
        }
        assert_eq!(
            crate::common::effect_plan::terminal_tail(frame.drawing(), &same_group, 1, false),
            variant.then_some(crate::effect::OutputTail::AlphaCoverage)
        );
        let pixels = crate::common::target_plan::target_pixels(
            &frame,
            None,
            [160, 120],
            false,
            1,
            4096,
            &Default::default(),
            &Default::default(),
            crate::common::target_plan::MaskExecution::Inline,
            &Default::default(),
            |_| Ok(()),
        )
        .unwrap();
        assert_eq!(pixels, if variant { 41472 } else { 60672 });
        eprintln!("coverage variant={variant}: planned pixels={pixels}");
    }
    assert!(!crate::common::effect_plan::coverage_retention(
        [1, 161],
        [160, 2]
    ));
    assert!(crate::common::effect_plan::coverage_retention(
        [160, 120],
        [160, 120]
    ));
}
#[test]
#[cfg(feature = "gpu-tests")]
fn independent_coverage_submission_charges_color_and_mask_targets() {
    let viewport_pixels = 160 * 120;
    let local_source_pixels = 64 * 48;
    for variant in [false, true] {
        let frame = coverage_frame(variant);
        // The fused tail samples the local source directly. The ordinary effect
        // also materializes a viewport-sized color result.
        let color_pixels = local_source_pixels + viewport_pixels * if variant { 1 } else { 2 };
        for (format, stride) in [
            (wgpu::TextureFormat::Rgba16Float, 8),
            (wgpu::TextureFormat::Rgba8Unorm, 4),
        ] {
            let gpu = pollster::block_on(Gpu::request(
                &wgpu::Instance::default(),
                None,
                DeviceGeneration(1),
                GpuLimits {
                    target_bytes: (color_pixels + viewport_pixels) * stride,
                    ..Default::default()
                },
            ))
            .unwrap();
            let mut renderer = Renderer::new(gpu);
            let prepared = renderer.prepare(&frame).unwrap();
            assert_eq!(prepared.quality().format, format);
            assert_eq!(prepared.quality().samples, 1);
            // The ordinary clip can use a single channel of the same precision.
            // The fused tail samples a color coverage texture.
            let coverage_stride = if !variant
                && renderer
                    .gpu()
                    .coverage_quality(prepared.quality())
                    .is_some()
            {
                stride / 4
            } else {
                stride
            };
            let bytes = color_pixels * stride + viewport_pixels * coverage_stride;
            assert_eq!(renderer.usage().targets, bytes);
            let submission = renderer.submit(prepared).unwrap();
            renderer
                .gpu()
                .device
                .poll(wgpu::PollType::wait_indefinitely())
                .unwrap();
            assert!(renderer.poll().unwrap().contains(&submission));
            eprintln!(
                "coverage-tail variant={variant} {format:?}: target_bytes={bytes}, completed={submission}"
            );
        }
    }
}

#[test]
#[cfg(feature = "gpu-tests")]
fn full_target_effect_keeps_local_domain_and_initializes_unwritten_pixels() {
    let make_renderer = || {
        Renderer::new(
            pollster::block_on(Gpu::request(
                &wgpu::Instance::default(),
                None,
                DeviceGeneration(1),
                Default::default(),
            ))
            .unwrap(),
        )
    };
    let mut original = make_renderer();
    let baseline = original
        .prepare(&coverage_frame_variant(false, false, true))
        .unwrap();
    let expected = original.readback(baseline).unwrap();
    let mut optimized = make_renderer();
    let frame = coverage_frame_variant(false, true, true);
    let candidate = optimized.prepare(&frame).unwrap();
    let actual = optimized.readback(candidate).unwrap();
    assert_eq!(expected.len(), actual.len());
    for (before, after) in expected.iter().zip(&actual) {
        for (a, b) in before.iter().zip(after) {
            assert!((a - b).abs() <= 0.004);
        }
    }
}

#[test]
#[cfg(feature = "gpu-tests")]
fn dynamic_clamp_uniforms_match_scalar_reference_pixels() {
    fn program(minimum: f32, maximum: f32, dynamic: bool) -> std::sync::Arc<EffectProgram> {
        let mut nodes = Vec::new();
        let mut add = |ty, op| {
            let id = EffectNodeId(nodes.len() as u32);
            nodes.push(EffectNode { ty, op });
            id
        };
        let scalar = EffectType::Float;
        let float = |value: f32| EffectValue::Float(value.to_bits());
        let uv = add(EffectType::Vec2, EffectOp::Input(EffectInput::Uv));
        let source = add(EffectType::Vec4, EffectOp::SourceSample { uv });
        let alpha = add(
            scalar,
            EffectOp::Extract {
                value: source,
                lane: 3,
            },
        );
        let mut parameters = Vec::new();
        let bounded = if dynamic {
            for (name, value) in [("minimum", minimum), ("maximum", maximum)] {
                parameters.push(EffectParameter {
                    name: name.into(),
                    ty: scalar,
                    default: Some(float(value)),
                });
            }
            let value = add(scalar, EffectOp::Constant(float(0.5)));
            let minimum = add(scalar, EffectOp::Parameter(0));
            let maximum = add(scalar, EffectOp::Parameter(1));
            let raised = add(
                scalar,
                EffectOp::Binary {
                    op: EffectBinary::Max,
                    left: value,
                    right: minimum,
                },
            );
            add(
                scalar,
                EffectOp::Binary {
                    op: EffectBinary::Min,
                    left: raised,
                    right: maximum,
                },
            )
        } else {
            add(
                scalar,
                EffectOp::Constant(float(0.5_f32.max(minimum).min(maximum))),
            )
        };
        let output = add(
            EffectType::Vec4,
            EffectOp::Vec4([bounded, bounded, bounded, alpha]),
        );
        EffectProgram::new(parameters, nodes, output).unwrap()
    }
    let mut renderer = Renderer::new(
        pollster::block_on(Gpu::request(
            &wgpu::Instance::default(),
            None,
            DeviceGeneration(1),
            Default::default(),
        ))
        .unwrap(),
    );
    let mut capture = |minimum, maximum, dynamic| {
        let frame = coverage_program_frame(
            program(minimum, maximum, dynamic),
            false,
            false,
            true,
            |_| {},
        );
        let prepared = renderer.prepare(&frame).unwrap();
        renderer.readback(prepared).unwrap()
    };
    for (minimum, maximum) in [
        (0.125, 0.375),
        (0.375, 0.625),
        (0.625, 0.875),
        (0.875, 0.125),
        (0.625, 0.625),
    ] {
        let reference = capture(minimum, maximum, false);
        assert!(reference.iter().any(|pixel| pixel[0] > 0.04));
        assert_eq!(capture(minimum, maximum, true), reference);
    }
}

#[test]
#[cfg(feature = "gpu-tests")]
fn compact_scalar_sampling_matches_unrolled_pixels() {
    fn program(compact: bool) -> std::sync::Arc<EffectProgram> {
        let mut nodes = Vec::new();
        let mut add = |ty, op| {
            let id = EffectNodeId(nodes.len() as u32);
            nodes.push(EffectNode { ty, op });
            id
        };
        let binary = |op, left, right| EffectOp::Binary { op, left, right };
        let float = |value: f32| EffectOp::Constant(EffectValue::Float(value.to_bits()));
        let uv = add(EffectType::Vec2, EffectOp::Input(EffectInput::Uv));
        let u = add(EffectType::Float, EffectOp::Extract { value: uv, lane: 0 });
        let v = add(EffectType::Float, EffectOp::Extract { value: uv, lane: 1 });
        let offsets = [-0.125, -0.0625, 0., 0.0625, 0.125]
            .map(|offset| add(EffectType::Float, float(offset)));
        let zero = offsets[2];
        let one = add(EffectType::Float, float(1.));
        let mut sum = zero;
        for (row, y) in offsets.into_iter().enumerate() {
            let y = add(EffectType::Float, binary(EffectBinary::Add, v, y));
            for (column, x) in offsets.into_iter().enumerate() {
                let x = add(EffectType::Float, binary(EffectBinary::Add, u, x));
                let uv = add(EffectType::Vec2, EffectOp::Vec2([x, y]));
                let color = add(EffectType::Vec4, EffectOp::SourceSample { uv });
                let red = add(
                    EffectType::Float,
                    EffectOp::Extract {
                        value: color,
                        lane: 0,
                    },
                );
                let weight = add(EffectType::Float, float((1 + row + column) as f32 / 128.));
                let term = add(
                    EffectType::Float,
                    binary(EffectBinary::Multiply, red, weight),
                );
                // Swapping the two finite addends leaves the accumulation order
                // across taps intact while keeping the reference unrolled.
                let (left, right) = if compact { (sum, term) } else { (term, sum) };
                sum = add(EffectType::Float, binary(EffectBinary::Add, left, right));
            }
        }
        let output = add(EffectType::Vec4, EffectOp::Vec4([sum, sum, sum, one]));
        EffectProgram::new(vec![], nodes, output).unwrap()
    }
    let mut renderer = Renderer::new(
        pollster::block_on(Gpu::request(
            &wgpu::Instance::default(),
            None,
            DeviceGeneration(1),
            Default::default(),
        ))
        .unwrap(),
    );
    let mut capture = |compact| {
        let program = program(compact);
        let source =
            crate::effect::compile_fragment(&program, crate::effect::Language::Wgsl, 32768)
                .unwrap()
                .source;
        assert_eq!(source.contains("array<f32, 25>"), compact);
        let frame = coverage_program_frame(program, false, false, true, |scene| {
            scene.draw(Draw::Fill {
                transform: Affine::IDENTITY,
                fill_rule: Default::default(),
                brush: Color::BLACK.into(),
                brush_transform: None,
                shape: Geometry::Rect(Rect::new(51., 30., 120., 92.)),
                composite: Default::default(),
            });
        });
        let prepared = renderer.prepare(&frame).unwrap();
        renderer.readback(prepared).unwrap()
    };
    let baseline = capture(false);
    let compact = capture(true);
    assert!(baseline.iter().any(|pixel| pixel[0] > 0.25));
    assert!(
        baseline
            .iter()
            .any(|pixel| pixel[0] < 0.05 && pixel[3] > 0.25)
    );
    for (expected, actual) in baseline.iter().zip(&compact) {
        for (a, b) in expected.iter().zip(actual) {
            assert!((a - b).abs() <= 0.001, "{expected:?} vs {actual:?}");
        }
    }
}
