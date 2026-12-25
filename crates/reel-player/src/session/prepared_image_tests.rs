use super::*;
use crate::assets::AssetOptions;
use reel_core::prepared_image::{PreparedImage, TileEncoding};
use reel_ui::{
    properties::ObjectFit,
    stage::{NodeKind, NodeProps, Stage},
};
use std::{
    fs,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

#[cfg(feature = "gpu-tests")]
#[path = "prepared_image_gpu_tests.rs"]
mod gpu_tests;

pub(super) fn fixture() -> (
    tempfile::TempDir,
    Game,
    PresentationBridge,
    WidgetId,
    Stage,
    reel_ui::stage::NodeId,
    mpsc::Receiver<()>,
) {
    fixture_with_encoding(TileEncoding::Png)
}
fn fixture_with_encoding(
    encoding: TileEncoding,
) -> (
    tempfile::TempDir,
    Game,
    PresentationBridge,
    WidgetId,
    Stage,
    reel_ui::stage::NodeId,
    mpsc::Receiver<()>,
) {
    let temporary = tempfile::tempdir().unwrap();
    let directory = temporary.path();
    let source = if encoding == TileEncoding::ReelTexture {
        "long.png"
    } else {
        "long.reel-image"
    };
    let manifest = PreparedImage::new(40001, 33, 128, encoding).unwrap();
    fs::write(directory.join(source), manifest.encode()).unwrap();
    for level in 0..manifest.levels() {
        fs::create_dir_all(directory.join(format!("{source}.tiles/{level}"))).unwrap();
        let [width, height] = manifest.dimensions(level);
        for y in 0..height.div_ceil(manifest.tile_edge) {
            for x in 0..width.div_ceil(manifest.tile_edge) {
                let [w, h] = manifest.tile_dimensions(level, x, y).unwrap();
                let path = directory.join(manifest.tile_source(source, level, x, y));
                if encoding == TileEncoding::ReelTexture {
                    use reel_core::texture::*;
                    let descriptor = TextureDescriptor {
                        storage_layout: reel_core::texture::TextureStorageLayout::Linear,
                        mip_count: 1,
                        format: if x % 2 == 0 {
                            TextureFormat::Bc1Rgb
                        } else {
                            TextureFormat::Bc3Rgba
                        },
                        source_encoding: ColorEncoding::Srgb,
                        layout: TextureLayout {
                            logical_size: [w, h],
                            content_size: [w, h],
                            storage_size: [w.div_ceil(4) * 4, h.div_ceil(4) * 4],
                        },
                    };
                    let header =
                        TextureHeader::new(descriptor, descriptor.byte_len().unwrap()).unwrap();
                    let mut bytes = header.encode().to_vec();
                    bytes.resize(bytes.len() + descriptor.byte_len().unwrap() as usize, 0);
                    fs::write(path, bytes).unwrap();
                } else {
                    image::RgbaImage::from_fn(w, h, |tx, ty| {
                        image::Rgba([((x * 128 + tx) % 251) as u8, ty as u8, level as u8, 255])
                    })
                    .save(path)
                    .unwrap();
                }
            }
        }
    }
    let mut stage = Stage::default();
    let image = stage
        .create(
            NodeKind::Image {
                sampling: Default::default(),
                source: source.into(),
                fit: ObjectFit::Contain,
                slice: None,
                slice_scale: 1.,
                repeat: [false; 2],
                tile_scale: 1.,
                corner_colors: None,
                corners: None,
                warp: None,
                alpha_layout: Default::default(),
                adjustment: Default::default(),
                slice_center: true,
                source_rect: None,
                origin: Some("long.aside:4:17".into()),
            },
            NodeProps::default(),
            vec![],
        )
        .unwrap();
    let root = stage
        .create(
            NodeKind::Stack,
            NodeProps {
                width: Some(640.),
                height: Some(420.),
                clip: true,
                ..Default::default()
            },
            vec![image],
        )
        .unwrap();
    stage.replace(root).unwrap();
    let mut ui = Game::empty(
        super::tests::session(),
        crate::assets::Assets::directory(
            AssetOptions {
                resident_bytes: 230_000,
                metadata_bytes: 32 << 20,
                decode_bytes: 2 << 20,
                input_bytes: 1 << 20,
            },
            reel_package::resource_target::ResourceTarget::default()
                .directory(directory.to_owned()),
        ),
    )
    .unwrap();
    let (send, wake) = mpsc::channel();
    ui.set_resource_waker(Arc::new(move || {
        let _ = send.send(());
    }));
    ui.set_stage(&stage);
    let (bridge, widget) = super::tests::mount(&ui);
    (temporary, ui, bridge, widget, stage, image, wake)
}

#[test]
fn bc_tiles_load_as_blocks_and_bind_each_visible_draw() {
    use reel_core::{budget::BudgetPool, identity::FrameId};
    use reel_ui::{
        frame::{FrameDraw, FrameInfo, FrameOp},
        peniko::Brush,
        resources::ResourceSnapshot,
    };
    let (_directory, mut ui, mut bridge, widget, _, _, wake) =
        fixture_with_encoding(TileEncoding::ReelTexture);
    settle(&mut ui, &mut bridge, widget, &wake);
    assert!(ui.images.loaded.len() >= 2);
    let mut image = None;
    StageWidget::visit_images(
        bridge.root(),
        Game::stage_widget(&bridge, widget).unwrap(),
        |_, measured| {
            image.get_or_insert(measured);
        },
    );
    let image = image.unwrap();
    let geometry = bridge.layout_geometry();
    let record = geometry.get(image.widget).unwrap();
    let manifest = ui.images.manifests[image.source];
    let mut tiles = Default::default();
    let ordinary = ui
        .images
        .visible_tiles(manifest, &image, &geometry, &mut tiles);
    let mut effect_source = image;
    effect_source.effect_domain = Some((
        geometry[record.parent.unwrap()].id,
        record
            .window_transform
            .transform_rect_bbox(record.size.to_rect()),
    ));
    let complete = ui
        .images
        .visible_tiles(manifest, &effect_source, &geometry, &mut tiles);
    assert!(ordinary.tiles.len() < complete.tiles.len());
    assert_eq!(
        complete.tiles.len(),
        manifest.width.div_ceil(manifest.tile_edge) as usize,
        "an effect can sample source tiles beyond its parent's visible clip"
    );
    assert!(ui.images.loaded.values().all(|lease|matches!(lease.view(),reel_ui::resources::ResourceView::Texture{descriptor,..} if descriptor.format.is_compressed())));
    assert!(
        ui.images.pool.usage().bytes < 30_000,
        "only native BC blocks of visible tiles and neighbors are resident"
    );
    let storage = ui.images.pool.clone();
    let pool = BudgetPool::new(8 << 20);
    let source = bridge.record(FrameId(1)).unwrap();
    let recorded: Vec<_> = source
        .plan()
        .layers
        .iter()
        .flat_map(|layer| layer.command_owners())
        .filter_map(|range| range.image_resource)
        .map(|b| b.resource)
        .collect();
    assert!(recorded.len() >= 2);
    let snapshot = ResourceSnapshot::capture(ui.image_resources().iter().cloned().map(Ok)).unwrap();
    let frame = source
        .compile(
            snapshot,
            FrameInfo {
                logical_size: [640., 420.],
                physical_size: [640, 420],
            },
            &[],
        )
        .unwrap();
    let handles: Vec<_> = frame
        .commands()
        .iter()
        .filter_map(|c| match &c.op {
            FrameOp::Draw(FrameDraw::Fill {
                brush: Brush::Image(image),
                ..
            }) => Some(image.image.resource),
            _ => None,
        })
        .collect();
    assert_eq!(handles, recorded);
    assert!(handles.iter().all(|handle| {
        frame
            .resources()
            .leases()
            .iter()
            .any(|lease| lease.handle() == *handle)
    }));
    drop(ui);
    drop(bridge);
    assert!(storage.usage().bytes > 0);
    drop(frame);
    assert_eq!(storage.usage().bytes, 0);
    assert_eq!(pool.usage().bytes, 0);
}
fn settle(
    ui: &mut Game,
    bridge: &mut PresentationBridge,
    widget: WidgetId,
    wake: &mpsc::Receiver<()>,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        ui.sync_view(bridge, widget).unwrap();
        if !ui.images_pending() && !ui.images.assets.needs_poll() {
            return;
        }
        assert!(Instant::now() < deadline, "tile readiness deadline");
        let _ = wake.recv_timeout(Duration::from_millis(10));
    }
}

fn pan(ui: &mut Game, stage: &mut Stage, image: reel_ui::stage::NodeId, x: f64, scale: f64) {
    let old = stage.node(image).unwrap();
    let mut props = old.props.clone();
    props.x = x;
    props.scale_x = scale;
    props.scale_y = scale;
    stage.update(image, old.kind.clone(), props).unwrap();
    ui.set_stage(stage);
}

#[test]
fn huge_image_cold_warm_pan_zoom_and_retirement_use_visible_residency() {
    let (_directory, mut ui, mut bridge, widget, mut stage, image, wake) = fixture();
    settle(&mut ui, &mut bridge, widget, &wake);
    assert!(ui.images.loaded.len() <= 8);
    assert!(!ui.image_resources().is_empty());
    {
        let resources = ui.stage.as_ref().unwrap().resources.clone();
        for index in 0..100 {
            let node = stage.node(image).unwrap();
            let mut props = node.props.clone();
            props.opacity = f64::from(index) / 99.;
            props.color = [index as u8, 128, 255, 255];
            let mut kind = node.kind.clone();
            let NodeKind::Image { sampling, .. } = &mut kind else {
                unreachable!()
            };
            *sampling = if index % 2 == 0 {
                reel_ui::peniko::ImageQuality::Low
            } else {
                reel_ui::peniko::ImageQuality::Medium
            };
            stage.update(image, kind, props).unwrap();
            ui.set_stage(&stage);
            ui.sync_view(&mut bridge, widget).unwrap();
            assert!(!ui.images_pending());
            assert!(Arc::ptr_eq(
                &ui.stage.as_ref().unwrap().resources,
                &resources
            ));
        }
        ui.clear_presented().unwrap();
        settle(&mut ui, &mut bridge, widget, &wake);
        assert!(Arc::ptr_eq(
            &ui.stage.as_ref().unwrap().resources,
            &resources
        ));
        eprintln!(
            "paint_updates=100 additional_stage_requests=0 additional_tile_requests=0 shared_leases=true"
        );
    }
    let first = ui.image_resources()[0].clone();
    let bytes = ui.images.pool.usage().bytes;
    assert!(
        bytes < 150_000,
        "entire 40001x33 source is over 5 MB: {bytes}"
    );
    {
        use reel_core::{identity::FrameId};
        use reel_ui::{
            frame::{FrameInfo},
            resources::ResourceSnapshot,
        };
        let source = bridge.record(FrameId(1)).unwrap();
        let resources =
            ResourceSnapshot::capture(ui.image_resources().iter().cloned().map(Ok)).unwrap();
        let frame = source
            .compile(
                resources,
                FrameInfo {
                    logical_size: [640., 420.],
                    physical_size: [640, 420],
                },
                &[],
            )
            .unwrap();
        let clips = frame
            .commands()
            .iter()
            .filter(|command| matches!(command.op, reel_ui::frame::FrameOp::PushClip(_)))
            .count();
        assert_eq!(clips, 3, "session, stage and image clips, never per tile");
        assert_eq!(
            frame.resources().leases().len(),
            ui.image_resources().len(),
            "every painted tile has a frozen existing resource lease"
        );
    }
    super::tests::accept(&mut ui, &mut bridge, widget, 2);
    pan(&mut ui, &mut stage, image, -32., 1.);
    settle(&mut ui, &mut bridge, widget, &wake);
    pan(&mut ui, &mut stage, image, -20_000., 1.);
    ui.sync_view(&mut bridge, widget).unwrap();
    assert!(ui.images_pending());
    assert!(
        bridge.accepted_key().is_some(),
        "metadata layout preserves accepted input view"
    );
    // Supersede cold demand before its tile completes.
    pan(&mut ui, &mut stage, image, -30_000., 1.);
    settle(&mut ui, &mut bridge, widget, &wake);
    assert!(
        ui.images
            .loaded
            .keys()
            .all(|key| !key.contains("/0/0-") && !key.contains("/0/156-"))
    );
    assert!(
        !first.is_retired(),
        "the retained tile remains shared after this view releases it"
    );
    pan(&mut ui, &mut stage, image, -10_000., 0.25);
    settle(&mut ui, &mut bridge, widget, &wake);
    assert!(
        ui.images.loaded.keys().all(|key| key.contains(".tiles/2/")),
        "zoom selects pyramid level"
    );
    let peak = ui.images.pool.usage().peak_bytes;
    assert!(
        peak <= 230_000,
        "accepted + candidate + prefetch remain bounded: {peak}"
    );
    drop(first);
    ui.close_resources();
    bridge.edit_widget(widget, |mut widget| {
        let mut widget = widget.downcast::<SessionWidget>();
        SessionWidget::sync(&mut widget, &ui);
    });
    drop(bridge);
    assert_eq!(ui.images.pool.usage().bytes, 0);
}

#[test]
fn missing_visible_tile_keeps_constructor_source_diagnostic() {
    let (directory, mut ui, mut bridge, widget, _, _, wake) = fixture();
    fs::remove_file(directory.path().join("long.reel-image.tiles/0/0-0.png")).unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        match ui.sync_view(&mut bridge, widget) {
            Err(error) => {
                let error = error.to_string();
                assert!(error.contains("long.aside:4:17"), "{error}");
                assert!(error.contains("0-0.png"), "{error}");
                break;
            }
            Ok(()) => {
                assert!(Instant::now() < deadline);
                let _ = wake.recv_timeout(Duration::from_millis(10));
            }
        }
    }
    assert!(bridge.accepted_key().is_none());
}
