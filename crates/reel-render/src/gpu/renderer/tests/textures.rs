//! Actual-device submission, allocation and authored-coordinate contracts.
use super::super::*;
use crate::gpu::{DeviceGeneration, GpuLimits};
use crate::test_support::r01_fixture;
use reel_core::{
    budget::{Domain, BudgetPool, OwnedBytes},
    identity::{AssetKey, ContentVersion, FrameId, ResourceVersion, SurfaceEpoch},
    texture::*,
};
use reel_ui::{
    app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
    bridge::{PresentationBridge},
    core::*,
    dpi::PhysicalSize,
    frame::{FrameInfo, ImageAlphaLayout},
    kurbo::{Insets, Rect},
    resources::{ResourceLease, ResourceRegistry, ResourceSnapshot},
    widgets::Image,
};

fn frame(lease: ResourceLease, variant: u32, pool: &BudgetPool) -> RenderFrame {
    if variant == 10 {
        return effect_frame(lease, pool);
    }
    let mut bridge = if matches!(variant, 5 | 8) {
        use reel_ui::{
            imaging::Composite,
            imaging::record::{Draw, Geometry, Scene},
            kurbo::Affine,
            peniko::Color,
        };
        let mut scene = Scene::new();
        if variant == 5 {
            scene.draw(Draw::Fill {
                transform: Affine::IDENTITY,
                fill_rule: Default::default(),
                brush: Color::WHITE.into(),
                brush_transform: None,
                shape: Geometry::Rect(Rect::new(0., 0., 64., 48.)),
                composite: Composite::default(),
            });
        }
        let mut widget = r01_fixture::RecordWidget::new(scene);
        widget.clip = false;
        if variant == 5 {
            widget.mask = Some(PaintImageMask {
                program: reel_ui::stage::MaskProgram::image("mask".into()),
                images: vec![lease.clone()].into(),
                bounds: Rect::new(0., 0., 64., 48.),
                parameters: [0.5, 0., 0., 0., 0.],
            });
        } else {
            // Keep every alpha visible; fully overlapping opaque quads can
            // discard earlier draws before the batch's opacity classification.
            for (index, alpha) in [1., 0.5, 1.].into_iter().enumerate() {
                widget.resource_draws.push((
                    lease.clone(),
                    Rect::new(index as f64 * 20., 0., (index + 1) as f64 * 20., 48.),
                    Affine::IDENTITY,
                    reel_ui::peniko::ImageSampler {
                        alpha,
                        ..Default::default()
                    },
                ));
            }
        }
        r01_fixture::widget_bridge(widget, Affine::IDENTITY)
    } else {
        let mut widget = Image::from_resource(lease.clone());
        widget = match variant {
            1 => widget.with_source_rect(Some(Rect::new(0., 0., 24., 16.))),
            2 => widget.with_slice(Some(Insets::uniform(4.)), 1., true),
            3 => widget.with_pattern([true, true], 1., None),
            4 => widget.with_alpha_layout(ImageAlphaLayout::TopBottom),
            6 => widget.with_color(reel_ui::peniko::Color::from_rgba8(255, 255, 255, 128)),
            9 => widget
                .with_source_rect(Some(Rect::new(-2., -1., 6., 7.)))
                .with_pattern([true, true], 1., None),
            7 => widget
                .with_source_rect(Some(Rect::new(0., 0., 24., 16.)))
                .with_color(reel_ui::peniko::Color::from_rgba8(255, 255, 255, 128)),
            _ => widget,
        };
        let root = RenderRoot::new(
            widget.prepare(),
            |_| {},
            RenderRootOptions {
                default_properties: Arc::new(DefaultProperties::new()),
                use_system_fonts: false,
                size_policy: WindowSizePolicy::User,
                size: PhysicalSize::new(64, 48),
                scale_factor: 1.,
                default_font: None,
            },
        );
        PresentationBridge::new(root, SurfaceEpoch(1), 2)
    };
    bridge
        .record(FrameId(u64::from(variant) + 1))
        .unwrap()
        .compile(
            ResourceSnapshot::capture([Ok(lease)].into_iter()).unwrap(),
            FrameInfo {
                logical_size: [64., 48.],
                physical_size: [64, 48],
            },
            &[],
        )
        .unwrap()
}

#[test]
fn cropped_rgba_matches_full_canvas_for_sampling_masks_and_effects() {
    use reel_ui::{
        resources::{ResourceData, ImageDescriptor},
        peniko::ImageAlphaType,
    };
    let pool = BudgetPool::new(8 << 20);
    let make = |layout: ImageLayout, pixels: Vec<u8>, id: u8| {
        ResourceLease::from_owned(
            ResourceVersion {
                key: AssetKey(format!("canvas-{id}")),
                version: ContentVersion([id; 32]),
            },
            ResourceData::image(
                ImageDescriptor {
                    layout,
                    alpha_type: ImageAlphaType::Alpha,
                    encoding: ColorEncoding::Srgb,
                },
                OwnedBytes::new(pixels, &pool, Domain::Image).unwrap(),
            ),
        )
        .unwrap()
    };
    let mut rgba = vec![0; 16 * 12 * 4];
    let mut trimmed = Vec::new();
    for y in 2..10 {
        for x in 3..12 {
            let p = [
                (x * 20) as u8,
                (y * 24) as u8,
                80,
                if x > 6 { 255 } else { 128 },
            ];
            let offset = (y * 16 + x) * 4;
            rgba[offset..offset + 4].copy_from_slice(&p);
            trimmed.extend(p);
        }
    }
    let layout = ImageLayout {
        logical_size: [32, 24],
        scaled_size: [16, 12],
        trim: [0; 2],
        storage_size: [16, 12],
    };
    let full = make(layout, rgba, 1);
    let crop = make(
        ImageLayout {
            trim: [3, 2],
            storage_size: [9, 8],
            ..layout
        },
        trimmed,
        2,
    );
    assert_eq!(full.image_size(), crop.image_size());
    let mut renderer = Renderer::new(
        pollster::block_on(Gpu::request(
            &wgpu::Instance::default(),
            None,
            DeviceGeneration(1),
            GpuLimits::default(),
        ))
        .unwrap(),
    );
    let portrait = make(
        ImageLayout {
            logical_size: [2048, 2048],
            scaled_size: [2048, 2048],
            trim: [704, 256],
            storage_size: [640, 1536],
        },
        vec![255; 640 * 1536 * 4],
        3,
    );
    let portrait_frame = frame(portrait, 0, &pool);
    let prepared = loop {
        match renderer.prepare(&portrait_frame) {
            Ok(frame) => break frame,
            Err(GpuError::Preparing) => {
                renderer
                    .gpu
                    .device
                    .poll(wgpu::PollType::wait_indefinitely())
                    .unwrap();
                renderer.poll().unwrap();
            }
            Err(e) => panic!("{e:?}"),
        }
    };
    let bytes = renderer.usage().cached_images;
    assert_eq!(bytes, 640 * 1536 * 4);
    let _ = renderer.readback(prepared).unwrap();
    println!(
        "2048x2048 -> 640x1536 portrait: peak live image storage = {bytes} bytes, full canvas = {} bytes",
        2048 * 2048 * 4
    );
    drop(portrait_frame);
    // A one-to-one portrait must land on precisely the same pixels.
    let mut canvas = vec![0; 64 * 48 * 4];
    let mut sprite = Vec::new();
    for y in 5..29 {
        for x in 11..43 {
            let pixel = [
                (x * 5) as u8,
                (y * 8) as u8,
                165,
                if x <= 22 { 120 } else { 255 },
            ];
            canvas[(64 * y + x) * 4..(64 * y + x + 1) * 4].copy_from_slice(&pixel);
            sprite.extend(pixel);
        }
    }
    let identity = ImageLayout::identity([64, 48]);
    let original = frame(make(identity, canvas, 4), 0, &pool);
    let cropped = frame(
        make(
            ImageLayout {
                trim: [11, 5],
                storage_size: [32, 24],
                ..identity
            },
            sprite,
            5,
        ),
        0,
        &pool,
    );
    let read = |renderer: &mut Renderer, frame: &RenderFrame| {
        let prepared = renderer.prepare(frame).unwrap();
        renderer.readback(prepared).unwrap()
    };
    let a = read(&mut renderer, &original);
    let b = read(&mut renderer, &cropped);
    let diffs = a.iter().zip(&b).filter(|(a, b)| a != b).count();
    if let Some((index, (p, q))) = a.iter().zip(&b).enumerate().find(|(_, (a, b))| a != b) {
        println!(
            "first mismatch x={} y={} full={p:?} crop={q:?}",
            index % 64,
            index / 64
        );
    }
    println!("unaltered canvas mismatches {diffs}");
    assert_eq!(diffs, 0);
    for variant in 0..=10 {
        let a = frame(full.clone(), variant, &pool);
        let b = frame(crop.clone(), variant, &pool);
        let ra = renderer.readback(renderer.prepare(&a).unwrap()).unwrap();
        let prepared = renderer.prepare(&b).unwrap();
        assert_eq!(prepared.images[&crop.handle()].bytes, 9 * 8 * 4);
        let rb = renderer.readback(prepared).unwrap();
        if matches!(variant, 5 | 10) {
            assert!(
                ra.iter().any(|pixel| pixel[0..3].iter().any(|v| *v > 0.05)),
                "variant {variant} produced no sampled color"
            );
        }
        let max = ra
            .iter()
            .zip(&rb)
            .flat_map(|(a, b)| a.iter().zip(b).map(|(x, y)| (x - y).abs()))
            .fold(0f32, f32::max);
        println!("sample {variant} max linear delta {max}");
        assert!(max < 1. / 255., "variant {variant}: max difference {max}");
    }
}

fn effect_frame(lease: ResourceLease, pool: &BudgetPool) -> RenderFrame {
    use reel_ui::{
        core::PaintEffect,
        imaging::{
            Composite,
            record::{Draw, Geometry, Scene},
        },
        kurbo::Affine,
        peniko::Color,
        resources::{EffectShaderDescriptor, EffectShaderFormat},
        stage::effect::*,
    };
    let program = EffectProgram::with_textures(
        vec![],
        vec![EffectTextureParameter { name: "ink".into() }],
        vec![
            EffectNode {
                ty: EffectType::Vec2,
                op: EffectOp::Input(EffectInput::Uv),
            },
            EffectNode {
                ty: EffectType::Vec4,
                op: EffectOp::TextureSample {
                    binding: 0,
                    uv: EffectNodeId(0),
                    channel: EffectTextureChannel::Color,
                },
            },
        ],
        EffectNodeId(1),
    )
    .unwrap();
    let fragment =
        crate::effect::compile_fragment(&program, crate::effect::Language::Wgsl, 16384).unwrap();
    let desc = EffectShaderDescriptor::with_textures(
        [9; 32],
        EffectShaderFormat::Wgsl,
        vec![],
        1,
        fragment.source_sampler,
        EffectType::Vec4,
        fragment.source.as_bytes(),
    )
    .unwrap();
    let mut registry = ResourceRegistry::new(1).unwrap();
    let data = fragment.source.as_bytes().to_vec();
    let shader = registry
        .register_effect_shader(
            ResourceVersion {
                key: AssetKey("effect".into()),
                version: ContentVersion(desc.shader_key),
            },
            desc,
            OwnedBytes::new(data, &pool, Domain::Image).unwrap(),
        )
        .unwrap();
    let shader = registry.acquire(shader).unwrap();
    let bounds = Rect::new(0., 0., 64., 48.);
    let mut scene = Scene::new();
    scene.draw(Draw::Fill {
        transform: Affine::IDENTITY,
        fill_rule: Default::default(),
        brush: Color::WHITE.into(),
        brush_transform: None,
        shape: Geometry::Rect(bounds),
        composite: Composite::default(),
    });
    let mut widget = r01_fixture::RecordWidget::new(scene);
    widget.clip = false;
    widget.effect = Some(PaintEffect {
        instance: EffectInstance::with_textures([9; 32], program, vec![], vec!["ink".into()])
            .unwrap(),
        shader: shader.clone(),
        images: vec![lease.clone()],
        bounds,
        coverage_invert: false,
        resolution_scale: 1.,
    });
    let mut bridge = r01_fixture::widget_bridge(widget, Affine::IDENTITY);
    let resources = ResourceSnapshot::capture([Ok(lease), Ok(shader)].into_iter()).unwrap();
    bridge
        .record(FrameId(1))
        .unwrap()
        .compile(
            resources,
            FrameInfo {
                logical_size: [64., 48.],
                physical_size: [64, 48],
            },
            &[],
        )
        .unwrap()
}
