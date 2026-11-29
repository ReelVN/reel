#![cfg(all(feature = "wgpu", not(target_arch = "wasm32")))]

#[allow(dead_code, reason = "shared UI fixture")]
#[path = "../../reel-ui/tests/support/fixture.rs"]
mod fixture;
#[allow(dead_code, reason = "shared frame compiler fixture")]
#[path = "../../reel-ui/tests/support/r01_fixture.rs"]
mod r01_fixture;

use r01_fixture::*;
use reel_core::{identity::FrameId, wake::WakeSignal};
use reel_render::gpu::{DeviceGeneration, Gpu, GpuError, GpuLimits, Renderer};
use reel_ui::{
    core::Widget,
    frame::{FrameFeedback, RenderFrame},
    imaging::record::{Draw, Geometry, Scene},
    kurbo::{Affine, Point, Rect},
    peniko::{Brush, Color},
};
use std::sync::Arc;

#[test]
#[ignore = "requires a native WGPU adapter"]
fn capture_rejects_excluded_pixels_in_nested_feedback_history() {
    let gpu = pollster::block_on(Gpu::request(
        &wgpu::Instance::default(),
        None,
        DeviceGeneration(1),
        GpuLimits::default(),
    ))
    .unwrap();
    let mut renderer = Renderer::new(gpu);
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
        brush: Brush::Solid(Color::from_rgba8(255, 0, 0, 255)),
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
    submitted(&mut renderer, &first);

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
