use super::*;
use crate::test_support::r01_fixture;
use r01_fixture::*;
use reel_core::{
    budget::OwnedBytes,
    identity::{AssetKey, ContentVersion, FrameId, ResourceVersion},
};
use reel_ui::{
    core::{PaintImageMask, Widget},
    imaging::record::Scene,
    kurbo::{Affine, Point, Rect, Size},
    peniko::{ImageAlphaType},
    resources::{ColorEncoding, ResourceRegistry, ResourceSnapshot},
};

fn image(
    registry: &mut ResourceRegistry,
    key: u8,
    pool: &reel_core::budget::BudgetPool,
) -> ResourceLease {
    let handle = registry
        .register_image(
            ResourceVersion {
                key: AssetKey(format!("image-{key}")),
                version: ContentVersion([key; 32]),
            },
            OwnedBytes::new(vec![255; 4], &pool, reel_core::budget::Domain::Image).unwrap(),
            [1, 1],
            ImageAlphaType::Alpha,
            ColorEncoding::Srgb,
        )
        .unwrap();
    registry.acquire(handle).unwrap()
}
fn widget(source: &ResourceLease) -> RecordWidget {
    let mut widget = RecordWidget::new(Scene::new());
    widget.clip = false;
    widget.resource_draws.push((
        source.clone(),
        Rect::new(0., 0., 400., 300.),
        Affine::IDENTITY,
        Default::default(),
    ));
    widget
}

#[test]
fn demand_omits_unused_snapshot_images_and_preserves_each_command_location() {
    let pool = pool();
    let mut registry = ResourceRegistry::new(3).unwrap();
    let drawn = image(&mut registry, 1, &pool);
    let mask = image(&mut registry, 2, &pool);
    let unused = image(&mut registry, 3, &pool);
    let mut widget = widget(&drawn);
    widget.mask = Some(PaintImageMask {
        program: reel_ui::stage::MaskProgram::image("mask".into()),
        images: vec![mask.clone()].into(),
        bounds: Rect::new(0., 0., 400., 300.),
        parameters: [0.5, 0., 0., 0., 0.],
    });
    let mut bridge = widget_bridge(widget, Affine::IDENTITY);
    let frame = build(
        bridge.record(FrameId(1)).unwrap(),
        ResourceSnapshot::capture(
            [drawn.clone(), mask.clone(), unused.clone()]
                .into_iter()
                .map(Ok),
        )
        .unwrap(),
    );
    assert_eq!(frame.resources().leases().len(), 3);
    let plan = collect(std::iter::once(&frame), 4096, false, &Default::default()).unwrap();
    assert_eq!(plan.images.len(), 2);
    assert_eq!(plan.masks.len(), 1);
    for required in &plan.images {
        let command = frame
            .commands()
            .iter()
            .find(|command| match &command.op {
                FrameOp::Draw(FrameDraw::Fill {
                    brush: Brush::Image(brush),
                    ..
                }) => brush.image.resource == required.source.handle(),
                FrameOp::PushGroup(group) => group
                    .image_mask
                    .as_ref()
                    .is_some_and(|mask| mask.images.contains(&required.source.handle())),
                _ => false,
            })
            .unwrap();
        assert_eq!(required.at, command.origin.at);
        assert_ne!(required.source.handle(), unused.handle());
    }
}

#[test]
fn missing_pixel_demand_retains_only_absent_sources() {
    let pool = pool();
    let mut registry = ResourceRegistry::new(2).unwrap();
    let present = image(&mut registry, 1, &pool);
    let missing = image(&mut registry, 2, &pool);
    assert!(missing_pixels([&present, &missing].into_iter()).is_none());
    missing.permit_pixel_reload();
    assert!(missing.discard_uploaded_pixels());
    let Err(GpuError::PixelsNeeded(single)) = required_pixels(&missing) else {
        panic!("an absent upload reader requests its original source");
    };
    assert_eq!(single.resources()[0].handle(), missing.handle());
    let demand = missing_pixels([&present, &missing, &missing].into_iter()).unwrap();
    assert_eq!(demand.resources().len(), 1);
    assert_eq!(demand.resources()[0].handle(), missing.handle());
}

#[test]
fn multi_fragment_image_demand_collects_clean_and_grouped_fragments() {
    let pool = pool();
    let mut registry = ResourceRegistry::new(3).unwrap();
    let img_a = image(&mut registry, 11, &pool);
    let img_b = image(&mut registry, 12, &pool);
    let mask_img = image(&mut registry, 13, &pool);

    let mut root = RecordWidget::new(Scene::new());
    root.clip = false;

    let clean_child = widget(&img_a).prepare();
    let mut grouped_child = widget(&img_b);
    grouped_child.mask = Some(PaintImageMask {
        program: reel_ui::stage::MaskProgram::image("mask".into()),
        images: vec![mask_img.clone()].into(),
        bounds: Rect::new(0., 0., 200., 200.),
        parameters: [0.5, 0., 0., 0., 0.],
    });
    root.inner
        .add(clean_child, Point::ZERO, Size::new(200., 200.));
    root.inner.add(
        grouped_child.prepare(),
        Point::new(200., 0.),
        Size::new(200., 200.),
    );

    let mut bridge = widget_bridge(root, Affine::IDENTITY);
    let snapshot = ResourceSnapshot::capture(
        [img_a.clone(), img_b.clone(), mask_img.clone()]
            .into_iter()
            .map(Ok),
    )
    .unwrap();
    let frame = build(bridge.record(FrameId(1)).unwrap(), snapshot);
    assert!(
        frame
            .drawing()
            .fragments()
            .iter()
            .any(|f| !f.has_groups_or_masks && !f.image_handles.is_empty()),
        "expected a clean fragment with image handles for fast-path coverage"
    );
    assert!(
        frame
            .drawing()
            .fragments()
            .iter()
            .any(|f| f.has_groups_or_masks),
        "expected a grouped fragment for fallback coverage"
    );

    let plan = collect(std::iter::once(&frame), 4096, false, &Default::default()).unwrap();
    assert_eq!(plan.images.len(), 3);
    assert_eq!(plan.masks.len(), 1);
    let handles: HashSet<_> = plan.images.iter().map(|r| r.source.handle()).collect();
    assert!(handles.contains(&img_a.handle()));
    assert!(handles.contains(&img_b.handle()));
    assert!(handles.contains(&mask_img.handle()));
}
