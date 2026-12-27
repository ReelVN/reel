use super::*;
use crate::{
    session::{Game, Progress, StoryState},
    assets::AssetOptions,
};
use reel_core::{
    identity::{FrameId, SurfaceEpoch},
};
use reel_engine::aside::{SliceBudget, VmLimits};
use reel_ui::{
    bridge::{NoticeResult, PresentationNotice, PresentationOutcome},
    frame::{FrameDraw, FrameInfo, FrameOp, RenderFrame},
    peniko::Brush,
    resources::ResourceSnapshot,
    widgets::Image,
};
use std::{
    sync::{
        Arc,
        mpsc::{self, Receiver},
    },
    time::Duration,
};

const STORY: &str = r#"
fn main() {
    let picture = image("assets/panels.png");
    stage.replace(stack() {
        picture;
        image("assets/panels.png", x: 180, width: 80);
        image("assets/panels.png", x: 280, height: 45);
        image("assets/panels.png", y: 110, width: 100, height: 100, fit: "contain");
        image("assets/panels.png", x: 120, y: 110, width: 100, height: 100, fit: "cover", opacity: 0.5);
        image("assets/panels.png", x: 240, y: 110, width: 100, height: 100, fit: "stretch");
    });
    narrator("A");
    picture.source = "assets/sun.jpg";
    picture.width = 80;
    narrator("B");
}
"#;

fn fixture() -> (Game, PresentationBridge, WidgetId, Receiver<()>) {
    fixture_with_assets(crate::assets::Assets::directory(
        AssetOptions::default(),
        crate::assets::tests::fixture_directory(),
    ))
}
fn fixture_with_assets(
    assets: crate::assets::Assets,
) -> (Game, PresentationBridge, WidgetId, Receiver<()>) {
    fixture_with_source(STORY, assets)
}
fn fixture_with_source(
    source: &str,
    assets: crate::assets::Assets,
) -> (Game, PresentationBridge, WidgetId, Receiver<()>) {
    let mut driver = Game::from_compiled(
        super::tests::session(),
        reel_engine::aside::source::compile_story(source, "main", 1, "main").unwrap(),
        "en",
        VmLimits::default(),
        assets,
        Default::default(),
    )
    .unwrap();
    let (send, receive) = mpsc::channel();
    driver.set_resource_waker(Arc::new(move || {
        let _ = send.send(());
    }));
    let (bridge, root) = super::tests::mount(&driver);
    (driver, bridge, root, receive)
}
fn drive(driver: &mut Game) {
    for _ in 0..10000 {
        match driver
            .run_script(SliceBudget::default(), 256, || 0)
            .unwrap()
        {
            Progress::Finished => return,
            Progress::Faulted(_) => panic!("{:?}", driver.session.fault().unwrap()),

            _ => {}
        }
        if driver.session.stage_ready() && !driver.has_runnable_tasks() {
            return;
        }
    }
    panic!("story failed to yield")
}
fn settle(driver: &mut Game, bridge: &mut PresentationBridge, root: WidgetId, wake: &Receiver<()>) {
    driver.sync(bridge, root).unwrap();
    while driver.images_pending() {
        wake.recv_timeout(Duration::from_secs(10))
            .expect("background completion must wake host");
        driver.sync(bridge, root).unwrap();
    }
}
fn frame(
    driver: &mut Game,
    bridge: &mut PresentationBridge,
    root: WidgetId,
    id: u64,
) -> RenderFrame {
    frame_with_info(
        driver,
        bridge,
        root,
        id,
        FrameInfo {
            logical_size: [640., 420.],
            physical_size: [640, 420],
        },
    )
}
fn frame_with_info(
    driver: &mut Game,
    bridge: &mut PresentationBridge,
    root: WidgetId,
    id: u64,
    info: FrameInfo,
) -> RenderFrame {
    frame_with_receipt(driver, bridge, root, id, info).0
}
fn frame_with_receipt(
    driver: &mut Game,
    bridge: &mut PresentationBridge,
    root: WidgetId,
    id: u64,
    info: FrameInfo,
) -> (RenderFrame, RecordedProjection) {
    let (source, receipt) = driver
        .record(bridge, root, FrameId(id))
        .unwrap()
        .expect("settled frame");
    let key = source.key();

    let resources =
        ResourceSnapshot::capture(driver.image_resources().iter().cloned().map(Ok)).unwrap();
    let frame = source.compile(resources, info, &[]).unwrap();
    assert_eq!(
        bridge.resolve(PresentationNotice::new(
            key,
            SurfaceEpoch(1),
            PresentationOutcome::Accepted(FrameId(id))
        )),
        NoticeResult::Accepted
    );
    driver.presented_frame(bridge, &receipt, None, 0).unwrap();
    (frame, receipt)
}
fn image_ids(bridge: &PresentationBridge, root: WidgetId) -> Vec<WidgetId> {
    fn walk(widget: WidgetRef<'_, dyn Widget>, ids: &mut Vec<WidgetId>) {
        if widget.downcast::<Image>().is_some() {
            ids.push(widget.id());
        }
        for child in widget.children() {
            walk(child, ids);
        }
    }
    let mut ids = Vec::new();
    walk(bridge.root().get_widget(root).unwrap(), &mut ids);
    ids
}
fn advance(driver: &mut Game, bridge: &mut PresentationBridge, root: WidgetId, id: &mut u64) {
    for _ in 0..2 {
        let widget = bridge
            .root()
            .get_widget(root)
            .unwrap()
            .downcast::<SessionWidget>()
            .unwrap();
        let point = widget.viewport.to_rect().center();
        for kind in ["move", "down", "up"] {
            driver
                .handle_pointer(bridge, super::tests::mouse(kind, (point.x, point.y)))
                .unwrap();
        }
        driver.sync(bridge, root).unwrap();
        *id += 1;
        frame(driver, bridge, root, *id);
    }
}
fn image_transforms(frame: &RenderFrame) -> Vec<[f64; 6]> {
    frame
        .commands()
        .iter()
        .filter_map(|command| {
            if let FrameOp::Draw(FrameDraw::Fill {
                transform,
                brush: Brush::Image(_),
                ..
            }) = &command.op
            {
                Some(transform.as_coeffs())
            } else {
                None
            }
        })
        .collect()
}
fn image_pixel_ids(frame: &RenderFrame) -> Vec<u64> {
    frame
        .commands()
        .iter()
        .filter_map(|command| {
            if let FrameOp::Draw(FrameDraw::Fill {
                brush: Brush::Image(image),
                ..
            }) = &command.op
            {
                let lease = frame
                    .resources()
                    .leases()
                    .iter()
                    .find(|lease| lease.handle() == image.image.resource)
                    .expect("image handle must resolve in this frame's snapshot");
                Some(crate::test_image::data(lease).data.id())
            } else {
                None
            }
        })
        .collect()
}
#[test]
fn author_image_pipeline_preserves_atomic_scene_identity_and_final_frame() {
    image_pipeline(fixture());
    image_pipeline(fixture_with_assets(crate::assets::tests::memory_assets()));
}

#[test]
fn clipped_overlay_loads_on_entry_and_keeps_a_mirrored_image_visible() {
    let source = r#"fn main() {
        let incoming = image("assets/sun.jpg", x: 800);
        stage.replace(stack(width: 400, height: 200, clip: true) {
            image("assets/panels.png", x: 425, scale_x: -1);
            image("assets/missing.png", y: 500, width: 80);
            incoming;
        });
        await stage.presented();
        incoming.x = 20;
        await stage.presented();
    }"#;
    let (mut game, mut bridge, root, wake) =
        fixture_with_source(source, crate::assets::tests::memory_assets());
    drive(&mut game);
    settle(&mut game, &mut bridge, root, &wake);
    assert!(game.images.is_required("assets/panels.png"));
    assert!(!game.images.is_required("assets/sun.jpg"));
    let first = frame(&mut game, &mut bridge, root, 1);
    drive(&mut game);
    settle(&mut game, &mut bridge, root, &wake);
    let second = frame(&mut game, &mut bridge, root, 2);
    assert_eq!(image_pixel_ids(&first).len(), 1);
    assert_eq!(image_pixel_ids(&second).len(), 2);
}

#[test]
fn image_strip_jumps_over_a_missing_page_and_uses_the_short_tail() {
    let source = r#"fn main() {
        let strip = image_strip(["assets/panels.png", "missing.png",
            "assets/sun.jpg", "assets/panels.png"],
            axis:"horizontal", width:1400, height:200, page_size:400);
        stage.replace(stack(width:400, height:200, clip:true) { strip });
        for x in [0, -1000, 0] {
            strip.x = x;
            await stage.presented(owner:strip);
        }
    }"#;
    let (mut game, mut bridge, root, wake) =
        fixture_with_source(source, crate::assets::tests::memory_assets());
    for (tick, count) in [1, 2, 1].into_iter().enumerate() {
        drive(&mut game);
        settle(&mut game, &mut bridge, root, &wake);
        assert!(!game.images.is_required("missing.png"));
        let visible = frame(&mut game, &mut bridge, root, 1 + tick as u64);
        assert_eq!(image_pixel_ids(&visible).len(), count);
    }
}

#[test]
fn releasing_a_button_during_a_cold_skin_load_keeps_the_accepted_gesture() {
    let source = r#"fn main() {
        let control = button("Ready", width: 160, height: 90, on_click: |event| {
            event.target.label = "Clicked";
        });
        control.add(image(image_skin(control, "assets/panels.png", pressed: "assets/sun.jpg"),
            width: 160, height: 90));
        stage.replace(control);
    }"#;
    let (mut driver, mut bridge, root, wake) =
        fixture_with_source(source, crate::assets::tests::memory_assets());
    drive(&mut driver);
    settle(&mut driver, &mut bridge, root, &wake);
    let accepted = frame(&mut driver, &mut bridge, root, 1);
    let base = image_pixel_ids(&accepted);
    assert_eq!(base.len(), 1);

    let pointer = |kind| super::tests::mouse(kind, (50., 30.));
    driver.handle_pointer(&mut bridge, pointer("move")).unwrap();
    driver.handle_pointer(&mut bridge, pointer("down")).unwrap();
    drive(&mut driver);
    driver.sync(&mut bridge, root).unwrap();
    assert!(driver.images.is_required("assets/sun.jpg"));
    assert!(driver.images_pending());
    assert!(
        driver
            .record(&mut bridge, root, FrameId(2))
            .unwrap()
            .is_none()
    );

    driver.handle_pointer(&mut bridge, pointer("up")).unwrap();
    drive(&mut driver);
    settle(&mut driver, &mut bridge, root, &wake);
    assert!(driver.session.stage().nodes().any(|node| {
        matches!(&node.kind, reel_ui::stage::NodeKind::Button { label, .. }
            if label.as_deref() == Some("Clicked"))
    }));
    assert!(!driver.images.is_required("assets/sun.jpg"));
    let released = frame(&mut driver, &mut bridge, root, 3);
    assert_eq!(image_pixel_ids(&released), base);
    assert_eq!(image_pixel_ids(&accepted), base);
}

fn image_pipeline(
    (mut driver, mut bridge, root, wake): (Game, PresentationBridge, WidgetId, Receiver<()>),
) {
    drive(&mut driver);
    settle(&mut driver, &mut bridge, root, &wake);
    let mut id = 1;
    let (first, first_receipt) = frame_with_receipt(
        &mut driver,
        &mut bridge,
        root,
        id,
        FrameInfo {
            logical_size: [640., 420.],
            physical_size: [640, 420],
        },
    );
    let ids = image_ids(&bridge, root);
    assert_eq!(ids.len(), 6);
    assert_eq!(driver.image_resources().len(), 1);
    let resident = driver.images.assets.output_pool();
    assert_eq!(resident.usage().bytes, 160 * 90 * 4);
    let pixel_ids = image_pixel_ids(&first);
    assert_eq!(pixel_ids.len(), 6);
    assert!(
        pixel_ids.iter().all(|id| *id == pixel_ids[0]),
        "every image node must share the decoded blob"
    );
    let transforms = image_transforms(&first);
    let expected = [
        [1., 0., 0., 1., 0., 0.],
        [0.5, 0., 0., 0.5, 180., 0.],
        [0.5, 0., 0., 0.5, 280., 0.],
        [0.625, 0., 0., 0.625, 0., 131.875],
        [
            100. / 90.,
            0.,
            0.,
            100. / 90.,
            120. - (160. * 100. / 90. - 100.) / 2.,
            110.,
        ],
        [0.625, 0., 0., 100. / 90., 240., 110.],
    ];
    assert_eq!(transforms.len(), expected.len());
    for (actual, expected) in transforms.iter().zip(expected) {
        for (actual, expected) in actual.iter().zip(expected) {
            assert!((actual - expected).abs() < 1e-9, "actual={transforms:?}");
        }
    }
    eprintln!("image transforms={transforms:?}");
    assert!(first.commands().iter().any(
        |command| matches!(&command.op, FrameOp::PushGroup(group) if group.composite.alpha == 0.5)
    ));
    assert!(!first.commands().iter().any(|command| {
        matches!(&command.op, FrameOp::PushClip(_)) && ids.contains(&command.origin.at.owner)
    }));
    let bounds: Vec<_> = first
        .commands()
        .iter()
        .filter_map(|command| match &command.op {
            FrameOp::Draw(FrameDraw::Fill {
                shape: reel_ui::imaging::record::Geometry::Rect(rect),
                brush: Brush::Image(_),
                ..
            }) => Some(*rect),
            _ => None,
        })
        .collect();
    assert_eq!(bounds.len(), 6);
    for (index, rect) in bounds.iter().enumerate() {
        let expected = if index == 4 {
            [35., 0., 125., 90.]
        } else {
            [0., 0., 160., 90.]
        };
        for (actual, expected) in [rect.x0, rect.y0, rect.x1, rect.y1]
            .into_iter()
            .zip(expected)
        {
            assert!((actual - expected).abs() < 1e-9, "image {index}: {rect:?}");
        }
    }
    advance(&mut driver, &mut bridge, root, &mut id);
    drive(&mut driver);
    driver.sync(&mut bridge, root).unwrap();
    assert!(driver.images_pending());
    assert_eq!(image_ids(&bridge, root), ids);
    assert_eq!(driver.image_resources().len(), 1);
    assert!(
        driver
            .record(&mut bridge, root, FrameId(id + 1))
            .unwrap()
            .is_none(),
        "pending replacement retains the submitted frame"
    );
    assert_eq!(image_transforms(&first), transforms);
    assert_eq!(image_pixel_ids(&first), pixel_ids);
    driver
        .presented_frame(&bridge, &first_receipt, None, 0)
        .unwrap();
    assert!(
        driver.binding.borrow().accepted.is_none(),
        "presenting the retained scene must not re-enable story input"
    );
    settle(&mut driver, &mut bridge, root, &wake);
    assert_eq!(image_ids(&bridge, root), ids);
    assert_eq!(driver.image_resources().len(), 2);
    assert_eq!(resident.usage().bytes, (160 * 90 + 96 * 96) * 4);
    id += 2;
    let changed = frame(&mut driver, &mut bridge, root, id);
    assert_ne!(image_transforms(&changed), transforms);
    let changed_pixels = image_pixel_ids(&changed);
    assert_ne!(changed_pixels[0], pixel_ids[0]);
    assert_eq!(&changed_pixels[1..], &pixel_ids[1..]);
    assert_eq!(
        image_transforms(&changed)[0],
        [80. / 96., 0., 0., 80. / 96., 0., 0.]
    );
    advance(&mut driver, &mut bridge, root, &mut id);
    drive(&mut driver);
    assert_eq!(driver.session.state(), StoryState::Finished);
    driver.sync(&mut bridge, root).unwrap();
    let final_frame = frame(&mut driver, &mut bridge, root, id + 1);
    assert_eq!(image_ids(&bridge, root), ids);
    assert_eq!(image_transforms(&changed), image_transforms(&final_frame));
    assert_eq!(image_pixel_ids(&final_frame), changed_pixels);
    for _ in 0..4 {
        driver.sync(&mut bridge, root).unwrap();
    }
    assert!(!driver.images_pending());
    #[cfg(feature = "window")]
    assert!(!driver.images_need_poll());
    driver.close().unwrap();
    assert!(
        final_frame
            .resources()
            .leases()
            .iter()
            .all(|lease| !lease.is_retired())
    );
    driver.sync(&mut bridge, root).unwrap();
    assert!(driver.image_resources().is_empty());
    assert!(image_ids(&bridge, root).is_empty());
    let closed_frame = frame(&mut driver, &mut bridge, root, id + 2);
    assert!(image_transforms(&closed_frame).is_empty());
    assert_eq!(driver.session.state(), StoryState::Finished);
    drop(driver);
    drop(bridge);
    drop(first);
    drop(changed);
    drop(final_frame);
    assert_eq!(resident.usage().bytes, 0);
    eprintln!(
        "after close and accepted-frame release: resident={:?}",
        resident.usage()
    );
}

#[cfg(feature = "window")]
#[test]
#[cfg(feature = "gpu-tests")]
fn author_image_gpu_fit_alpha_and_clip_pixels() {
    use reel_render::gpu::{DeviceGeneration, Gpu, GpuLimits, Renderer};
    let (mut driver, mut bridge, root, wake) = fixture();
    drive(&mut driver);
    settle(&mut driver, &mut bridge, root, &wake);
    let first_frame = frame(&mut driver, &mut bridge, root, 1);
    let instance = wgpu::Instance::default();
    let limits = GpuLimits::default();
    let gpu =
        pollster::block_on(Gpu::request(&instance, None, DeviceGeneration(1), limits)).unwrap();
    let mut renderer = Renderer::new(gpu);
    let prepared = renderer.prepare(&first_frame).unwrap();
    let pixels = renderer.readback(prepared).unwrap();
    fn linear(byte: u8) -> f32 {
        let c = f32::from(byte) / 255.;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }
    let red = [linear(224), linear(64), linear(48), 1.];
    let alpha = 128. / 255.;
    let blue = [
        linear(32) * alpha,
        linear(112) * alpha,
        linear(224) * alpha,
        alpha,
    ];
    // Uncovered stage pixels and translucent images composite over opaque black.
    let background = [0., 0., 0., 1.];
    let check = |pixels: &[[f32; 4]], points: &[(usize, usize, [f32; 4])]| {
        for &(x, y, mut expected) in points {
            expected[3] = 1.;
            let actual = pixels[y * 640 + x];
            assert!(
                actual
                    .into_iter()
                    .zip(expected)
                    .all(|(a, b)| (a - b).abs() < 0.006),
                "({x},{y}) actual={actual:?} expected={expected:?}"
            );
        }
    };
    check(
        &pixels,
        &[
            (20, 20, red),
            (120, 20, blue),
            (170, 20, [0.; 4]),
            (190, 20, red),
            (250, 20, blue),
            (190, 55, [0.; 4]),
            (290, 20, red),
            (350, 20, blue),
            (290, 55, [0.; 4]),
            (20, 130, [0.; 4]),
            (20, 150, red),
            (80, 150, blue),
            (20, 195, [0.; 4]),
            (110, 150, [0.; 4]),
            (140, 150, red.map(|c| c * 0.5)),
            (200, 150, blue.map(|c| c * 0.5)),
            (230, 150, [0.; 4]),
            (140, 215, [0.; 4]),
            (260, 130, red),
            (320, 130, blue),
            (350, 150, [0.; 4]),
        ],
    );
    assert!(!renderer.has_pending());
    let pooled_targets = renderer.usage().targets;
    // Edit the source through the author script and live widget projection.
    let mut id = 1;
    advance(&mut driver, &mut bridge, root, &mut id);
    drive(&mut driver);
    settle(&mut driver, &mut bridge, root, &wake);
    let changed_frame = frame(&mut driver, &mut bridge, root, id + 1);
    let changed_pixels = renderer
        .readback(renderer.prepare(&changed_frame).unwrap())
        .unwrap();
    check(
        &changed_pixels,
        &[
            (5, 5, [linear(20), linear(48), linear(88), 1.]),
            (40, 40, [linear(255), linear(200), linear(48), 1.]),
            (20, 85, background),
            (120, 20, background),
            (190, 20, red),
            (250, 20, blue),
        ],
    );
    assert_eq!(renderer.usage().targets, pooled_targets);
    let window_frame = frame_with_info(
        &mut driver,
        &mut bridge,
        root,
        id + 2,
        FrameInfo {
            logical_size: [640., 420.],
            physical_size: [960, 540],
        },
    );
    let prepared = renderer
        .prepare(&window_frame)
        .expect("the default window extent must fit default GPU budgets");
    let window_pixels = renderer.readback(prepared).unwrap();
    assert_eq!(window_pixels.len(), 960 * 540);
    assert!(!renderer.has_pending());
}
