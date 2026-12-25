use super::*;
use reel_core::budget::BudgetPool;
use crate::{
    common::{glyph_plan, image_plan, target_plan},
    test_support::{fixture, r01_fixture as f},
};
use reel_core::{
    budget::OwnedBytes,
    identity::{AssetKey, ContentVersion, FrameId, ResourceVersion},
};
use reel_ui::{
    bridge::PresentationBridge,
    core::{Widget, WidgetId},
    frame::{FrameInfo, FrameTransition, RetainBuild},
    imaging::{
        Composite,
        record::{Draw, Geometry, Scene},
    },
    kurbo::{Affine, Point, Rect, Size},
    peniko::{Color, ImageAlphaType, ImageFormat},
    resources::{ColorEncoding, ResourceLease, ResourceRegistry, ResourceSnapshot},
};

fn retained(frame: &RenderFrame) -> RetainedScene {
    let mut build = RetainBuild::new(frame, None).unwrap();
    let mut budget = f::step_budget();
    loop {
        let progress = build.step(budget).unwrap();
        if progress.complete {
            return build.finish().unwrap();
        }
        budget.max_units = budget.max_units.max(progress.minimum_units);
    }
}
fn build(
    bridge: &mut PresentationBridge,
    id: u64,
    target: Option<WidgetId>,
    previous: &RetainedScene,
    resources: ResourceSnapshot,
) -> RenderFrame {
    bridge
        .record(FrameId(id))
        .unwrap()
        .compile(
            resources,
            FrameInfo {
                logical_size: [400., 300.],
                physical_size: [400, 300],
            },
            &[FrameTransition {
                root: target,
                previous: previous.clone(),
                progress: 0.5,
                mask: None,
            }],
        )
        .unwrap()
}
fn plan(frame: &RenderFrame, cache: &Cache<(), u8>) -> Plan {
    Plan::collect(std::iter::once(frame), [400, 300], false, |key| {
        cache.lookup(key, 0, &frame.key())
    })
    .unwrap()
}
fn fill(color: Color) -> Scene {
    let mut scene = Scene::new();
    scene.draw(Draw::Fill {
        transform: Affine::IDENTITY,
        fill_rule: Default::default(),
        brush: color.into(),
        brush_transform: None,
        shape: Geometry::Rect(Rect::new(0., 0., 400., 300.)),
        composite: Composite::default(),
    });
    scene
}
fn old() -> RetainedScene {
    let mut bridge = f::widget_bridge(f::RecordWidget::new(fill(Color::WHITE)), Affine::IDENTITY);
    let frame = f::build(bridge.record(FrameId(1)).unwrap(), f::empty_snapshot());
    retained(&frame)
}

#[test]
fn an_earlier_empty_transition_mask_mapping_invalidates_the_later_backdrop() {
    let previous = old();
    let mut parent = f::RecordWidget::new(fill(Color::WHITE));
    let mut targets = Vec::new();
    for x in [0., 80.] {
        let mut child = f::RecordWidget::new(Scene::new());
        child.clip = false;
        let child = child.prepare();
        targets.push(child.id());
        parent
            .inner
            .add(child, Point::new(x, 0.), Size::new(40., 40.));
    }
    let mut bridge = f::widget_bridge(parent, Affine::IDENTITY);
    let mask = reel_ui::core::PaintImageMask {
        program: reel_ui::stage::MaskProgram::new(
            vec![reel_ui::stage::MaskOp::Constant(0.5f32.to_bits())],
            vec![],
        )
        .unwrap(),
        images: vec![].into(),
        bounds: Rect::new(0., 0., 40., 40.),
        parameters: [0.; 5],
    };
    let build_pair = |bridge: &mut PresentationBridge, id| {
        bridge
            .record(FrameId(id))
            .unwrap()
            .compile(
                f::empty_snapshot(),
                FrameInfo {
                    logical_size: [400., 300.],
                    physical_size: [400, 300],
                },
                &targets
                    .iter()
                    .enumerate()
                    .map(|(index, target)| FrameTransition {
                        root: Some(*target),
                        previous: previous.clone(),
                        progress: 0.5,
                        mask: (index == 0).then(|| mask.clone()),
                    })
                    .collect::<Vec<_>>(),
            )
            .unwrap()
    };

    let all_hot = |frame: &RenderFrame| {
        Plan::collect(std::iter::once(frame), [400, 300], false, |key| {
            Some(Input {
                key: key.clone(),
                bytes: 400 * 300,
                token: key.anchor,
            })
        })
        .unwrap()
    };
    let a = build_pair(&mut bridge, 1);
    assert!(
        a.drawing()
            .transitions()
            .iter()
            .all(|transition| transition.commands.is_empty())
    );
    let a = all_hot(&a);
    bridge.edit_widget(targets[0], |mut widget| {
        widget.ctx.set_transform(Affine::translate((20., 0.)))
    });
    let b = build_pair(&mut bridge, 2);
    let b = all_hot(&b);
    assert_eq!(a.entries[1].key.recordings, b.entries[1].key.recordings);
    assert!(
        a.entries[1].key != b.entries[1].key,
        "equal command prefixes still depend on earlier transition mask-to-window mapping"
    );
}

#[test]
fn unchanged_prefix_hits_while_parent_paint_transform_and_clip_invalidate() {
    let previous = old();
    let child = f::RecordWidget::new(Scene::new()).prepare();
    let target = child.id();
    let mut parent = f::RecordWidget::new(fill(Color::WHITE));
    parent.inner.add(child, Point::ZERO, Size::new(400., 300.));
    let parent = parent.prepare();
    let root = parent.id();
    let mut bridge = f::bridge(fixture::root(parent).0);

    let cache = Cache::default();
    let first = build(&mut bridge, 1, Some(target), &previous, f::empty_snapshot());
    let cold = plan(&first, &cache);
    let key = cold.entries[cold.warm.unwrap()].key.clone();
    let token = cache.start(key.clone(), 0, first.key()).unwrap();
    cache.stage(token, (), 400 * 300 * 4, false);
    cache.complete(token);
    let stable = build(&mut bridge, 2, Some(target), &previous, f::empty_snapshot());
    let hot = plan(&stable, &cache);
    assert!(hot.warm.is_none());
    assert!(hot.has_cached());
    assert!(
        !key.recordings.is_empty(),
        "live prefix geometry uses immutable recording identities"
    );
    bridge.edit_widget(root, |mut widget| {
        widget.ctx.set_transform(Affine::translate((13., 7.)))
    });
    let moved = build(&mut bridge, 3, Some(target), &previous, f::empty_snapshot());
    assert!(plan(&moved, &cache).warm.is_some());
    bridge.edit_widget(root, |mut widget| {
        let mut widget = widget.downcast::<f::RecordWidget>();
        widget.widget.inner.clip = Rect::new(20., 10., 300., 200.);
        widget.ctx.request_layout();
    });
    let clipped = build(&mut bridge, 4, Some(target), &previous, f::empty_snapshot());
    let clipped = plan(&clipped, &cache);
    assert!(clipped.entries[0].key != key);
    drop(first);
    drop(stable);
    drop(moved);
    bridge.edit_widget(root, |mut widget| {
        let mut widget = widget.downcast::<f::RecordWidget>();
        widget.widget.own = fill(Color::from_rgb8(20, 40, 80));
        widget.ctx.request_render();
    });
    let painted = build(&mut bridge, 5, Some(target), &previous, f::empty_snapshot());
    let painted = plan(&painted, &cache);
    assert!(painted.entries[0].key != clipped.entries[0].key);
}

fn image(registry: &mut ResourceRegistry, byte: u8, pool: &BudgetPool) -> ResourceLease {
    let handle = registry
        .register_image(
            ResourceVersion {
                key: AssetKey(format!("retained-{byte}")),
                version: ContentVersion([byte; 32]),
            },
            OwnedBytes::new(vec![byte; 4], &pool, reel_core::budget::Domain::Image).unwrap(),
            [1, 1],
            ImageFormat::Rgba8,
            ImageAlphaType::Alpha,
            ColorEncoding::Srgb,
        )
        .unwrap();
    registry.acquire(handle).unwrap()
}
fn image_widget(image: &ResourceLease) -> f::RecordWidget {
    let mut widget = f::RecordWidget::new(Scene::new());
    widget.clip = false;
    widget.resource_draws.push((
        image.clone(),
        Rect::new(0., 0., 400., 300.),
        Affine::IDENTITY,
        Default::default(),
    ));
    widget
}

#[test]
fn cold_frontier_requests_old_images_and_hot_input_requests_only_new_images() {
    let pool = f::pool();
    let mut registry = ResourceRegistry::new(2).unwrap();
    let old_image = image(&mut registry, 1, &pool);
    let new_image = image(&mut registry, 2, &pool);
    let mut old_bridge = f::widget_bridge(image_widget(&old_image), Affine::IDENTITY);
    let old_frame = f::build(
        old_bridge.record(FrameId(1)).unwrap(),
        ResourceSnapshot::capture([Ok(old_image.clone())].into_iter()).unwrap(),
    );
    let previous = retained(&old_frame);
    let mut bridge = f::widget_bridge(image_widget(&new_image), Affine::IDENTITY);
    let frame = build(
        &mut bridge,
        2,
        None,
        &previous,
        ResourceSnapshot::capture([Ok(new_image.clone())].into_iter()).unwrap(),
    );

    let cache = Cache::default();
    let cold = plan(&frame, &cache);
    let demand = image_plan::collect(std::iter::once(&frame), 4096, false, &cold).unwrap();
    assert_eq!(
        demand
            .images
            .iter()
            .map(|image| image.source.handle())
            .collect::<Vec<_>>(),
        [old_image.handle()]
    );
    let cold_pixels = target_plan::target_pixels(
        &frame,
        None,
        [400, 300],
        false,
        1,
        4096,
        &glyph_plan::Plan::default(),
        &crate::common::offscreen::Plan::default(),
        target_plan::MaskExecution::Inline,
        &cold,
    )
    .unwrap();
    let index = cold.warm.unwrap();
    let token = cache
        .start(cold.entries[index].key.clone(), 0, frame.key())
        .unwrap();
    cache.stage(token, (), 400 * 300 * 4, false);
    cache.complete(token);
    let hot = plan(&frame, &cache);
    let demand = image_plan::collect(std::iter::once(&frame), 4096, false, &hot).unwrap();
    assert_eq!(
        demand
            .images
            .iter()
            .map(|image| image.source.handle())
            .collect::<Vec<_>>(),
        [new_image.handle()]
    );
    let hot_pixels = target_plan::target_pixels(
        &frame,
        None,
        [400, 300],
        false,
        1,
        4096,
        &glyph_plan::Plan::default(),
        &crate::common::offscreen::Plan::default(),
        target_plan::MaskExecution::Inline,
        &hot,
    )
    .unwrap();
    assert_eq!(cold_pixels, 2 * 400 * 300);
    assert_eq!(
        hot_pixels,
        3 * 400 * 300,
        "cached input and both new-side targets remain simultaneously live"
    );
}

#[test]
fn cancelled_pending_tokens_cannot_complete_replacement_outputs() {
    let previous = old();
    let mut bridge = f::widget_bridge(f::RecordWidget::new(Scene::new()), Affine::IDENTITY);
    let a = build(&mut bridge, 1, None, &previous, f::empty_snapshot());
    let b = build(&mut bridge, 2, None, &previous, f::empty_snapshot());

    let plan = plan(&a, &Cache::default());
    let key = plan.entries[0].key.clone();
    let cache = Cache::<Arc<()>, u8>::default();
    let first = cache.start(key.clone(), 0, a.key()).unwrap();
    let flight = Arc::new(());
    cache.stage(first, flight.clone(), 1024, false);
    assert!(matches!(
        cache.start(key.clone(), 0, b.key()),
        Err(GpuError::Busy)
    ));
    cache.cancel(&a.key());
    assert_eq!(Arc::strong_count(&flight), 1);
    let next = Arc::new(());
    let second = cache.start(key.clone(), 0, b.key()).unwrap();
    assert_ne!(first, second);
    cache.stage(second, next.clone(), 1024, false);
    cache.complete(first);
    assert!(cache.pending(&b.key()));
    assert!(cache.lookup(&key, 0, &b.key()).is_none());
    drop(flight);
    assert_eq!(Arc::strong_count(&next), 2);
    cache.complete(second);
    assert!(cache.lookup(&key, 0, &b.key()).is_some());
    cache.clear();
    assert_eq!(Arc::strong_count(&next), 1);
}
