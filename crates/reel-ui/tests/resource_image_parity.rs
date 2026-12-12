//! Compare recorded image sampling for inline and resource-owned pixels.
#[allow(dead_code)]
#[path = "support/fixture.rs"]
mod fixture;
#[allow(dead_code)]
#[path = "support/r01_fixture.rs"]
mod r01_fixture;
use r01_fixture::*;
use reel_core::identity::{AssetKey, ContentVersion, FrameId};
use reel_ui::{
    core::*,
    frame::*,
    imaging::record::{Geometry, Scene},
    kurbo::{Affine, Point, Rect, Size},
    peniko::{Blob, Brush},
    resources::*,
};
use std::sync::Arc;
fn version(n: u8) -> ResourceVersion {
    ResourceVersion {
        key: AssetKey(format!("resource/{n}")),
        version: ContentVersion([n; 32]),
    }
}
#[test]
fn image_resource_and_inline_image_emit_equivalent_sampling_geometry() {
    use reel_ui::{
        peniko::{ImageAlphaType, ImageData, ImageFormat},
        properties::ObjectFit,
        widgets::Image,
    };
    let pool = pool();
    let image = ImageData {
        data: Blob::new(Arc::new(vec![100; 64 * 32 * 4])),
        format: ImageFormat::Rgba8,
        alpha_type: ImageAlphaType::Alpha,
        width: 64,
        height: 32,
    };
    let mut registry = ResourceRegistry::new(1, 65536).unwrap();
    let handle = registry
        .register(
            version(92),
            ResourceData::Image {
                image: image.clone(),
                encoding: ColorEncoding::Srgb,
            },
            pool.reserve((64 * 32 * 4) as u64).unwrap(),
        )
        .unwrap();
    let crop = Some(Rect::new(4., 3., 44., 25.));
    let grid = ImageWarp {
        columns: 1,
        rows: 2,
        weight: -0.5,
        offsets: WarpOffsets::new(
            vec![
                [0., 0.],
                [0., 0.],
                [0.25, 0.],
                [0.25, 0.],
                [0., 0.],
                [0., 0.],
            ],
            pool.reserve(WarpOffsets::bytes(6)).unwrap(),
        ),
    };
    for (source, slice, repeat, warp) in [
        (None, None, [false, false], None),
        (crop, None, [false, false], None),
        (crop, None, [false, false], Some(grid)),
        (
            None,
            Some(reel_ui::kurbo::Insets::uniform(4.)),
            [false, false],
            None,
        ),
        (None, None, [true, true], None),
    ] {
        for fit in [ObjectFit::Contain, ObjectFit::Cover, ObjectFit::Stretch] {
            let mut frames = Vec::new();
            for widget_image in [
                Image::new(image.clone()),
                Image::from_resource(registry.acquire(handle).unwrap()),
            ] {
                let mut widget = RecordWidget::new(Scene::new());
                widget.clip = false;
                widget.inner.add(
                    widget_image
                        .with_sampling(reel_ui::peniko::ImageQuality::Low)
                        .with_source_rect(source)
                        .with_warp(warp.clone())
                        .with_slice(slice, 1., true)
                        .with_pattern(repeat, 1., None)
                        .prepare()
                        .with_props(PropertySet::new().with(fit))
                        .with_transform(Affine::rotate(0.2)),
                    Point::new(20., 30.),
                    Size::new(100., 100.),
                );
                let mut bridge = widget_bridge(widget, Affine::IDENTITY);
                let frame = build(
                    bridge.record(FrameId(1)).unwrap(),
                    registry.freeze(&[handle], &pool).unwrap(),
                    &pool,
                );
                let draws: Vec<_> = frame
                    .commands()
                    .iter()
                    .filter_map(|command| match &command.op {
                        FrameOp::Draw(FrameDraw::Fill {
                            transform,
                            shape: Geometry::Rect(rect),
                            brush: Brush::Image(brush),
                            brush_transform,
                            ..
                        }) => Some((
                            *transform,
                            *rect,
                            *brush_transform,
                            brush.sampler,
                            brush.image,
                        )),
                        FrameOp::Draw(FrameDraw::Mesh(mesh)) => {
                            let expected = warp.as_ref().unwrap();
                            assert_eq!(mesh.warp, *expected);
                            assert_eq!(mesh.warp.offsets.as_ptr(), expected.offsets.as_ptr());
                            assert_eq!(mesh.brush_transform, Affine::translate((4., 3.)));
                            assert_eq!(mesh.brush.image.source_rect, crop);
                            if fit == ObjectFit::Stretch {
                                assert_eq!(mesh.vertices().nth(2), Some(([0., 11.], [-5., 11.])));
                                let InkBounds::Rect(ink) = mesh.ink_bounds() else {
                                    panic!("expected finite grid ink");
                                };
                                assert!(ink.y0.abs() < 1e-5);
                                assert_eq!((ink.x0, ink.x1, ink.y1), (-5., 40., 22.));
                            }
                            Some((
                                mesh.transform,
                                mesh.bounds,
                                Some(mesh.brush_transform),
                                mesh.brush.sampler,
                                mesh.brush.image,
                            ))
                        }
                        _ => None,
                    })
                    .collect();
                frames.push(draws);
                if warp.is_some() {
                    assert!(
                        frame
                            .commands()
                            .iter()
                            .any(|c| matches!(c.op, FrameOp::Draw(FrameDraw::Mesh(_))))
                    );
                    assert!(
                        frame
                            .commands()
                            .iter()
                            .any(|c| matches!(c.op, FrameOp::PushClip(_)))
                    );
                }
            }
            assert!(!frames[0].is_empty());
            assert_eq!(
                frames[0], frames[1],
                "source={source:?} slice={slice:?} repeat={repeat:?} fit={fit:?}"
            );
        }
    }
}
