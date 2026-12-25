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
    let frame = bridge
        .record(FrameId(1))
        .unwrap()
        .compile(
            empty_snapshot(),
            FrameInfo {
                logical_size: [960., 544.],
                physical_size: SIZE,
            },
            &[],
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
    let frame = bridge
        .record(FrameId(3))
        .unwrap()
        .compile(
            empty_snapshot(),
            FrameInfo {
                logical_size: [960., 544.],
                physical_size: SIZE,
            },
            &[],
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
    let frame = bridge
        .record(FrameId(4))
        .unwrap()
        .compile(
            empty_snapshot(),
            FrameInfo {
                logical_size: [960., 544.],
                physical_size: SIZE,
            },
            &[],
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
const WIDE_TARGET_BYTES: u64 = TARGET_BYTES + 128 * 544 * 4;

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
    measure("wide", nested_isolation_frame(), WIDE_TARGET_BYTES, false);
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
    // Measure an entire submit, including wgpu's own CPU allocations.
    const WARMUP: usize = 8;
    let mut samples = [[0u64; WARM_FRAMES]; 9];
    let mut peak = 0;
    for tick in 0..WARMUP + WARM_FRAMES {
        let region = Region::new(GLOBAL);
        let start = std::time::Instant::now();
        let mut prepared = renderer.prepare(&frame).unwrap();
        let usage = renderer.usage();
        peak = peak.max(usage.total());
        let expected = match case {
            "composite" | "wide" => NESTED_TARGET_BYTES,
            _ => target_bytes,
        };
        assert_eq!(usage.targets, expected);
        if let Some((pass, view)) = &output {
            pass.encode(&renderer.gpu().device, &mut prepared, view);
        }
        let before_submit = region.change();
        let ready = start.elapsed();
        renderer.submit(prepared).unwrap();
        let submitted = start.elapsed();
        let after_submit = region.change();
        renderer
            .gpu()
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        renderer.poll().unwrap();
        let elapsed = start.elapsed();
        let cost = region.change();
        if let Some(i) = tick.checked_sub(WARMUP) {
            let allocations = |s: stats_alloc::Stats| (s.allocations + s.reallocations) as u64;
            let prep = allocations(before_submit);
            let submit = allocations(after_submit) - prep;
            for (series, value) in samples.iter_mut().zip([
                ready.as_nanos() as u64,
                (submitted - ready).as_nanos() as u64,
                submitted.as_nanos() as u64,
                (elapsed - submitted).as_nanos() as u64,
                elapsed.as_nanos() as u64,
                prep,
                submit,
                allocations(cost),
                cost.bytes_allocated as u64,
            ]) {
                series[i] = value;
            }
        }
    }
    eprint!(
        "wgpu case={case} budget={target_bytes} targets={} sampled_target_texture_bytes={peak} frames={WARM_FRAMES}",
        renderer.usage().targets
    );
    for (name, mut values) in [
        "prepare_ns",
        "submit_ns",
        "cpu_ns",
        "completion_ns",
        "frame_ns",
        "prepare_allocs",
        "submit_allocs",
        "allocs",
        "bytes",
    ]
    .into_iter()
    .zip(samples)
    {
        values.sort_unstable();
        let q = |p: usize| values[(WARM_FRAMES * p).div_ceil(100) - 1];
        eprint!(
            " {name}={}/{}/{} max_{}={}",
            q(50),
            q(95),
            q(99),
            name,
            q(100)
        );
    }
    eprintln!();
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
    bridge
        .record(FrameId(1))
        .unwrap()
        .compile(
            empty_snapshot(),
            FrameInfo {
                logical_size: [960., 544.],
                physical_size: SIZE,
            },
            &[],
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
