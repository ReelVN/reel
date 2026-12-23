//! A historical output must survive current-ink culling without retaining input.
#[allow(dead_code, reason = "shared R01 recording fixture")]
#[path = "support/fixture.rs"]
mod fixture;
#[allow(dead_code, reason = "shared R01 recording fixture")]
#[path = "support/r01_fixture.rs"]
mod r01_fixture;

use r01_fixture::*;
use reel_core::identity::FrameId;
use reel_ui::{
    core::{NewWidget, Widget},
    frame::{FrameDraw, FrameFeedback, FrameOp, InkBounds},
    imaging::record::Scene,
    kurbo::{Affine, Point, Rect, Size},
    peniko::Brush,
};
use std::sync::Arc;

#[test]
fn feedback_with_empty_current_ink_keeps_ancestor_bounds_conservative() {
    let lifetime = Arc::new(());
    let mut child = RecordWidget::new(Scene::new());
    child.feedback = Some(FrameFeedback {
        lifetime: Arc::downgrade(&lifetime),
        generation: 1,
        tick: 2,
        alpha: 0.75,
        bounds: Rect::new(0., 0., 70., 60.),
    });
    let mut parent = RecordWidget::new(Scene::new());
    parent.opacity = 0.5;
    parent.inner.add(
        NewWidget::new(child),
        Point::new(25., 30.),
        Size::new(70., 60.),
    );
    let mut bridge = widget_bridge(parent, Affine::IDENTITY);
    let pool = pool();
    let frame = build(
        bridge.record(FrameId(1)).unwrap(),
        empty_snapshot(&pool),
        &pool,
    );
    let groups = frame
        .commands()
        .iter()
        .filter_map(|command| match &command.op {
            FrameOp::PushGroup(group) => Some(group),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(groups.len(), 2);
    assert!(
        groups
            .iter()
            .all(|group| matches!(group.ink_bounds, InkBounds::Unbounded))
    );
    let feedback = groups
        .iter()
        .find_map(|group| group.feedback.as_ref())
        .unwrap();
    assert_eq!(feedback.tick, 2);
    assert!(feedback.is_live());
    assert_eq!(Arc::strong_count(&lifetime), 1);
}

#[test]
fn feedback_preserves_unclipped_overflow_in_the_current_subtree() {
    use reel_core::identity::{AssetKey, ContentVersion};
    use reel_ui::{
        resources::{ColorEncoding, ResourceData, ResourceRegistry, ResourceVersion},
        widgets::Image,
    };

    let lifetime = Arc::new(());
    let pool = pool();
    let mut registry = ResourceRegistry::new(1, 65536).unwrap();
    let image = registry
        .register(
            ResourceVersion {
                key: AssetKey("feedback/image".into()),
                version: ContentVersion([1; 32]),
            },
            ResourceData::Image {
                image: fixture::image_data([255, 0, 0, 255]),
                encoding: ColorEncoding::Srgb,
            },
            pool.reserve(4).unwrap(),
        )
        .unwrap();
    let mut feedback = RecordWidget::new(Scene::new());
    feedback.clip = false;
    feedback.feedback = Some(FrameFeedback {
        lifetime: Arc::downgrade(&lifetime),
        generation: 1,
        tick: 1,
        alpha: 0.5,
        bounds: Rect::new(0., 0., 70., 60.),
    });
    feedback.inner.add(
        Image::from_resource(registry.acquire(image).unwrap()).prepare(),
        Point::new(120., 20.),
        Size::new(30., 30.),
    );
    let mut parent = RecordWidget::new(Scene::new());
    parent
        .inner
        .add(feedback.prepare(), Point::ORIGIN, Size::new(70., 60.));
    let mut bridge = widget_bridge(parent, Affine::IDENTITY);
    let frame = build(
        bridge.record(FrameId(1)).unwrap(),
        registry.freeze(&[image], &pool).unwrap(),
        &pool,
    );
    assert!(frame.commands().iter().any(|command| matches!(
        command.op,
        FrameOp::Draw(FrameDraw::Fill {
            brush: Brush::Image(_),
            ..
        })
    )));
}

#[test]
fn retaining_one_subtree_pins_only_its_completed_feedback_sample() {
    use reel_core::budget::{BudgetCategory, BudgetPool, QueueLimits};
    use reel_ui::frame::{BuildErrorKind, RetainBuild, StepBudget};
    let lifetime = Arc::new(());
    let mut parent = RecordWidget::new(Scene::new());
    for x in [0.0, 100.0] {
        let mut child = RecordWidget::new(Scene::new());
        child.feedback = Some(FrameFeedback {
            lifetime: Arc::downgrade(&lifetime),
            generation: 1,
            tick: 1,
            alpha: 0.5,
            bounds: Rect::new(0., 0., 70., 60.),
        });
        parent.inner.add(
            NewWidget::new(child),
            Point::new(x, 0.),
            Size::new(70., 60.),
        );
    }
    let mut bridge = widget_bridge(parent, Affine::IDENTITY);
    let pool = pool();
    let frame = build(
        bridge.record(FrameId(1)).unwrap(),
        empty_snapshot(&pool),
        &pool,
    );
    let owners = frame
        .commands()
        .iter()
        .filter_map(|command| match &command.op {
            FrameOp::PushGroup(group) if group.feedback.is_some() => Some(group.owner),
            _ => None,
        })
        .collect::<Vec<_>>();
    let first = frame
        .drawing()
        .feedback_snapshot(owners[0])
        .unwrap()
        .clone();
    let second = frame
        .drawing()
        .feedback_snapshot(owners[1])
        .unwrap()
        .clone();
    // Force a growth failure while the group pins its feedback. The failed
    // handle must not keep the old drawing alive or allow the copy to resume.
    let initial = pool.usage().bytes;
    let mut failed = RetainBuild::new(&frame, Some(owners[0]), limits(), &pool).unwrap();
    assert!(first.is_retained());
    let occupied = pool.reserve(pool.available_bytes()).unwrap();
    let error = failed
        .step(StepBudget {
            max_commands: u32::MAX,
            max_units: u64::MAX,
            max_bytes: u64::MAX,
        })
        .unwrap_err();
    assert_eq!(error.kind, BuildErrorKind::Bytes);
    assert!(!first.is_retained());
    drop(occupied);
    assert_eq!(pool.usage().bytes, initial);
    assert_eq!(failed.step(step_budget()), Err(error));

    let storage = BudgetPool::new(
        BudgetCategory::CpuOutput,
        QueueLimits {
            max_requests: 2,
            max_bytes: 64 << 10,
        },
    );
    let mut retained = RetainBuild::new(&frame, Some(owners[0]), limits(), &storage).unwrap();
    assert!(first.is_retained());
    assert!(!second.is_retained());
    while !retained.step(step_budget()).unwrap().complete {}
    let drawing = retained.finish().unwrap();
    assert_eq!(storage.usage().bytes, drawing.accounted_bytes());
    assert!(storage.usage().peak_bytes > drawing.accounted_bytes());
    assert!(Arc::ptr_eq(
        drawing.drawing().feedback_snapshot(owners[0]).unwrap(),
        &first
    ));
    drop(drawing);
    assert_eq!(storage.usage().tickets, 0);
    assert!(!first.is_retained());
}
