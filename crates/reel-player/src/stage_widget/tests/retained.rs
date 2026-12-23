use super::*;
use reel_core::{
    budget::{BudgetTicket, OwnedBytes},
    identity::{AssetKey, ContentVersion, ResourceVersion},
    image::{Yuv420Image, Yuv420Layout, Yuv420Storage, YuvColor, YuvMatrix, YuvTransfer},
};
use reel_ui::{
    frame::{
        BuildLimits, FrameBuild, FrameInfo, RetainBuild, RetainedScene, SavedRetainedScene,
        StepBudget,
    },
    peniko::{ImageAlphaType, ImageFormat},
    resources::{ColorEncoding, ResourceRegistry, ResourceSnapshot},
    stage::ImageSource,
};

const STEP: StepBudget = StepBudget {
    max_commands: 1,
    max_units: 8192,
    max_bytes: 64 << 10,
};
const LIMITS: BuildLimits = BuildLimits { max_bytes: 8 << 20 };
const ADJUSTMENT: reel_ui::frame::ImageColorAdjustment = reel_ui::frame::ImageColorAdjustment {
    saturation: 0.25,
    gain: [1.2, 0.5, 1.],
    offset: [0.1, 0., -0.1],
};

#[derive(Debug)]
struct Planes {
    planes: [Vec<u8>; 3],
    _ticket: BudgetTicket,
}
impl Yuv420Storage for Planes {
    fn plane(&self, index: usize) -> &[u8] {
        &self.planes[index]
    }
}
fn pool() -> BudgetPool {
    BudgetPool::new(
        BudgetCategory::Snapshot,
        QueueLimits {
            max_requests: 256,
            max_bytes: 32 << 20,
        },
    )
}
fn kind(lease: ResourceLease) -> NodeKind {
    NodeKind::Image {
        sampling: Default::default(),
        source_rect: None,
        source: ImageSource::resource(lease),
        origin: None,
        fit: Default::default(),
        slice: None,
        slice_scale: 1.,
        slice_center: true,
        repeat: [false; 2],
        tile_scale: 1.,
        corner_colors: None,
        corners: None,
        warp: None,
        alpha_layout: Default::default(),
        adjustment: ADJUSTMENT,
    }
}
fn picture(first: ResourceLease, second: ResourceLease, pool: &BudgetPool) -> RetainedScene {
    let mut fixture = Fixture::new(None);
    for (id, lease) in [(fixture.red, first), (fixture.blue, second)] {
        let props = fixture.stage.node(id).unwrap().props.clone();
        fixture.stage.update(id, kind(lease), props).unwrap();
    }
    let recorded = fixture.record();
    fixture.accept(&recorded);
    let recorded = fixture.record();
    fixture.accept(&recorded);
    let resources =
        ResourceSnapshot::capture(fixture.ui.image_resources().iter().cloned().map(Ok), pool)
            .unwrap();
    let mut frame = FrameBuild::new(
        recorded.source,
        resources,
        FrameInfo {
            logical_size: [640., 420.],
            physical_size: [640, 420],
        },
        LIMITS,
        pool,
    )
    .unwrap();
    while !frame.step(STEP).unwrap().complete {}
    let frame = frame.finish().unwrap();
    let mut retain = RetainBuild::new(&frame, None, LIMITS, pool).unwrap();
    while !retain.step(STEP).unwrap().complete {}
    let retained = retain.finish().unwrap();
    let images = retained
        .drawing()
        .commands()
        .iter()
        .filter_map(|command| {
            if let reel_ui::frame::FrameOp::Draw(reel_ui::frame::FrameDraw::Fill {
                brush: reel_ui::peniko::Brush::Image(image),
                ..
            }) = &command.op
            {
                Some(image)
            } else {
                None
            }
        })
        .collect::<Vec<_>>();
    assert_eq!(images.len(), 2);
    assert!(
        images
            .iter()
            .all(|image| image.image.appearance.unwrap().adjustment == ADJUSTMENT)
    );
    retained
}
fn restore_inline(saved: &SavedRetainedScene, pool: &BudgetPool) -> RetainedScene {
    let mut restore = saved.restore_begin(LIMITS, pool).unwrap();
    loop {
        let progress = restore.step(STEP).unwrap();
        assert_eq!(progress.missing_asset, None);
        if progress.build.complete {
            break;
        }
    }
    restore.finish().unwrap()
}
fn version(name: &str, byte: u8) -> ResourceVersion {
    ResourceVersion {
        key: AssetKey(name.into()),
        version: ContentVersion([byte; 32]),
    }
}

#[test]
fn retained_inline_rgba_and_yuv_share_pixels_then_restore_color_and_planes() {
    for (layout, matrix, full_range, transfer) in [
        (
            Yuv420Layout::Planar,
            YuvMatrix::Bt601,
            true,
            YuvTransfer::Srgb,
        ),
        (
            Yuv420Layout::Planar,
            YuvMatrix::Bt709,
            false,
            YuvTransfer::Bt709,
        ),
        (
            Yuv420Layout::Nv12,
            YuvMatrix::Bt601,
            true,
            YuvTransfer::Srgb,
        ),
        (
            Yuv420Layout::Nv12,
            YuvMatrix::Bt709,
            false,
            YuvTransfer::Bt709,
        ),
    ] {
        let storage_pool = pool();
        let frame_pool = pool();
        let (data, strides) = match layout {
            Yuv420Layout::Planar => (
                [
                    vec![16, 32, 48, 64, 80, 96, 112, 128, 235],
                    vec![90, 110, 130, 150],
                    vec![70, 100, 140, 180],
                ],
                [3, 2, 2],
            ),
            Yuv420Layout::Nv12 => (
                [
                    vec![16, 32, 48, 255, 255, 64, 80, 96, 255, 255, 112, 128, 235],
                    vec![90, 70, 110, 100, 255, 255, 130, 140, 150, 180],
                    vec![],
                ],
                [5, 6, 0],
            ),
        };
        let bytes = data.iter().map(|p| p.len() as u64).sum();
        let planes = Arc::new(Planes {
            planes: data,
            _ticket: storage_pool.reserve(bytes).unwrap(),
        });
        let image = Yuv420Image::with_layout(
            [3, 3],
            YuvColor {
                matrix,
                full_range,
                transfer,
            },
            layout,
            strides,
            planes,
        )
        .unwrap();
        // Postcard encoded the old adapter's fields and enum tags in this order.
        let mut legacy_picture = vec![
            3,
            3,
            u8::from(matrix == YuvMatrix::Bt709),
            u8::from(full_range),
            u8::from(transfer == YuvTransfer::Srgb),
            u8::from(layout == Yuv420Layout::Nv12),
        ];
        legacy_picture.extend(strides.map(|stride| u8::try_from(stride).unwrap()));
        legacy_picture.push(u8::try_from(image.plane_count()).unwrap());
        for index in 0..image.plane_count() {
            let plane = image.plane(index);
            legacy_picture.push(u8::try_from(plane.len()).unwrap());
            legacy_picture.extend_from_slice(plane);
        }
        assert_eq!(postcard::to_stdvec(&image).unwrap(), legacy_picture);
        let mut registry = ResourceRegistry::new(2, 64 << 10).unwrap();
        let yuv = registry
            .register_yuv420(version("dynamic-video", 1), image.clone())
            .unwrap();
        let rgba_bytes = [64, 128, 192, 255].repeat(64 * 64);
        let rgba = registry
            .register_image(
                version("dynamic-image", 2),
                OwnedBytes::new(
                    rgba_bytes.clone(),
                    storage_pool.reserve(rgba_bytes.len() as u64).unwrap(),
                )
                .unwrap(),
                [64, 64],
                ImageFormat::Rgba8,
                ImageAlphaType::Alpha,
                ColorEncoding::Linear,
            )
            .unwrap();
        let rgba_lease = registry.acquire(rgba).unwrap();
        let original_rgba = rgba_lease.read_pixels().unwrap();
        let rgba_pointer = original_rgba.bytes().as_ptr();
        drop(original_rgba);
        let scene = picture(
            registry.acquire(yuv).unwrap(),
            rgba_lease.clone(),
            &frame_pool,
        );
        let saved = scene.snapshot(|_| None).unwrap();
        assert_eq!(saved.assets().count(), 0);
        let live = restore_inline(&saved, &frame_pool);
        for lease in live.drawing().resources().leases() {
            match lease.view() {
                reel_ui::resources::ResourceView::Yuv420(retained) => assert!(
                    retained.same_storage(&image),
                    "making a save descriptor copied decoded planes"
                ),
                reel_ui::resources::ResourceView::Image { image } => {
                    assert_eq!(
                        lease.read_pixels().unwrap().bytes().as_ptr(),
                        rgba_pointer,
                        "making a save descriptor copied the dynamic image"
                    );
                    assert_eq!(image.encoding, ColorEncoding::Linear);
                }
                _ => panic!("unexpected picture resource"),
            }
        }
        let bytes = postcard::to_stdvec(&saved).unwrap();
        let decoded: SavedRetainedScene = postcard::from_bytes(&bytes).unwrap();
        let restored = restore_inline(&decoded, &frame_pool);
        assert_eq!(restored.drawing().resources().leases().len(), 2);
        for lease in restored.drawing().resources().leases() {
            match lease.view() {
                reel_ui::resources::ResourceView::Yuv420(restored) => {
                    assert_eq!(restored.size(), [3, 3]);
                    assert_eq!(restored.color(), image.color());
                    assert_eq!(restored.layout(), layout);
                    assert_eq!(restored.plane_count(), image.plane_count());
                    for plane in 0..image.plane_count() {
                        assert_eq!(restored.plane_size(plane), image.plane_size(plane));
                        assert_eq!(restored.row_stride(plane), image.row_stride(plane));
                        assert_eq!(restored.plane(plane), image.plane(plane));
                    }
                }
                reel_ui::resources::ResourceView::Image { image } => {
                    assert_eq!([image.width, image.height], [64, 64]);
                    assert_eq!(image.format, ImageFormat::Rgba8);
                    assert_eq!(image.alpha_type, ImageAlphaType::Alpha);
                    assert_eq!(image.encoding, ColorEncoding::Linear);
                    assert_eq!(lease.read_pixels().unwrap().bytes(), rgba_bytes);
                }
                _ => panic!("unexpected restored resource"),
            }
        }
        drop((
            restored, decoded, live, saved, scene, registry, rgba_lease, image,
        ));
        assert_eq!(
            storage_pool.usage().bytes,
            0,
            "producer pixels outlived their final drawing"
        );
        assert_eq!(
            frame_pool.usage().bytes,
            0,
            "retained drawing or restore budget was not returned"
        );
    }
}

#[test]
fn retained_file_images_save_version_references_and_reject_wrong_rebinding() {
    let assets = crate::assets::tests::memory_assets();
    let load = |path: &str| {
        let id = assets
            .request(path, crate::assets::AssetKind::Image)
            .unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            assets.maintain();
            if let Some(lease) = assets.take_ready(id).unwrap() {
                break lease;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    };
    let first = load("assets/panels.png");
    let second = load("assets/sun.jpg");
    let pool = pool();
    let scene = picture(first.clone(), second.clone(), &pool);
    let saved = scene
        .snapshot(|lease| assets.retained_asset(lease))
        .unwrap();
    assert_eq!(saved.assets().count(), 2);
    for (_, asset) in saved.assets() {
        let version = &asset.version;
        let legacy_version = (&version.key.0, version.version.0);
        assert_eq!(
            postcard::to_stdvec(version).unwrap(),
            postcard::to_stdvec(&legacy_version).unwrap()
        );
    }
    let bytes = postcard::to_stdvec(&saved).unwrap();
    assert!(
        bytes.len() < 8 << 10,
        "ordinary image pixels entered the save: {} bytes",
        bytes.len()
    );
    let saved: SavedRetainedScene = postcard::from_bytes(&bytes).unwrap();
    let mut restore = saved.restore_begin(LIMITS, &pool).unwrap();
    let (slot, asset) = saved.assets().next().unwrap();
    let wrong = if asset.version == *first.version() {
        &second
    } else {
        &first
    };
    assert!(restore.bind_asset(slot, wrong.clone()).is_err());
    for (slot, asset) in saved.assets() {
        let lease = if asset.version == *first.version() {
            &first
        } else {
            &second
        };
        restore.bind_asset(slot, lease.clone()).unwrap();
    }
    while !restore.step(STEP).unwrap().build.complete {}
    let restored = restore.finish().unwrap();
    assert_eq!(restored.drawing().resources().leases().len(), 2);
}

fn capture_frame(
    f: &mut Fixture,
    transitions: Vec<reel_ui::frame::FrameTransition>,
    pool: &BudgetPool,
) -> reel_ui::frame::RenderFrame {
    let recorded = f.record();
    f.accept(&recorded);
    let resources =
        ResourceSnapshot::capture(f.ui.image_resources().iter().cloned().map(Ok), pool).unwrap();
    let mut build = FrameBuild::new(
        recorded.source,
        resources,
        FrameInfo {
            logical_size: [640., 420.],
            physical_size: [640, 420],
        },
        LIMITS,
        pool,
    )
    .unwrap();
    build.set_transitions(transitions).unwrap();
    while !build.step(STEP).unwrap().complete {}
    build.finish().unwrap()
}
fn retain_frame(
    frame: &reel_ui::frame::RenderFrame,
    root: Option<WidgetId>,
    pool: &BudgetPool,
) -> RetainedScene {
    let mut build = RetainBuild::new(frame, root, LIMITS, pool).unwrap();
    while !build.step(STEP).unwrap().complete {}
    build.finish().unwrap()
}
#[test]
fn capture_exclusion_freezes_subtrees_and_survives_retention_and_archive() {
    let pool = pool();
    let mut f = Fixture::new(None);
    let ordinary = capture_frame(&mut f, vec![], &pool);
    f.edit(f.red, |p| p.capture_included = false);
    let excluded = capture_frame(&mut f, vec![], &pool);
    assert_eq!(
        ordinary.commands().len(),
        excluded.commands().len(),
        "normal painting is unchanged"
    );
    assert!(ordinary.drawing().capture_exclusions().is_empty());
    assert_eq!(excluded.drawing().capture_exclusions().len(), 1);
    let red = f.layouts()[&f.red].0;
    let retained = retain_frame(&excluded, Some(red), &pool);
    assert_eq!(retained.drawing().capture_exclusions().len(), 1);
    assert_eq!(
        retained.drawing().capture_exclusions()[0],
        0..retained.drawing().commands().len()
    );
    let saved = retained.snapshot(|_| None).unwrap();
    let decoded: SavedRetainedScene =
        postcard::from_bytes(&postcard::to_stdvec(&saved).unwrap()).unwrap();
    let restored = restore_inline(&decoded, &pool);
    assert_eq!(
        restored.drawing().capture_exclusions(),
        retained.drawing().capture_exclusions()
    );
    f.edit(f.red, |p| p.capture_included = true);
    let current = capture_frame(&mut f, vec![], &pool);
    assert!(current.drawing().capture_exclusions().is_empty());
    assert_eq!(
        excluded.drawing().capture_exclusions().len(),
        1,
        "accepted frames never reread live state"
    );
    drop((
        ordinary, excluded, retained, restored, saved, decoded, current,
    ));
    assert_eq!(pool.usage().bytes, 0);
}
#[test]
fn excluded_parent_covers_descendants_and_empty_transition_target() {
    use reel_ui::frame::FrameTransition;
    let pool = pool();
    let mut f = Fixture::new(None);
    let old_frame = capture_frame(&mut f, vec![], &pool);
    let red = f.layouts()[&f.red].0;
    let previous = retain_frame(&old_frame, Some(red), &pool);
    f.edit(f.root, |p| {
        p.capture_included = false;
        p.opacity = 0.5;
    });
    f.edit(f.red, |p| p.background = None);
    let excluded = capture_frame(
        &mut f,
        vec![FrameTransition {
            root: Some(red),
            previous,
            progress: 0.5,
            mask: None,
        }],
        &pool,
    );
    let transition = &excluded.drawing().transitions()[0];
    assert!(
        transition.commands.is_empty(),
        "empty target still has an old transition side"
    );
    assert!(
        !transition.capture_included,
        "ancestor exclusion includes empty targets"
    );
    assert_eq!(
        excluded.drawing().capture_exclusions().len(),
        1,
        "nested exclusions are merged at recording"
    );
    let scene = retain_frame(&excluded, None, &pool);
    let saved = scene.snapshot(|_| None).unwrap();
    let decoded: SavedRetainedScene =
        postcard::from_bytes(&postcard::to_stdvec(&saved).unwrap()).unwrap();
    let restored = restore_inline(&decoded, &pool);
    assert!(!restored.drawing().transitions()[0].capture_included);
    assert_eq!(
        restored.drawing().capture_exclusions(),
        scene.drawing().capture_exclusions()
    );
}
