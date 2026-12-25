#![cfg(feature = "gpu-tests")]
//! Submit bounded isolated groups through production replay without reading pixels.
#[allow(dead_code, reason = "shared UI fixture")]
#[path = "../../reel-ui/tests/support/fixture.rs"]
mod fixture;
#[allow(dead_code, reason = "shared frame compiler fixture")]
#[path = "../../reel-ui/tests/support/r01_fixture.rs"]
mod r01_fixture;

use r01_fixture::*;
use reel_core::identity::FrameId;
use reel_ui::{
    frame::{FrameInfo, FrameOp, InkBounds, RenderFrame},
    imaging::{
        Composite, MaskMode,
        record::{AppliedMask, Draw, Geometry, Group, Mask, Scene},
    },
    kurbo::{Affine, Rect},
    peniko::Color,
};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<std::alloc::System> = &INSTRUMENTED_SYSTEM;
// Allocation and profiling counters include every submission in this process.
static SUBMISSIONS: std::sync::Mutex<()> = std::sync::Mutex::new(());

const SIZE: [u32; 2] = [960, 544];
const TARGET_BYTES: u64 = SIZE[0] as u64 * SIZE[1] as u64 * 4;
const GROUPS: u64 = 16;
const WARM_FRAMES: usize = 40;
fn fill(scene: &mut Scene, rect: Rect, transform: Affine) {
    scene.draw(Draw::Fill {
        transform,
        fill_rule: Default::default(),
        brush: Color::from_rgba8(64, 128, 192, 192).into(),
        brush_transform: None,
        shape: Geometry::Rect(rect),
        composite: Composite::default(),
    });
}

fn frame() -> RenderFrame {
    let mut mask_scene = Scene::new();
    fill(
        &mut mask_scene,
        Rect::new(0., 0., 960., 544.),
        Affine::IDENTITY,
    );
    let mut scene = Scene::new();
    let mask = scene.define_mask(Mask::new(MaskMode::Alpha, mask_scene));
    for index in 0..GROUPS {
        scene.push_group(Group {
            mask: Some(AppliedMask::new(mask)),
            composite: Composite {
                alpha: 0.5,
                ..Default::default()
            },
            ..Default::default()
        });
        let transform = Affine::translate((
            40.5 + (index % 4) as f64 * 220.,
            30.5 + (index / 4) as f64 * 120.,
        )) * Affine::rotate(0.13);
        // Overlapping source primitives require group isolation; opacity cannot
        // be distributed to the draws. The mask is much larger than the source.
        for x in [0., 40.] {
            fill(&mut scene, Rect::new(x, 0., x + 80., 36.), transform);
        }
        scene.pop_group();
    }
    // Empty sources and a subsequent ordinary draw exercise scope restoration.
    scene.push_group(Group {
        composite: Composite {
            alpha: 0.5,
            ..Default::default()
        },
        ..Default::default()
    });
    scene.pop_group();
    fill(
        &mut scene,
        Rect::new(900., 500., 940., 530.),
        Affine::IDENTITY,
    );
    let mut widget = RecordWidget::new(scene);
    widget.clip = false;
    let mut bridge = widget_bridge(widget, Affine::IDENTITY);
    let pool = pool();
    let frame = bridge
        .record(FrameId(1))
        .unwrap()
        .compile(
            empty_snapshot(&pool),
            FrameInfo {
                logical_size: [960., 544.],
                physical_size: SIZE,
            },
            &[],
            limits(),
            &pool,
        )
        .unwrap();
    let mut groups = 0;
    let mut pixels = 0;
    for command in frame.commands().iter() {
        if let FrameOp::PushGroup(group) = &command.op
            && let InkBounds::Rect(rect) = group.ink_bounds
        {
            groups += 1;
            pixels += ((rect.x1.ceil() + 1.) - (rect.x0.floor() - 1.)) as u64
                * ((rect.y1.ceil() + 1.) - (rect.y0.floor() - 1.)) as u64;
        }
    }
    assert_eq!(groups, GROUPS);
    let previous = GROUPS * u64::from(SIZE[0]) * u64::from(SIZE[1]);
    assert!(pixels < previous / 50);
    eprintln!(
        "groups={GROUPS} full_composite_pixel_domain={previous} bounded_composite_pixel_domain={pixels} (coverage upper bounds, not GPU timings)"
    );
    frame
}

fn source_over_frame() -> RenderFrame {
    let mut scene = Scene::new();
    for _ in 0..4 {
        scene.push_group(Group::default());
        fill(
            &mut scene,
            Rect::new(30., 40., 430., 340.),
            Affine::IDENTITY,
        );
    }
    fill(
        &mut scene,
        Rect::new(120., 150., 600., 430.),
        Affine::IDENTITY,
    );
    for _ in 0..4 {
        scene.pop_group();
    }
    // A clipped single rectangle can carry its own group's opacity. Keep this
    // in the one-target contract so both backends exercise the shared folding plan.
    scene.push_group(Group {
        composite: Composite {
            alpha: 0.5,
            ..Default::default()
        },
        ..Default::default()
    });
    scene.push_clip(reel_ui::imaging::record::Clip::Fill {
        transform: Affine::IDENTITY,
        shape: Geometry::Rect(Rect::new(30., 40., 430., 340.)),
        fill_rule: Default::default(),
    });
    fill(&mut scene, Rect::new(0., 0., 960., 544.), Affine::IDENTITY);
    scene.pop_clip();
    scene.pop_group();
    let mut widget = RecordWidget::new(scene);
    widget.clip = false;
    let mut bridge = widget_bridge(widget, Affine::IDENTITY);
    let pool = pool();
    let frame = bridge
        .record(FrameId(3))
        .unwrap()
        .compile(
            empty_snapshot(&pool),
            FrameInfo {
                logical_size: [960., 544.],
                physical_size: SIZE,
            },
            &[],
            limits(),
            &pool,
        )
        .unwrap();
    assert_eq!(
        frame
            .commands()
            .iter()
            .filter(|c| matches!(c.op, FrameOp::PushGroup(_)))
            .count(),
        5
    );
    frame
}

fn nested_isolation_frame() -> RenderFrame {
    let mut scene = Scene::new();
    for index in 0..GROUPS {
        scene.push_group(Group::default());
        scene.push_group(Group {
            composite: Composite {
                alpha: 0.5,
                ..Default::default()
            },
            ..Default::default()
        });
        let transform = Affine::translate((
            20. + (index % 4) as f64 * 220.,
            20. + (index / 4) as f64 * 120.,
        ));
        for x in [0., 40.] {
            fill(&mut scene, Rect::new(x, 0., x + 80., 60.), transform);
        }
        scene.pop_group();
        scene.pop_group();
    }
    let mut widget = RecordWidget::new(scene);
    widget.clip = false;
    let mut bridge = widget_bridge(widget, Affine::IDENTITY);
    let pool = pool();
    let frame = bridge
        .record(FrameId(4))
        .unwrap()
        .compile(
            empty_snapshot(&pool),
            FrameInfo {
                logical_size: [960., 544.],
                physical_size: SIZE,
            },
            &[],
            limits(),
            &pool,
        )
        .unwrap();
    assert_eq!(
        frame
            .commands()
            .iter()
            .filter(|c| matches!(c.op, FrameOp::PushGroup(_)))
            .count(),
        GROUPS as usize * 2
    );
    frame
}

// The isolated 120 x 60 source includes raster padding and rounds to a 32-pixel bucket.
const NESTED_TARGET_BYTES: u64 = TARGET_BYTES + 128 * 64 * 4;
const ATLAS_TARGET_BYTES: u64 = TARGET_BYTES + 128 * 544 * 4;

#[test]
fn submitted_frames_fit_target_limits_and_report_allocations() {
    let _serial = SUBMISSIONS.lock().unwrap();
    measure("ordinary", source_over_frame(), TARGET_BYTES, false);
    measure("presentation", source_over_frame(), TARGET_BYTES, true);
    measure("masked", frame(), 3 * TARGET_BYTES, false);
    for width in [1, 2, 4, 8] {
        let limit = TARGET_BYTES + width * (NESTED_TARGET_BYTES - TARGET_BYTES);
        measure("composite", nested_isolation_frame(), limit, false);
    }
    measure("atlas", nested_isolation_frame(), ATLAS_TARGET_BYTES, false);
}

fn measure(case: &str, frame: RenderFrame, target_bytes: u64, present: bool) {
    use reel_render::gpu::{DeviceGeneration, Gpu, GpuLimits, Renderer, SurfacePass};
    let gpu = pollster::block_on(Gpu::request(
        &wgpu::Instance::default(),
        None,
        DeviceGeneration(1),
        GpuLimits {
            target_bytes,
            ..Default::default()
        },
    ))
    .unwrap();
    let info = gpu.adapter.get_info();
    let alignment = gpu.device.limits().min_uniform_buffer_offset_alignment;
    eprintln!(
        "adapter={:?} backend={:?} alignment={alignment}",
        info.name, info.backend
    );
    let output = present.then(|| {
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("sRGB presentation measurement"),
            size: wgpu::Extent3d {
                width: SIZE[0],
                height: SIZE[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });
        (
            SurfacePass::new(&gpu.device, format).unwrap(),
            texture.create_view(&Default::default()),
        )
    });
    let mut renderer = Renderer::new(gpu);
    let mut elapsed = [0u128; WARM_FRAMES];
    let (mut allocs, mut bytes, mut reallocs, mut peak, mut present_allocs, mut present_bytes) =
        (0, 0, 0, 0, 0, 0);
    for i in 0..=WARM_FRAMES {
        let region = Region::new(GLOBAL);
        let start = std::time::Instant::now();
        let mut prepared = renderer.prepare(&frame).unwrap();
        assert_eq!(renderer.usage().targets, target_bytes);
        peak = peak.max(renderer.usage().transient);
        if let Some((pass, view)) = &output {
            let encode = Region::new(GLOBAL);
            pass.encode(&renderer.gpu().device, &mut prepared, view);
            if i != 0 {
                let cost = encode.change();
                present_allocs += cost.allocations;
                present_bytes += cost.bytes_allocated;
            }
        }
        renderer.submit(prepared).unwrap();
        renderer
            .gpu()
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        renderer.poll().unwrap();
        if i != 0 {
            elapsed[i - 1] = start.elapsed().as_nanos();
            let cost = region.change();
            allocs += cost.allocations;
            reallocs += cost.reallocations;
            bytes += cost.bytes_allocated;
        }
    }
    elapsed.sort_unstable();
    eprintln!(
        "wgpu case={case} targets={target_bytes} peak_transient={peak} frames={WARM_FRAMES} allocations={allocs} reallocations={reallocs} allocated_bytes={bytes} encode_allocations={present_allocs} encode_bytes={present_bytes} p50_ns={} p95_ns={}",
        elapsed[WARM_FRAMES / 2],
        elapsed[WARM_FRAMES * 95 / 100 - 1]
    );
}

fn separable_frame(blend: reel_ui::frame::BlendMode, masked: bool) -> RenderFrame {
    let mut scene = Scene::new();
    for x in [20., 80.] {
        fill(
            &mut scene,
            Rect::new(x, 20., x + 140., 160.),
            Affine::IDENTITY,
        );
    }
    let mut widget = RecordWidget::new(scene);
    widget.opacity = 0.6;
    widget.blend = blend;
    if masked {
        widget.mask = Some(reel_ui::core::PaintImageMask {
            program: reel_ui::stage::MaskProgram::new(
                vec![reel_ui::stage::MaskOp::Constant(0.5_f32.to_bits())],
                vec![],
            )
            .unwrap(),
            images: vec![].into(),
            bounds: Rect::new(0., 0., 400., 300.),
            parameters: [0.; 5],
        });
    }
    let mut bridge = widget_bridge(widget, Affine::IDENTITY);
    let pool = pool();
    bridge
        .record(FrameId(1))
        .unwrap()
        .compile(
            empty_snapshot(&pool),
            FrameInfo {
                logical_size: [960., 544.],
                physical_size: SIZE,
            },
            &[],
            limits(),
            &pool,
        )
        .unwrap()
}
fn separable_modes() -> [reel_ui::frame::BlendMode; 7] {
    use reel_ui::peniko::Mix;
    [
        Mix::Overlay.into(),
        Mix::HardLight.into(),
        Mix::ColorDodge.into(),
        Mix::Lighten.into(),
        Mix::Difference.into(),
        Mix::SoftLight.into(),
        reel_ui::frame::BlendMode::LinearBurn,
    ]
}

#[test]
fn wgpu_separable_blends_and_masks_submit() {
    use reel_render::gpu::{DeviceGeneration, Gpu, Renderer};
    let _serial = SUBMISSIONS.lock().unwrap();
    let gpu = pollster::block_on(Gpu::request(
        &wgpu::Instance::default(),
        None,
        DeviceGeneration(1),
        Default::default(),
    ))
    .unwrap();
    let mut renderer = Renderer::new(gpu);
    for blend in separable_modes() {
        for masked in [false, true] {
            let frame = separable_frame(blend, masked);
            let prepared = renderer.prepare(&frame).unwrap();
            renderer.submit(prepared).unwrap();
            renderer
                .gpu()
                .device
                .poll(wgpu::PollType::wait_indefinitely())
                .unwrap();
            renderer.poll().unwrap();
        }
    }
}
