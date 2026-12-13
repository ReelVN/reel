use super::*;
use crate::test_support::r01_fixture as f;
use reel_core::identity::FrameId;
use reel_ui::{
    bridge::PresentationBridge,
    frame::{FrameOp, RenderFrame},
    imaging::record::{Draw, Geometry, Scene},
    kurbo::Rect,
    peniko::{Brush, Color},
};

struct Payload(u32);
impl StorageSize for Payload {
    fn bytes(&self) -> u64 {
        0
    }
}
fn frame(count: usize) -> (PresentationBridge, RenderFrame) {
    let pool = f::pool();
    let mut scene = Scene::new();
    for index in 0..count {
        scene.draw(Draw::Fill {
            transform: Affine::translate((index as f64, 0.)),
            fill_rule: Default::default(),
            brush: Brush::Solid(Color::WHITE),
            brush_transform: None,
            shape: Geometry::Rect(Rect::new(0., 0., 20., 30.)),
            composite: Default::default(),
        });
    }
    let mut bridge = f::widget_bridge(f::RecordWidget::new(scene), Affine::IDENTITY);
    let frame = f::build(
        bridge.record(FrameId(1)).unwrap(),
        f::empty_snapshot(&pool),
        &pool,
    );
    (bridge, frame)
}

#[test]
fn ordered_lookup_falls_back_for_reordering_and_keeps_inflight_owners() {
    let (bridge, frame) = frame(8);
    let origins: Vec<_> = frame
        .commands()
        .iter()
        .filter(|command| matches!(command.op, FrameOp::Draw(_)))
        .map(|command| command.origin)
        .collect();
    let limits = crate::common::GpuLimits::default();
    let budgets = Budgets::new(limits);
    let mut cache = Cache::default();
    for (index, origin) in origins.iter().enumerate() {
        cache.insert(
            frame.drawing(),
            *origin,
            0u32,
            Payload(index as u32),
            &budgets,
            limits.transient_bytes,
        );
    }
    let flight = cache.get(frame.drawing(), origins[3], &0).unwrap();
    cache.begin_replay();
    for index in [7, 3, 4, 5, 0, 1, 2, 6] {
        assert_eq!(
            cache
                .get(frame.drawing(), origins[index], &0)
                .unwrap()
                .value()
                .0,
            index as u32
        );
    }
    assert!(cache.get(frame.drawing(), origins[3], &1).is_none());
    drop(bridge);
    cache.begin_replay();
    assert_eq!(cache.bytes(), 0);
    assert!(
        budgets.transient.usage().bytes > 0,
        "flight owns its immutable cache entry after retirement"
    );
    assert_eq!(flight.value().0, 3);
    drop(flight);
    assert_eq!(budgets.transient.usage().bytes, 0);
}

#[test]
fn indexed_lookup_keeps_the_new_recording_when_a_slot_is_replaced() {
    let (_bridge, drawing) = frame(132);
    let origins: Vec<_> = drawing
        .commands()
        .iter()
        .filter(|command| matches!(command.op, FrameOp::Draw(_)))
        .map(|command| command.origin)
        .collect();
    let limits = crate::common::GpuLimits::default();
    let budgets = Budgets::new(limits);
    let mut cache = Cache::default();
    let mut charged_bytes = None;
    for _ in 0..64 {
        for (index, &origin) in origins.iter().enumerate() {
            cache.insert(
                drawing.drawing(),
                origin,
                0u32,
                Payload(index as u32),
                &budgets,
                limits.transient_bytes,
            );
        }
        assert_eq!(cache.bytes(), *charged_bytes.get_or_insert(cache.bytes()));
        assert_eq!(cache.bytes(), budgets.transient.usage().bytes);
    }
    cache.begin_replay();
    for (index, &origin) in origins.iter().enumerate().rev() {
        assert_eq!(
            cache
                .get(drawing.drawing(), origin, &0)
                .map(|entry| entry.value().0),
            (index >= 4).then_some(index as u32),
        );
    }
    cache.clear();
    assert_eq!(budgets.transient.usage().bytes, 0);
}

#[test]
fn moving_rounded_fills_share_only_local_triangles_and_release_idle_storage() {
    let (_bridge, frame) = frame(1);
    let origin = frame
        .commands()
        .iter()
        .find(|command| matches!(command.op, FrameOp::Draw(_)))
        .unwrap()
        .origin;
    let limits = crate::common::GpuLimits::default();
    let shared = Budgets::new(limits);
    let local = Budgets::new(limits);
    let mut shapes = Shapes::default();
    let mut uncached = Shapes::default();
    let rect = Rect::new(1., 2., 95., 50.);
    let stroke = Stroke::new(2.);
    for (step, (radius, line)) in [
        (8., None),
        (8., None),
        (8., None),
        (5., None),
        (8., Some(&stroke)),
    ]
    .into_iter()
    .enumerate()
    {
        let shape = Geometry::RoundedRect(rect.to_rounded_rect(radius));
        let dependency = ShapeDependency {
            transform: Affine::translate((step as f64, 7.)),
            size: [400, 300],
            uv: Affine::scale((1. + step as f64) / 100.),
            color: [0.15 * step as f32, 0.4, 0.5, 0.9],
            sampling: mesh::ImageSampling::new(Some(rect), [128, 64], [step % 2 == 0, false]),
        };
        let draw = |cache: &mut Shapes, enabled| {
            cache
                .shape(
                    frame.drawing(),
                    origin,
                    (&shape, Fill::NonZero, line),
                    dependency,
                    mesh::Allocation::new(&shared, &local, limits.transient_bytes, 1 << 26),
                    Scope {
                        budgets: &shared,
                        limit: limits.transient_bytes,
                        enabled,
                    },
                )
                .unwrap()
        };
        let actual = draw(&mut shapes, true);
        let expected = draw(&mut uncached, false);
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&actual.vertices),
            bytemuck::cast_slice::<_, u8>(&expected.vertices)
        );
        assert_eq!(actual.indices, expected.indices);
        assert!(actual.identity.is_none());
        if step == 2 {
            assert!(shapes.bytes() > shapes.projected.bytes());
        }
    }
    assert_eq!(local.transient.usage().bytes, 0);
    assert_eq!(shared.transient.usage().bytes, shapes.bytes());
    shapes.begin_replay();
    shapes.begin_replay();
    assert_eq!(shapes.bytes(), shapes.projected.bytes());
    shapes.clear();
    assert_eq!(shared.transient.usage().bytes, 0);
}

#[test]
fn moving_recordings_admit_after_settling_and_preserve_inflight_geometry() {
    let (_bridge, frame) = frame(8);
    let origins: Vec<_> = frame
        .commands()
        .iter()
        .filter(|command| matches!(command.op, FrameOp::Draw(_)))
        .map(|command| command.origin)
        .collect();
    let limits = crate::common::GpuLimits::default();
    let budgets = Budgets::new(limits);
    let mut cache = Cache::default();
    for (index, &origin) in origins.iter().enumerate() {
        cache.insert(
            frame.drawing(),
            origin,
            0u32,
            Payload(index as u32),
            &budgets,
            limits.transient_bytes,
        );
    }
    let flight = cache.get(frame.drawing(), origins[3], &0).unwrap();
    let resident_bytes = cache.bytes();
    for revision in 1..20 {
        cache.begin_replay();
        for &index in &[7, 3, 4, 5, 0, 1, 2, 6] {
            let origin = origins[index];
            assert!(cache.get(frame.drawing(), origin, &revision).is_none());
            assert!(!cache.observe(
                frame.drawing(),
                origin,
                &revision,
                &budgets,
                limits.transient_bytes
            ));
            assert!(cache.get(frame.drawing(), origin, &revision).is_none());
        }
        assert_eq!(cache.bytes(), resident_bytes);
        assert_eq!(flight.value().0, 3);
    }
    cache.begin_replay();
    for (index, &origin) in origins.iter().enumerate() {
        assert!(cache.observe(
            frame.drawing(),
            origin,
            &19,
            &budgets,
            limits.transient_bytes
        ));
        cache.insert(
            frame.drawing(),
            origin,
            19,
            Payload(100 + index as u32),
            &budgets,
            limits.transient_bytes,
        );
        assert_eq!(
            cache.get(frame.drawing(), origin, &19).unwrap().value().0,
            100 + index as u32
        );
    }
    assert_eq!(flight.value().0, 3);
    cache.clear();
    assert!(cache.get(frame.drawing(), origins[3], &19).is_none());
    assert!(budgets.transient.usage().bytes > 0);
    drop(flight);
    assert_eq!(budgets.transient.usage().bytes, 0);
}
