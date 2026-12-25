use super::*;
use crate::test_support::r01_fixture;
use r01_fixture::*;
use reel_core::{
    budget::OwnedBytes,
    identity::{AssetKey, ContentVersion, FrameId, ResourceVersion},
};
use reel_ui::{
    core::PaintImageMask,
    imaging::record::Scene,
    kurbo::{Affine, Rect},
    peniko::{ImageAlphaType, ImageFormat},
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
            ImageFormat::Rgba8,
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
