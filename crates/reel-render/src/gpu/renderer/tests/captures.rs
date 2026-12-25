//! Capture owns temporary targets while the displayed frame keeps its caches.
use super::*;
use reel_core::wake::WakeSignal;

#[test]
fn thumbnail_keeps_live_targets_during_and_after_readback() {
    let (_pool, _registry, _font, frame, _bridge) = long_text_fixture();
    let mut subject = renderer(Default::default());
    let output = pool();
    let live = subject.prepare(&frame).unwrap();
    let live_texture = live.output.target.texture.clone();
    subject.submit(live).unwrap();
    subject
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    subject.poll().unwrap();
    for _ in 0..3 {
        subject.submit(subject.prepare(&frame).unwrap()).unwrap();
        while subject.has_pending() {
            subject
                .gpu
                .device
                .poll(wgpu::PollType::wait_indefinitely())
                .unwrap();
            subject.poll().unwrap();
        }
    }
    let targets = subject.usage().targets;
    let mut thumbnail = subject
        .capture(&frame, [200, 150], &output, WakeSignal::new(|| {}))
        .unwrap();
    let next = subject.prepare(&frame).unwrap();
    assert_eq!(
        next.output.target.texture, live_texture,
        "capture must retain the viewport pool"
    );
    subject.submit(next).unwrap();
    subject
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    let pixels = subject
        .poll_capture(&mut thumbnail, u64::MAX)
        .unwrap()
        .unwrap();
    assert_eq!(pixels.rgba.as_slice().len(), 200 * 150 * 4);
    drop((pixels, thumbnail));
    subject.poll().unwrap();
    assert_eq!(
        subject.usage().targets,
        targets,
        "temporary capture targets retire"
    );
    assert_eq!(output.usage().bytes, 0);
}

#[test]
fn capture_reclaims_idle_live_targets_only_when_its_budget_requires_it() {
    let pool = pool();
    let frame = frame(workload(1, 0, Color::WHITE), &pool);
    let mut subject = renderer(crate::gpu::GpuLimits {
        target_bytes: 64 * 48 * 8 * 5,
        ..Default::default()
    });
    subject.submit(subject.prepare(&frame).unwrap()).unwrap();
    subject
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    subject.poll().unwrap();
    assert_eq!(subject.usage().targets, subject.gpu.limits.target_bytes);
    let mut capture = subject
        .capture(&frame, [32, 24], &pool, WakeSignal::new(|| {}))
        .unwrap();
    subject
        .gpu
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    let pixels = subject
        .poll_capture(&mut capture, u64::MAX)
        .unwrap()
        .unwrap();
    assert!(pixels.rgba.as_slice().iter().all(|&channel| channel == 255));
    drop((capture, pixels));
    subject.poll().unwrap();
    assert!(subject.prepare(&frame).is_ok());
}

#[test]
fn only_presented_feedback_reaches_nested_captures() {
    use crate::test_support::fixture;
    use reel_ui::{core::Widget, frame::FrameFeedback, kurbo::Point};
    let mut renderer = renderer(Default::default());
    let pool = pool();
    let lifetime = Arc::new(());
    let bounds = Rect::new(0., 0., 100., 80.);
    let sample = |tick| FrameFeedback {
        lifetime: Arc::downgrade(&lifetime),
        generation: 1,
        tick,
        alpha: 1.,
        bounds,
    };
    let mut scene = Scene::new();
    scene.draw(Draw::Fill {
        transform: Affine::IDENTITY,
        fill_rule: Default::default(),
        brush: Color::from_rgba8(255, 0, 0, 255).into(),
        brush_transform: None,
        shape: Geometry::Rect(bounds),
        composite: Default::default(),
    });
    let mut excluded = RecordWidget::new(scene);
    excluded.capture_included = false;
    let mut inner = RecordWidget::new(Scene::new());
    inner.feedback = Some(sample(1));
    inner
        .inner
        .add(excluded.prepare(), Point::ORIGIN, bounds.size());
    let mut outer = RecordWidget::new(Scene::new());
    let inner = outer
        .inner
        .add(inner.prepare(), Point::ORIGIN, bounds.size());
    let outer = outer.prepare();
    let owner = outer.id();
    let mut bridge = bridge(fixture::root(outer).0);
    let submitted = |renderer: &mut Renderer, frame: &RenderFrame| {
        renderer.submit(renderer.prepare(frame).unwrap()).unwrap();
        renderer
            .gpu()
            .device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        renderer.poll().unwrap();
    };
    let next_frame = |bridge: &mut reel_ui::bridge::PresentationBridge, id| {
        build(
            bridge.record(FrameId(id)).unwrap(),
            empty_snapshot(&pool),
            &pool,
        )
    };
    let first = next_frame(&mut bridge, 1);
    assert!(!first.drawing().capture_exclusions().is_empty());
    let sample_id = first.drawing().feedback_snapshot(inner).unwrap();
    let attempt = renderer.prepare(&first).unwrap();
    let rejected = renderer.submit_with(attempt, |_| Err(GpuError::InvalidSurface));
    assert!(matches!(rejected, Err(GpuError::InvalidSurface)));
    renderer
        .gpu()
        .device
        .poll(wgpu::PollType::wait_indefinitely())
        .unwrap();
    assert!(renderer.poll().unwrap().is_empty());
    assert!(!sample_id.was_submitted());
    submitted(&mut renderer, &first);
    assert!(sample_id.was_submitted());
    bridge.edit_widget(inner, |mut widget| {
        let mut widget = widget.downcast::<RecordWidget>();
        widget
            .ctx
            .set_stashed(&mut widget.widget.inner.children[0].0, true);
        widget.widget.feedback = Some(sample(2));
        widget.ctx.request_pre_paint();
    });
    bridge.edit_widget(owner, |mut widget| {
        let mut widget = widget.downcast::<RecordWidget>();
        widget.widget.feedback = Some(sample(1));
        widget.ctx.request_pre_paint();
    });
    let nested = next_frame(&mut bridge, 2);
    assert!(nested.drawing().capture_exclusions().is_empty());
    submitted(&mut renderer, &nested);

    bridge.edit_widget(owner, |mut widget| {
        let mut widget = widget.downcast::<RecordWidget>();
        widget
            .ctx
            .set_stashed(&mut widget.widget.inner.children[0].0, true);
        widget.widget.feedback = Some(sample(2));
        widget.ctx.request_pre_paint();
    });
    let historical = next_frame(&mut bridge, 3);
    assert!(historical.drawing().capture_exclusions().is_empty());
    submitted(&mut renderer, &historical);
    assert!(matches!(renderer.capture(
        &historical, [128, 96], &pool, WakeSignal::new(|| {}),
    ), Err(GpuError::Readback(message)) if message == "capture exclusion in feedback history"));

    bridge.edit_widget(owner, |mut widget| {
        let mut widget = widget.downcast::<RecordWidget>();
        widget.widget.capture_included = false;
        widget.ctx.request_pre_paint();
    });
    let whole_group = next_frame(&mut bridge, 4);
    assert!(!whole_group.drawing().capture_exclusions().is_empty());
    submitted(&mut renderer, &whole_group);
    assert!(
        renderer
            .capture(&whole_group, [128, 96], &pool, WakeSignal::new(|| {}))
            .is_ok()
    );
}
