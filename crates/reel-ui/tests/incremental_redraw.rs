//! Regression tests for incremental UI subtree paint caching, geometry snapshot
//! reuse, viewport memoization, and compiled fragment caching.
#[allow(dead_code, reason = "shared U02 fixtures")]
#[path = "support/fixture.rs"]
mod fixture;
#[allow(dead_code, reason = "shared R01 fixtures")]
#[path = "support/r01_fixture.rs"]
mod r01_fixture;

use r01_fixture::*;
use reel_core::identity::FrameId;
use reel_ui::{
    core::{
        AccessCtx, AccessEvent, ChildrenIds, LayoutCtx, MeasureCtx, NewWidget, PaintCtx,
        PointerEvent, PropertiesMut, PropertiesRef, RegisterCtx, TextEvent, Update, UpdateCtx,
        Widget, WidgetId, WindowEvent,
    },
    dpi::PhysicalSize,
    frame::{FrameDraw, FrameOp},
    imaging::{
        Composite, Painter,
        record::{Draw, Geometry, Scene},
    },
    kurbo::{Affine, Axis, Point, Rect, Size},
    layout::Length,
    peniko::{Color, Fill},
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

struct ViewportCountingWidget {
    color: Color,
    viewport_calls: Arc<AtomicUsize>,
    paint_calls: Arc<AtomicUsize>,
}

impl ViewportCountingWidget {
    fn new(
        color: Color,
        viewport_calls: Arc<AtomicUsize>,
        paint_calls: Arc<AtomicUsize>,
    ) -> Self {
        Self {
            color,
            viewport_calls,
            paint_calls,
        }
    }
}

impl Widget for ViewportCountingWidget {
    type Action = ();

    fn on_pointer_event(
        &mut self,
        _: &mut reel_ui::core::EventCtx<'_>,
        _: &mut PropertiesMut<'_>,
        _: &PointerEvent,
    ) {
    }
    fn on_text_event(
        &mut self,
        _: &mut reel_ui::core::EventCtx<'_>,
        _: &mut PropertiesMut<'_>,
        _: &TextEvent,
    ) {
    }
    fn on_access_event(
        &mut self,
        _: &mut reel_ui::core::EventCtx<'_>,
        _: &mut PropertiesMut<'_>,
        _: &AccessEvent,
    ) {
    }
    fn register_children(&mut self, _: &mut RegisterCtx<'_>) {}
    fn update(&mut self, _: &mut UpdateCtx<'_>, _: &mut PropertiesMut<'_>, _: &Update) {}
    fn measure(
        &mut self,
        _: &mut MeasureCtx<'_>,
        _: &PropertiesRef<'_>,
        _: Axis,
        _: reel_ui::layout::LenReq,
        _: Option<Length>,
    ) -> Length {
        Length::px(20.)
    }
    fn layout(
        &mut self,
        _: &mut LayoutCtx<'_>,
        _: &PropertiesRef<'_>,
        _: Size,
    ) {
    }
    fn set_paint_viewport(&mut self, _: Rect, _: Affine) -> bool {
        self.viewport_calls.fetch_add(1, Ordering::Relaxed);
        false
    }
    fn paint(
        &mut self,
        ctx: &mut PaintCtx<'_>,
        _: &PropertiesRef<'_>,
        painter: &mut Painter<'_>,
    ) {
        self.paint_calls.fetch_add(1, Ordering::Relaxed);
        let rect = ctx.content_box();
        painter
            .fill(Geometry::Rect(rect), self.color)
            .fill_rule(Fill::NonZero)
            .draw();
    }
    fn accessibility_role(&self) -> reel_ui::accesskit::Role {
        reel_ui::accesskit::Role::GenericContainer
    }
    fn accessibility(
        &mut self,
        _: &mut AccessCtx<'_>,
        _: &PropertiesRef<'_>,
        _: &mut reel_ui::accesskit::Node,
    ) {
    }
    fn children_ids(&self) -> ChildrenIds {
        ChildrenIds::new()
    }
}

#[test]
fn single_dirty_widget_skips_clean_subtrees_and_reuses_geometry_and_fragments() {
    let static_viewport_calls = Arc::new(AtomicUsize::new(0));
    let static_paint_calls = Arc::new(AtomicUsize::new(0));
    let dirty_viewport_calls = Arc::new(AtomicUsize::new(0));
    let dirty_paint_calls = Arc::new(AtomicUsize::new(0));

    let mut root = RecordWidget::new(Scene::new());
    root.clip = false;

    // Group 100 static widgets into 10 container subtrees so clean subtrees hit CachedSubtree.
    for group in 0..10 {
        let mut container = RecordWidget::new(Scene::new());
        container.clip = false;
        for i in 0..10 {
            let child = NewWidget::new(ViewportCountingWidget::new(
                Color::from_rgb8((group * 20) as u8, (i * 20) as u8, 128),
                static_viewport_calls.clone(),
                static_paint_calls.clone(),
            ));
            container.inner.add(
                child,
                Point::new((i * 20) as f64, 0.),
                Size::new(18., 18.),
            );
        }
        root.inner.add(
            container.prepare(),
            Point::new(0., (group * 20) as f64),
            Size::new(200., 20.),
        );
    }

    let dirty_child = NewWidget::new(ViewportCountingWidget::new(
        Color::WHITE,
        dirty_viewport_calls.clone(),
        dirty_paint_calls.clone(),
    ));
    let dirty_id: WidgetId = dirty_child.id();
    root.inner.add(
        dirty_child,
        Point::new(220., 0.),
        Size::new(40., 20.),
    );

    let mut bridge = widget_bridge(root, Affine::IDENTITY);

    // First frame paints all 101 widgets once and populates caches.
    let frame1 = build(bridge.record(FrameId(1)).unwrap(), empty_snapshot());
    assert_eq!(static_paint_calls.load(Ordering::Relaxed), 100);
    assert_eq!(static_viewport_calls.load(Ordering::Relaxed), 100);
    assert_eq!(dirty_paint_calls.load(Ordering::Relaxed), 1);
    assert!(!frame1.drawing().fragments().is_empty());

    // Repaint only the single dirty widget with no geometry change.
    bridge.edit_widget(dirty_id, |mut widget| {
        widget.downcast::<ViewportCountingWidget>().widget.color = Color::from_rgb8(255, 0, 0);
        widget.ctx.request_paint_only();
    });
    let frame2 = build(bridge.record(FrameId(2)).unwrap(), empty_snapshot());

    // Clean static subtrees must not re-run paint OR set_paint_viewport.
    assert_eq!(static_paint_calls.load(Ordering::Relaxed), 100);
    assert_eq!(static_viewport_calls.load(Ordering::Relaxed), 100);
    assert_eq!(dirty_paint_calls.load(Ordering::Relaxed), 2);

    // Unchanged geometry snapshot is reused by Arc pointer identity.
    assert!(std::ptr::eq(frame1.geometry(), frame2.geometry()));

    // Total command count and fragment structure match.
    assert_eq!(frame1.commands().len(), frame2.commands().len());
    assert_eq!(
        frame1.drawing().fragments().len(),
        frame2.drawing().fragments().len()
    );

    // Verify the dirty widget's updated fill color actually reached frame2.
    let has_red_fill = frame2.commands().iter().any(|cmd| {
        matches!(
            cmd.op,
            FrameOp::Draw(FrameDraw::Fill {
                brush: reel_ui::peniko::Brush::Solid(color),
                ..
            }) if *color == Color::from_rgb8(255, 0, 0)
        )
    });
    assert!(has_red_fill, "dirty widget's new paint must appear in frame2");

    // Window resize must invalidate geometry and viewport caches.
    bridge.handle_window_event(WindowEvent::Resize(PhysicalSize::new(640, 480)));
    let frame3 = build(bridge.record(FrameId(3)).unwrap(), empty_snapshot());
    assert!(!std::ptr::eq(frame2.geometry(), frame3.geometry()));
    assert_eq!(frame3.commands().len(), frame2.commands().len());
}

#[test]
fn compiled_fragment_summaries_match_emitted_commands() {
    let mut scene = Scene::new();
    scene.draw(Draw::Fill {
        transform: Affine::IDENTITY,
        fill_rule: Fill::NonZero,
        brush: Color::WHITE.into(),
        brush_transform: None,
        shape: Geometry::Rect(Rect::new(0., 0., 50., 50.)),
        composite: Composite::default(),
    });
    let mut root = RecordWidget::new(scene);
    root.clip = false;
    let mut bridge = widget_bridge(root, Affine::IDENTITY);

    let frame1 = build(bridge.record(FrameId(1)).unwrap(), empty_snapshot());
    let frame2 = build(bridge.record(FrameId(2)).unwrap(), empty_snapshot());
    assert_eq!(frame1.commands().len(), frame2.commands().len());
    let fragments = frame2.drawing().fragments();
    assert!(!fragments.is_empty());
    let mut covered = 0usize;
    for frag in fragments {
        assert_eq!(frag.commands.start, covered);
        covered = frag.commands.end;
        assert!(!frag.has_groups_or_masks);
        assert!(frag.glyph_runs.is_empty());
        assert!(frag.image_handles.is_empty());
    }
    assert_eq!(covered, frame2.commands().len());
}
