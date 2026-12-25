//! Dedicated desktop measurements. Run one ignored case per release process.
//! Pace accepted frames at 60 Hz and advance the story by one fixed step per frame.
//! Wall time includes the fence and acceptance, excluding pacing and inspection.
#![cfg(feature = "gpu-tests")]

#[path = "whole_frame/assets.rs"]
mod assets;
use assets::Files;
use reel_core::{
    clock::MonoTime,
    identity::{FrameId, SurfaceEpoch},
};
use reel_engine::{
    Epoch, InteractionView, Reading, SessionId,
    aside::{SliceBudget, VmLimits, source},
};
use reel_player::{assets::AssetKind, session::Game};
use reel_render::effect::{prepare_shader, ShaderTarget};
use reel_render::gpu::{DeviceGeneration, Gpu, GpuError, Renderer, SurfacePass};
use reel_ui::{
    app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
    bridge::{NoticeResult, PresentationBridge, PresentationNotice, PresentationOutcome},
    core::{DefaultProperties, Widget, WidgetId},
    dpi::PhysicalSize,
    frame::{FrameDraw, FrameInfo, FrameOp, RenderFrame},
    peniko::Brush,
    resources::{EffectShaderFormat, ResourceLease, ResourceSnapshot, ResourceView},
};
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};
use std::{
    alloc::System,
    sync::Arc,
    time::{Duration, Instant},
};

#[global_allocator]
static HEAP: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;
const SIZE: [u32; 2] = [960, 544];
const STEP: u64 = 16_666_667;
const WARM: u64 = 16;
const FRAMES: u64 = 180;

struct Scene {
    font: ResourceLease,
    game: Game,
    bridge: PresentationBridge,
    root: WidgetId,
    renderer: Renderer,
    present: SurfacePass,
    output: wgpu::TextureView,
    next_frame: Instant,
    _files: Files,
}

impl Scene {
    fn new(code: &str, mut files: Files) -> Self {
        let story = source::compile_story(code, "whole_frame", 1, "main").unwrap();
        for def in story.effects.definitions() {
            let shader = prepare_shader(def.id, &def.program, ShaderTarget::Wgsl).unwrap();
            files.write(EffectShaderFormat::Wgsl.asset_path(def.id), &shader.bytes);
        }
        files.write("latin.ttf".into(), include_bytes!(
            "../../../tests/fixtures/fonts/atkinson-hyperlegible/AtkinsonHyperlegible-Regular.ttf"
        ));
        let assets = files.open();
        let request = assets.request("latin.ttf", AssetKind::Font).unwrap();
        let font = loop {
            assets.maintain();
            if let Some(lease) = assets.take_ready(request).unwrap() {
                break lease;
            }
            std::thread::yield_now();
        };
        let ResourceView::Font(blob) = font.view() else {
            unreachable!()
        };
        let game = Game::from_compiled(
            Reading::new(SessionId(1), Epoch(1)).unwrap(),
            story,
            "en",
            VmLimits::default(),
            assets,
            Default::default(),
        )
        .unwrap();
        let widget = game.widget().prepare();
        let root = widget.id();
        let render_root = RenderRoot::new(
            widget,
            |_| {},
            RenderRootOptions {
                default_properties: Arc::new(DefaultProperties::new()),
                use_system_fonts: false,
                size_policy: WindowSizePolicy::User,
                size: PhysicalSize::new(SIZE[0], SIZE[1]),
                scale_factor: 1.,
                default_font: Some(blob.clone()),
            },
        );
        let gpu = pollster::block_on(Gpu::request(
            &wgpu::Instance::default(),
            None,
            DeviceGeneration(1),
            Default::default(),
        ))
        .unwrap();
        let adapter = gpu.adapter.get_info();
        eprintln!(
            "adapter={} backend={:?} size={}x{} hz=60",
            adapter.name, adapter.backend, SIZE[0], SIZE[1]
        );
        let format = wgpu::TextureFormat::Rgba8UnormSrgb;
        let output = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("whole frame sRGB display"),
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
        Self {
            font,
            game,
            bridge: PresentationBridge::new(render_root, SurfaceEpoch(1), 4),
            root,
            present: SurfacePass::new(&gpu.device, format).unwrap(),
            output: output.create_view(&Default::default()),
            renderer: Renderer::new(gpu),
            next_frame: Instant::now(),
            _files: files,
        }
    }

    fn wait_gpu(&mut self) {
        self.renderer
            .gpu()
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        self.renderer.poll().unwrap();
    }

    fn frame(&mut self, index: u64) -> (RenderFrame, Sample) {
        let host = Instant::now();
        if self.next_frame > host {
            std::thread::sleep(self.next_frame - host);
        } else {
            self.next_frame = host;
        }
        self.next_frame += Duration::from_nanos(STEP);
        let now = STEP * index;
        let region = Region::new(HEAP);
        let start = Instant::now();
        let (source, receipt) = loop {
            self.game.tick(SliceBudget::default(), || now).unwrap();
            self.game.sync(&mut self.bridge, self.root).unwrap();
            if let Some(fault) = self.game.session.fault().unwrap() {
                panic!("script failed at tick {index}: {fault:?}");
            }
            if !self.game.images_pending()
                && self
                    .game
                    .wake_deadline(MonoTime(now))
                    .is_none_or(|next| next.0 > now)
                && let Some(candidate) = self
                    .game
                    .record(&mut self.bridge, self.root, FrameId(index))
                    .unwrap()
            {
                break candidate;
            }
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "blocked tick {index}"
            );
            if self.game.images_pending() {
                std::thread::yield_now();
            }
        };
        let images = self.game.image_resources();
        let transitions = self.game.transition_resources();
        let resources = ResourceSnapshot::capture(
            std::iter::once(&self.font)
                .chain(images)
                .chain(transitions)
                .cloned()
                .map(Ok),
        )
        .unwrap();
        let frame = source
            .compile(
                resources,
                FrameInfo {
                    logical_size: SIZE.map(f64::from),
                    physical_size: SIZE,
                },
                receipt.frame_transitions(),
            )
            .unwrap();
        let scene = start.elapsed();
        let mut prepared = loop {
            match self.renderer.prepare(&frame) {
                Ok(prepared) => break prepared,
                Err(GpuError::Preparing) => self.wait_gpu(),
                Err(error) => panic!("GPU preparation failed at tick {index}: {error:?}"),
            }
        };
        self.present
            .encode(&self.renderer.gpu().device, &mut prepared, &self.output);
        let usage = self.renderer.usage();
        let heap = HEAP.stats();
        let ready = start.elapsed();
        self.renderer.submit(prepared).unwrap();
        let submitted = start.elapsed();
        self.wait_gpu();
        let completed = start.elapsed();
        assert_eq!(
            self.bridge.resolve(PresentationNotice::new(
                frame.key(),
                SurfaceEpoch(1),
                PresentationOutcome::Accepted(frame.frame_id())
            )),
            NoticeResult::Accepted
        );
        self.game
            .presented_frame(&self.bridge, &receipt, Some(&frame), now)
            .unwrap();
        let elapsed = start.elapsed();
        let cost = region.change();
        let ns = [
            scene,
            ready,
            submitted - ready,
            completed - submitted,
            elapsed,
        ]
        .map(|t| t.as_nanos() as u64);
        (
            frame,
            Sample {
                ns,
                allocations: (cost.allocations + cost.reallocations) as u64,
                heap: heap.bytes_allocated.saturating_sub(heap.bytes_deallocated) as u64,
                target_textures: usage.total(),
                budget_peak: usage.shared.unwrap().peak_bytes,
            },
        )
    }
}

#[derive(Clone, Copy)]
struct Sample {
    ns: [u64; 5],
    allocations: u64,
    heap: u64,
    target_textures: u64,
    budget_peak: u64,
}

fn report(case: &str, rows: &[Sample]) {
    let n = rows.len();
    assert!(n > 0);
    let mut values = Vec::with_capacity(n);
    eprint!("scene={case} frames={n}");
    for (metric, field) in [
        ("scene_ns", (|row: &Sample| row.ns[0]) as fn(&Sample) -> u64),
        ("prepare_ns", |row| row.ns[1]),
        ("submit_ns", |row| row.ns[2]),
        ("completion_ns", |row| row.ns[3]),
        ("allocs", |row| row.allocations),
        ("frame_ns", |row| row.ns[4]),
    ] {
        values.clear();
        values.extend(rows.iter().map(field));
        values.sort_unstable();
        let p = |q: usize| values[(n * q).div_ceil(100) - 1];
        eprint!(" {metric}={}/{}/{}/{}", p(50), p(95), p(99), p(100));
    }
    let peak_heap = rows.iter().map(|s| s.heap).max().unwrap();
    let peak_textures = rows.iter().map(|s| s.target_textures).max().unwrap();
    let budget_peak = rows[n - 1].budget_peak;
    let over = rows.iter().filter(|s| s.ns[4] > 16_670_000).count();
    eprintln!(
        " over_16_67_ms={over}/{n} peak_sampled_heap={peak_heap} peak_sampled_targets_textures={peak_textures} budget_peak_since_start={budget_peak}"
    );
    assert!(
        values[(99 * n).div_ceil(100) - 1] < 8_000_000 && over == 0,
        "{case} exceeded budget"
    );
}

#[test]
#[ignore = "release GPU measurement"]
fn dialogue() {
    let mut files = Files::new();
    files.cast();
    let mut scene = Scene::new(include_str!("whole_frame/dialogue.aside"), files);
    let mut rows = Vec::with_capacity(FRAMES as usize);
    let mut previous: Option<([f64; 3], f64, _)> = None;
    let mut reveals = 0;
    for index in 1..=WARM + FRAMES {
        let (frame, sample) = scene.frame(index);
        if index <= WARM {
            continue;
        }
        let Some(InteractionView::Dialogue(line)) = scene.game.session.reader().view().interaction
        else {
            panic!("dialogue missing")
        };
        let mut actors = 0;
        let mut x = [0.; 3];
        let mut glyphs = 0;
        for command in frame.commands().iter() {
            match command.op {
                FrameOp::Draw(FrameDraw::Fill {
                    brush: Brush::Image(image),
                    transform,
                    ..
                }) => {
                    let layout = frame
                        .drawing()
                        .resources()
                        .lease(image.image.resource)
                        .unwrap()
                        .image_descriptor()
                        .unwrap()
                        .layout;
                    if layout.trim != [0, 0] {
                        x[actors] = transform.as_coeffs()[4];
                        actors += 1;
                    }
                }
                FrameOp::Draw(FrameDraw::GlyphRun(_)) => glyphs += 1,
                _ => {}
            }
        }
        assert_eq!(actors, 3);
        assert!(glyphs > 1);
        let count = line.reveal().revealed_count;
        let alpha = scene
            .game
            .session
            .stage()
            .nodes()
            .map(|n| n.props.opacity)
            .fold(1., f64::min);
        if let Some((prev_x, prev_alpha, prev_count)) = previous {
            assert!(
                prev_x.into_iter().zip(x).all(|(a, b)| a != b),
                "motion stopped at tick {index}"
            );
            assert_ne!(prev_alpha, alpha, "fade stopped at tick {index}");
            reveals += usize::from(count > prev_count);
        }
        previous = Some((x, alpha, count));
        rows.push(sample);
    }
    assert!(reveals > 30, "only {reveals} reveal updates");
    eprintln!("actors=3 reveal_updates={reveals}");
    report("dialogue", &rows);
}

#[test]
#[ignore = "release GPU measurement"]
fn transition() {
    let mut files = Files::new();
    files.effects();
    let mut scene = Scene::new(include_str!("whole_frame/transition.aside"), files);
    let mut rows = Vec::with_capacity(FRAMES as usize);
    let mut progress = 0.;
    let mut minimum = usize::MAX;
    for index in 1..=WARM + FRAMES {
        let (frame, sample) = scene.frame(index);
        if index <= WARM {
            continue;
        }
        let [wipe] = frame.drawing().transitions() else {
            panic!("expected one transition at tick {index}")
        };
        assert!(wipe.mask.is_some() && wipe.capture_included);
        assert!(
            wipe.progress > progress && wipe.progress < 1.,
            "stalled at tick {index} ({progress} to {})",
            wipe.progress
        );
        progress = wipe.progress;
        let mut blur = false;
        let mut sprites = 0;
        for command in frame.commands().iter() {
            match command.op {
                FrameOp::PushGroup(group) => blur |= group.effect.is_some(),
                FrameOp::Draw(FrameDraw::Sprites(batch)) => sprites += batch.instances.len(),
                _ => {}
            }
        }
        assert!(
            blur && sprites >= 300,
            "tick {index} blur={blur} sprites={sprites}"
        );
        minimum = minimum.min(sprites);
        rows.push(sample);
    }
    eprintln!("transition_progress={progress} min_particles={minimum}");
    report("transition", &rows);
}

#[test]
#[ignore = "release GPU measurement"]
fn history() {
    use reel_ui::stage::NodeKind;
    let mut scene = Scene::new(include_str!("whole_frame/history.aside"), Files::new());
    let mut rows = Vec::with_capacity(540);
    let mut settings = Vec::with_capacity(41);
    let mut history_visible = true;
    let mut scroll_frames = 0;
    let mut peak_rows = 0;
    let mut last = 0.;
    for index in 1..=540 {
        let (frame, sample) = scene.frame(index);
        if index <= WARM {
            continue;
        }
        let stage = scene.game.session.stage();
        let (visible, y) = stage
            .nodes()
            .find_map(|node| match &node.kind {
                NodeKind::Scroll { offset, .. } => Some((node.props.visible, offset.y)),
                _ => None,
            })
            .unwrap();
        let lines = stage.nodes().filter(|node| {
            matches!(&node.kind, NodeKind::Text(text) if text.as_ref().starts_with("Entry "))
        }).count();
        peak_rows = peak_rows.max(lines);
        let runs = frame
            .commands()
            .iter()
            .filter(|cmd| matches!(cmd.op, FrameOp::Draw(FrameDraw::GlyphRun(_))))
            .count();
        assert!(
            runs >= 8,
            "tick {index} visible={visible} y={y} mounted={lines} runs={runs}"
        );
        if visible && settings.is_empty() {
            assert!(y > last, "scroll stalled at tick {index} offset={y}");
            last = y;
            scroll_frames += 1;
        }
        if history_visible && !visible {
            settings.push(sample);
        }
        history_visible = visible;
        rows.push(sample);
        if settings.len() == 41 {
            break;
        }
    }
    eprintln!(
        "scroll_frames={scroll_frames} distance={last} max_mounted={peak_rows} settings_opens={}",
        settings.len()
    );
    assert!(scroll_frames >= FRAMES && last >= 18_000.);
    assert!((12..80).contains(&peak_rows));
    assert_eq!(settings.len(), 41);
    report("history", &rows);
    report("scroll", &rows[..scroll_frames as usize]);
    report("settings_cold", &settings[..1]);
    report("settings_hot", &settings[1..]);
}
