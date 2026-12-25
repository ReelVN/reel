//! Actual-device submission, allocation and authored-coordinate contracts.
//! The separate atlas sampling module adds finite numeric readback checks.
mod adjustment;
mod atlas_sampling;
use super::super::*;
use crate::gpu::{DeviceGeneration, GpuLimits};
use crate::test_support::r01_fixture;
use reel_core::{
    budget::{BudgetCategory, OwnedBytes, QueueLimits},
    identity::{AssetKey, ContentVersion, FrameId, ResourceVersion, SurfaceEpoch},
    texture::*,
};
use reel_ui::{
    app::{GeometryLimits, RenderRoot, RenderRootOptions, WindowSizePolicy},
    bridge::{BridgeLimits, PresentationBridge},
    core::*,
    dpi::PhysicalSize,
    frame::{BuildLimits, FrameBuild, FrameInfo, ImageAlphaLayout, StepBudget},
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
        PresentationBridge::new(
            root,
            SurfaceEpoch(1),
            BridgeLimits {
                geometry: GeometryLimits { max_bytes: 1 << 20 },
                max_candidates: 2,
                max_bridge_bytes: 65536,
                max_snapshot_bytes: 4 << 20,
            },
        )
        .unwrap()
    };
    let mut build = FrameBuild::new(
        bridge.record(FrameId(u64::from(variant) + 1)).unwrap(),
        ResourceSnapshot::capture([Ok(lease)].into_iter(), pool).unwrap(),
        FrameInfo {
            logical_size: [64., 48.],
            physical_size: [64, 48],
        },
        BuildLimits { max_bytes: 1 << 20 },
        pool,
    )
    .unwrap();
    while !build
        .step(StepBudget {
            max_commands: 128,
            max_units: 65536,
            max_bytes: 1 << 20,
        })
        .unwrap()
        .complete
    {}
    build.finish().unwrap()
}

#[test]
fn typed_tiles_submit_mixed_raster_bc1_bc3_resources_with_exact_leases() {
    use reel_ui::{
        frame::{FrameDraw, FrameOp},
        kurbo::{Affine, Size},
        peniko::{Brush, ImageAlphaType, ImageFormat},
        widgets::ImageTile,
    };
    let pool = BudgetPool::new(
        BudgetCategory::CpuOutput,
        QueueLimits {
            max_requests: 128,
            max_bytes: 8 << 20,
        },
    );
    let mut registry = ResourceRegistry::new(3, 65536).unwrap();
    let mut leases = Vec::new();
    for (index, format) in [
        TextureFormat::Rgba8,
        TextureFormat::Bc1Rgb,
        TextureFormat::Bc3Rgba,
    ]
    .into_iter()
    .enumerate()
    {
        let version = ResourceVersion {
            key: AssetKey(format!("tile-{index}")),
            version: ContentVersion([index as u8; 32]),
        };
        let handle = if index == 0 {
            registry
                .register_image(
                    version,
                    OwnedBytes::new(vec![0; 18 * 10 * 4], pool.reserve(18 * 10 * 4).unwrap())
                        .unwrap(),
                    [18, 10],
                    ImageFormat::Rgba8,
                    ImageAlphaType::Alpha,
                    ColorEncoding::Srgb,
                )
                .unwrap()
        } else {
            let descriptor = TextureDescriptor {
                storage_layout: reel_core::texture::TextureStorageLayout::Linear,
                mip_count: 1,
                format,
                source_encoding: ColorEncoding::Srgb,
                layout: TextureLayout {
                    logical_size: [18, 10],
                    content_size: [9, 5],
                    storage_size: [12, 8],
                },
            };
            let length = descriptor.byte_len().unwrap();
            registry
                .register_texture(
                    version,
                    TexturePayload::new(
                        descriptor,
                        OwnedBytes::new(vec![0; length as usize], pool.reserve(length).unwrap())
                            .unwrap(),
                    )
                    .unwrap(),
                )
                .unwrap()
        };
        leases.push(registry.acquire(handle).unwrap());
    }
    let tiles = leases
        .iter()
        .enumerate()
        .map(|(i, resource)| ImageTile {
            resource: resource.clone(),
            transform: Affine::translate((i as f64 * 16. - 1., -1.)),
            clip: Rect::new(i as f64 * 16., 0., (i + 1) as f64 * 16., 8.),
        })
        .collect();
    let root = RenderRoot::new(
        Image::tiled(Size::new(48., 8.), tiles).prepare(),
        |_| {},
        RenderRootOptions {
            default_properties: Arc::new(DefaultProperties::new()),
            use_system_fonts: false,
            size_policy: WindowSizePolicy::User,
            size: PhysicalSize::new(96, 48),
            scale_factor: 1.,
            default_font: None,
        },
    );
    let mut bridge = PresentationBridge::new(
        root,
        SurfaceEpoch(1),
        BridgeLimits {
            geometry: GeometryLimits { max_bytes: 1 << 20 },
            max_candidates: 2,
            max_bridge_bytes: 65536,
            max_snapshot_bytes: 4 << 20,
        },
    )
    .unwrap();
    let mut build = FrameBuild::new(
        bridge.record(FrameId(1)).unwrap(),
        ResourceSnapshot::capture(leases.iter().cloned().map(Ok), &pool).unwrap(),
        FrameInfo {
            logical_size: [96., 48.],
            physical_size: [96, 48],
        },
        BuildLimits { max_bytes: 1 << 20 },
        &pool,
    )
    .unwrap();
    while !build
        .step(StepBudget {
            max_commands: 128,
            max_units: 65536,
            max_bytes: 1 << 20,
        })
        .unwrap()
        .complete
    {}
    let frame = build.finish().unwrap();
    let images: Vec<_> = frame
        .commands()
        .iter()
        .filter_map(|c| match &c.op {
            FrameOp::Draw(FrameDraw::Fill {
                brush: Brush::Image(image),
                brush_transform,
                ..
            }) => Some((image.image.resource, *brush_transform)),
            _ => None,
        })
        .collect();
    assert_eq!(images.len(), 3);
    for (i, (handle, sampling)) in images.into_iter().enumerate() {
        assert_eq!(handle, leases[i].handle());
        assert_eq!(sampling, Some(Affine::translate((1. - i as f64 * 16., 1.))));
    }
    let gpu = pollster::block_on(Gpu::request(
        &wgpu::Instance::default(),
        None,
        DeviceGeneration(1),
        GpuLimits::default(),
    ))
    .unwrap();
    eprintln!("typed tile submission adapter={:?}", gpu.adapter.get_info());
    let mut renderer = Renderer::new(gpu);
    let prepared = renderer.prepare(&frame).unwrap();
    for (index, lease) in leases.iter().enumerate() {
        let image = &prepared.images[&lease.handle()];
        assert_eq!(
            image.texture.format(),
            match index {
                0 => wgpu::TextureFormat::Rgba16Float,
                1 => wgpu::TextureFormat::Bc1RgbaUnorm,
                _ => wgpu::TextureFormat::Bc3RgbaUnorm,
            }
        );
        assert_eq!(image.layout.logical_size, [18, 10]);
    }
    let id = renderer.submit(prepared).unwrap();
    drop(frame);
    drop(bridge);
    for lease in &leases {
        registry.retire(lease.handle());
    }
    drop(leases);
    drop(registry);
    renderer
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    assert!(renderer.poll().unwrap().contains(&id));
    assert_eq!(
        pool.usage().bytes,
        0,
        "submitted tiles retain their real storage through completion"
    );
}
#[test]
fn mip_chains_submit_every_level_with_exact_residency() {
    let pool = BudgetPool::new(
        BudgetCategory::CpuOutput,
        QueueLimits {
            max_requests: 128,
            max_bytes: 8 << 20,
        },
    );
    let mut registry = ResourceRegistry::new(4, 65536).unwrap();
    let gpu = pollster::block_on(Gpu::request(
        &wgpu::Instance::default(),
        None,
        DeviceGeneration(1),
        GpuLimits::default(),
    ))
    .unwrap();
    let mut renderer = Renderer::new(gpu);
    for (i, (size, format)) in [
        ([13u32, 7], TextureFormat::Rgba8),
        ([16, 8], TextureFormat::Bc3Rgba),
        ([8, 16], TextureFormat::Bc1Rgb),
        ([32, 8], TextureFormat::Bc3Rgba),
    ]
    .into_iter()
    .enumerate()
    {
        let descriptor = TextureDescriptor {
            storage_layout: if i == 3 {
                TextureStorageLayout::GxmBcMorton
            } else {
                TextureStorageLayout::Linear
            },
            mip_count: 32 - size.into_iter().max().unwrap().leading_zeros(),
            format,
            layout: TextureLayout::identity(size),
            source_encoding: ColorEncoding::Linear,
        };
        let bytes = descriptor.byte_len().unwrap();
        let handle = registry
            .register_texture(
                ResourceVersion {
                    key: AssetKey(format!("mips-{i}")),
                    version: ContentVersion([i as u8; 32]),
                },
                TexturePayload::new(
                    descriptor,
                    OwnedBytes::new(vec![128; bytes as usize], pool.reserve(bytes).unwrap())
                        .unwrap(),
                )
                .unwrap(),
            )
            .unwrap();
        let frame = frame(registry.acquire(handle).unwrap(), 0, &pool);
        let mut attempts = 0;
        let prepared = loop {
            attempts += 1;
            assert!(attempts <= descriptor.mip_count + 3);
            match renderer.prepare(&frame) {
                Ok(p) => break p,
                Err(e) if e.is_retryable() => {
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
        let image = &prepared.images[&handle];
        assert_eq!(image.texture.mip_level_count(), descriptor.mip_count);
        assert_eq!(image.residency.as_ref().unwrap().bytes(), bytes);
        assert_eq!(image.layout, descriptor.layout);
        eprintln!(
            "mip-submit {format:?} {size:?}: levels={} resident={bytes} prepare_attempts={attempts}",
            descriptor.mip_count
        );
        renderer.submit(prepared).unwrap();
        renderer
            .gpu
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        renderer.poll().unwrap();
    }
}

#[test]
fn atlas_views_match_standalone_crop_repeat_slices_alpha_and_mask() {
    use reel_core::texture::ImageView;
    let pool = BudgetPool::new(
        BudgetCategory::CpuOutput,
        QueueLimits {
            max_requests: 128,
            max_bytes: 8 << 20,
        },
    );
    let mut registry = ResourceRegistry::new(4, 1 << 20).unwrap();
    let version = |name: &str| ResourceVersion {
        key: AssetKey(name.into()),
        version: ContentVersion([1; 32]),
    };
    let desc = |size| TextureDescriptor {
        storage_layout: TextureStorageLayout::Linear,
        mip_count: 1,
        format: TextureFormat::Rgba8,
        source_encoding: ColorEncoding::Linear,
        layout: TextureLayout::identity(size),
    };
    let mut single = Vec::new();
    for y in 0..4 {
        for x in 0..4 {
            single.extend([x * 60, y * 60, 255 - x * 50, 255]);
        }
    }
    let mut page = vec![0; 12 * 12 * 4];
    for pixel in page.as_chunks_mut::<4>().0 {
        pixel.copy_from_slice(&[0, 255, 0, 255]);
    }
    for y in 0..4 {
        for x in 0..4 {
            let from = (y * 4 + x) * 4;
            let to = ((y + 4) * 12 + x + 4) * 4;
            page[to..to + 4].copy_from_slice(&single[from..from + 4]);
        }
    }
    let make = |registry: &mut ResourceRegistry, name: &str, size, bytes: Vec<u8>| {
        let n = bytes.len() as u64;
        registry
            .register_texture(
                version(name),
                TexturePayload::new(
                    desc(size),
                    OwnedBytes::new(bytes, pool.reserve(n).unwrap()).unwrap(),
                )
                .unwrap(),
            )
            .unwrap()
    };
    let single_handle = make(&mut registry, "single", [4, 4], single);
    let page_handle = make(&mut registry, "page", [12, 12], page);
    let backing = registry.acquire(page_handle).unwrap();
    let alias_handle = registry
        .register_atlas_view(
            version("alias"),
            ImageView {
                logical_size: [4, 4],
                content_origin: [4, 4],
                content_size: [4, 4],
            },
            ColorEncoding::Linear,
            backing.clone(),
        )
        .unwrap();
    let green_handle = registry
        .register_atlas_view(
            version("green"),
            ImageView {
                logical_size: [4, 4],
                content_origin: [0, 0],
                content_size: [4, 4],
            },
            ColorEncoding::Linear,
            backing,
        )
        .unwrap();
    let mut renderer = Renderer::new(
        pollster::block_on(Gpu::request(
            &wgpu::Instance::default(),
            None,
            DeviceGeneration(1),
            GpuLimits::default(),
        ))
        .unwrap(),
    );
    for variant in [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10] {
        let a = frame(registry.acquire(single_handle).unwrap(), variant, &pool);
        let b = frame(registry.acquire(alias_handle).unwrap(), variant, &pool);
        let ra = renderer.readback(renderer.prepare(&a).unwrap()).unwrap();
        let rb = renderer.readback(renderer.prepare(&b).unwrap()).unwrap();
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
        assert!(max < 0.012, "variant {variant}: max difference {max}");
    }
    let effects = [alias_handle, green_handle]
        .map(|handle| frame(registry.acquire(handle).unwrap(), 10, &pool));
    for (iteration, effect) in effects.iter().enumerate() {
        renderer.effect_results.clear();
        let prepared = renderer.prepare(effect).unwrap();
        let pixels = renderer.readback(prepared).unwrap();
        if iteration == 1 {
            let pixel = pixels[24 * 64 + 32];
            assert!(
                pixel[1] > 0.9 && pixel[0] < 0.1 && pixel[2] < 0.1,
                "{pixel:?}"
            );
        }
    }
}

#[test]
fn packed_color_matches_rgba_after_row_bounded_uploads() {
    let pool = BudgetPool::new(
        BudgetCategory::CpuOutput,
        QueueLimits {
            max_requests: 128,
            max_bytes: 8 << 20,
        },
    );
    let mut registry = ResourceRegistry::new(4, 65536).unwrap();
    let mut renderer = Renderer::new(
        pollster::block_on(Gpu::request(
            &wgpu::Instance::default(),
            None,
            DeviceGeneration(1),
            GpuLimits {
                image_upload_bytes_per_prepare: 512,
                ..Default::default()
            },
        ))
        .unwrap(),
    );
    let register = |registry: &mut ResourceRegistry, descriptor, name: String, bytes: Vec<u8>| {
        let ticket = pool.reserve(bytes.capacity() as u64).unwrap();
        let owned = OwnedBytes::new(bytes, ticket).unwrap();
        let handle = registry
            .register_texture(
                ResourceVersion {
                    key: AssetKey(name),
                    version: ContentVersion([0; 32]),
                },
                TexturePayload::new(descriptor, owned).unwrap(),
            )
            .unwrap();
        registry.acquire(handle).unwrap()
    };

    for format in [TextureFormat::Rgb8, TextureFormat::Indexed8Rgba] {
        let descriptor = TextureDescriptor {
            storage_layout: TextureStorageLayout::Linear,
            mip_count: 1,
            format,
            layout: TextureLayout {
                logical_size: [64, 48],
                content_size: [68, 3],
                storage_size: [72, 3],
            },
            source_encoding: ColorEncoding::Srgb,
        };
        let mut colors = [[0, 0, 0, 64], [22, 56, 23, 128], [230, 210, 190, 255]];
        if format == TextureFormat::Rgb8 {
            for color in &mut colors {
                color[3] = 255;
            }
        }
        let [w, h] = descriptor.layout.storage_size;
        let mut rgba = Vec::new();
        let mut packed = Vec::new();
        for y in 0..h {
            for x in 0..w {
                let color = ((x / 6 + y) % 3) as usize;
                rgba.extend(colors[color]);
                if format == TextureFormat::Rgb8 {
                    packed.extend_from_slice(&colors[color][..3]);
                } else {
                    packed.push([1, 127, 255][color]);
                }
            }
        }
        if let Some(offset) = descriptor.palette_offset() {
            packed.resize(descriptor.byte_len().unwrap() as usize, 0);
            for (index, color) in [1, 127, 255].into_iter().zip(colors) {
                let entry = offset as usize + index * 4;
                packed[entry..entry + 4].copy_from_slice(&color);
            }
        }
        let compact = register(&mut registry, descriptor, format!("{format:?}"), packed);
        let control = register(
            &mut registry,
            TextureDescriptor {
                format: TextureFormat::Rgba8,
                ..descriptor
            },
            format!("{format:?}-control"),
            rgba,
        );
        for variant in [0, 5, 10] {
            let render = |renderer: &mut Renderer, lease: &ResourceLease| {
                let frame = frame(lease.clone(), variant, &pool);
                let mut prepared = None;
                for _ in 0..8 {
                    match renderer.prepare(&frame) {
                        Ok(p) => {
                            prepared = Some(p);
                            break;
                        }
                        Err(error) if error.is_retryable() => {
                            renderer
                                .gpu
                                .device
                                .poll(wgpu::PollType::wait_indefinitely())
                                .unwrap();
                            renderer.poll().unwrap();
                        }
                        Err(error) => panic!("prepare failed: {error:?}"),
                    }
                }
                let prepared = prepared.expect("three upload rows become ready");
                let image = &prepared.images[&lease.handle()];
                assert_eq!(image.texture.format(), wgpu::TextureFormat::Rgba8Unorm);
                assert_eq!(
                    image.residency.as_ref().unwrap().bytes(),
                    u64::from(w * h) * 4
                );
                renderer.readback(prepared).unwrap()
            };
            let expected = render(&mut renderer, &control);
            assert!(
                expected
                    .iter()
                    .any(|pixel| pixel[0..3].iter().any(|&v| v > 0.05)),
                "{format:?} control variant {variant} did not sample visible color"
            );
            assert_eq!(
                render(&mut renderer, &compact),
                expected,
                "{format:?} variant {variant}"
            );
        }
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
    let mut registry = ResourceRegistry::new(1, 1 << 20).unwrap();
    let data = fragment.source.as_bytes().to_vec();
    let bytes = data.len() as u64;
    let shader = registry
        .register_effect_shader(
            ResourceVersion {
                key: AssetKey("effect".into()),
                version: ContentVersion(desc.shader_key),
            },
            desc,
            OwnedBytes::new(data, pool.reserve(bytes).unwrap()).unwrap(),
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
    let resources = ResourceSnapshot::capture([Ok(lease), Ok(shader)].into_iter(), pool).unwrap();
    let mut build = FrameBuild::new(
        bridge.record(FrameId(1)).unwrap(),
        resources,
        FrameInfo {
            logical_size: [64., 48.],
            physical_size: [64, 48],
        },
        BuildLimits { max_bytes: 1 << 20 },
        pool,
    )
    .unwrap();
    while !build
        .step(StepBudget {
            max_commands: 128,
            max_units: 65536,
            max_bytes: 1 << 20,
        })
        .unwrap()
        .complete
    {}
    build.finish().unwrap()
}
