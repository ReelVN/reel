use super::*;
use crate::{common::retained, test_support::r01_fixture as f};
use reel_core::identity::FrameId;
use reel_ui::{
    imaging::{
        Composite,
        record::{Clip, Draw, Group, Scene},
    },
    peniko::Color,
};

fn fill(scene: &mut Scene, rect: Rect, transform: Affine, composite: Composite) {
    scene.draw(Draw::Fill {
        transform,
        fill_rule: Default::default(),
        brush: Color::WHITE.into(),
        brush_transform: None,
        shape: Geometry::Rect(rect),
        composite,
    });
}
fn frame(scene: Scene) -> RenderFrame {
    frame_with_logical(scene, [400., 300.])
}
fn frame_with_logical(scene: Scene, logical_size: [f64; 2]) -> RenderFrame {
    let mut widget = f::RecordWidget::new(scene);
    widget.clip = false;
    let mut bridge = f::widget_bridge(widget, Affine::IDENTITY);
    bridge
        .record(FrameId(1))
        .unwrap()
        .compile(
            f::empty_snapshot(),
            reel_ui::frame::FrameInfo {
                logical_size,
                physical_size: [400, 300],
            },
            &[],
        )
        .unwrap()
}
fn selection(frame: &RenderFrame) -> retained::Plan {
    retained::Plan::collect(std::iter::once(frame), [400, 300], false, |_| None).unwrap()
}
fn draws(frame: &RenderFrame, plan: &retained::Plan) -> Vec<bool> {
    frame
        .commands()
        .iter()
        .enumerate()
        .filter(|(_, command)| matches!(command.op, FrameOp::Draw(_)))
        .map(|(index, _)| plan.selected(frame.drawing(), index))
        .collect()
}
fn rect(x: u32, y: u32, width: u32, height: u32) -> Scissor {
    Scissor {
        x,
        y,
        width,
        height,
    }
}

#[test]
fn recorded_union_eliminates_only_fully_covered_draws() {
    let mut scene = Scene::new();
    for rect in [
        Rect::new(0., 0., 100., 100.),
        Rect::new(0., 0., 40., 100.),
        Rect::new(40., 0., 100., 100.),
    ] {
        fill(&mut scene, rect, Affine::IDENTITY, Default::default());
    }
    let frame = frame(scene);
    assert_eq!(draws(&frame, &selection(&frame)), [false, true, true]);
}

#[test]
fn crossfade_streams_use_replays_first_frame_grid() {
    let first = frame(Scene::new());
    let mut scene = Scene::new();
    for _ in 0..2 {
        fill(
            &mut scene,
            Rect::new(1., 1., 101., 101.),
            Affine::IDENTITY,
            Default::default(),
        );
    }
    let second = frame_with_logical(scene, [800., 600.]);
    let plan = retained::Plan::collect([&first, &second].into_iter(), [400, 300], false, |_| None)
        .unwrap();
    assert_eq!(draws(&second, &plan), [false, true]);
    // At the second frame's own half-density grid the fractional edge pixels
    // have only partial coverage; that is not the grid used by crossfade replay.
    assert_eq!(draws(&second, &selection(&second)), [true, true]);
}

#[test]
fn fractional_edges_keep_border_pixels_and_integer_flips_share_the_grid() {
    for (transform, expected) in [
        (Affine::IDENTITY, false),
        (
            Affine::translate((100., 0.)) * Affine::scale_non_uniform(-1., 1.),
            false,
        ),
        (Affine::new([0., 1., -1., 0., 100., 0.]), false),
        (Affine::translate((0.25, 0.25)), true),
        (Affine::rotate(0.1), true),
    ] {
        let mut scene = Scene::new();
        fill(
            &mut scene,
            Rect::new(0., 0., 100., 100.),
            Affine::IDENTITY,
            Default::default(),
        );
        fill(
            &mut scene,
            Rect::new(0., 0., 100., 100.),
            transform,
            Default::default(),
        );
        let frame = frame(scene);
        assert_eq!(
            draws(&frame, &selection(&frame))[0],
            expected,
            "{transform:?}"
        );
    }
    assert_eq!(
        pixels(
            Rect::new(0.25, 0.25, 100.25, 100.25),
            [400, 300],
            true,
            true
        ),
        Some(rect(1, 1, 99, 99))
    );
}

#[test]
fn bounds_follow_local_float32_vertices_before_large_coordinate_cancellation() {
    let mut scene = Scene::new();
    fill(
        &mut scene,
        Rect::new(1_000_000_001., 0., 1_000_000_101., 100.),
        Affine::translate((-1_000_000_000., 0.)),
        Default::default(),
    );
    fill(
        &mut scene,
        Rect::new(1., 0., 101., 100.),
        Affine::IDENTITY,
        Default::default(),
    );
    let frame = frame(scene);
    assert_eq!(draws(&frame, &selection(&frame)), [true, true]);
    let draw = frame
        .commands()
        .iter()
        .find_map(|c| {
            if let FrameOp::Draw(draw) = c.op {
                Some(draw)
            } else {
                None
            }
        })
        .unwrap();
    assert_eq!(
        draw_rect(draw, Affine::IDENTITY),
        Some((Rect::new(0., 0., 128., 100.), true))
    );
}

#[test]
fn scissor_is_shared_but_background_and_isolation_end_coverage() {
    let mut scene = Scene::new();
    fill(
        &mut scene,
        Rect::new(10., 10., 90., 90.),
        Affine::IDENTITY,
        Default::default(),
    );
    scene.push_clip(Clip::Fill {
        transform: Affine::IDENTITY,
        fill_rule: Default::default(),
        shape: Geometry::Rect(Rect::new(10., 10., 90., 90.)),
    });
    fill(
        &mut scene,
        Rect::new(0., 0., 100., 100.),
        Affine::IDENTITY,
        Default::default(),
    );
    scene.pop_clip();
    let clipped = frame(scene);
    assert_eq!(draws(&clipped, &selection(&clipped)), [false, true]);
    let mut scene = Scene::new();
    fill(
        &mut scene,
        Rect::new(10., 10., 90., 90.),
        Affine::IDENTITY,
        Default::default(),
    );
    scene.push_clip(Clip::Fill {
        transform: Affine::translate((0.25, 0.25)),
        fill_rule: Default::default(),
        shape: Geometry::Rect(Rect::new(0., 0., 100., 100.)),
    });
    fill(
        &mut scene,
        Rect::new(0., 0., 100., 100.),
        Affine::IDENTITY,
        Default::default(),
    );
    scene.pop_clip();
    fill(
        &mut scene,
        Rect::new(0., 0., 100., 100.),
        Affine::IDENTITY,
        Default::default(),
    );
    let unknown_clip = frame(scene);
    assert_eq!(
        draws(&unknown_clip, &selection(&unknown_clip)),
        [true, true, true]
    );
    for alpha in [0.5, 1.] {
        let mut scene = Scene::new();
        fill(
            &mut scene,
            Rect::new(0., 0., 100., 100.),
            Affine::IDENTITY,
            Default::default(),
        );
        scene.push_group(Group {
            composite: Composite {
                alpha,
                blend: reel_ui::peniko::Mix::Multiply.into(),
            },
            ..Default::default()
        });
        fill(
            &mut scene,
            Rect::new(0., 0., 100., 100.),
            Affine::IDENTITY,
            Default::default(),
        );
        scene.pop_group();
        fill(
            &mut scene,
            Rect::new(0., 0., 100., 100.),
            Affine::IDENTITY,
            Default::default(),
        );
        let frame = frame(scene);
        assert_eq!(draws(&frame, &selection(&frame)), [true, true, true]);
    }
}

#[test]
fn mixed_parent_keeps_independent_segments_on_both_sides_of_a_backdrop_reader() {
    let mut scene = Scene::new();
    for _ in 0..2 {
        fill(
            &mut scene,
            Rect::new(0., 0., 100., 100.),
            Affine::IDENTITY,
            Default::default(),
        );
    }
    scene.push_group(Group {
        composite: Composite {
            alpha: 0.5,
            blend: reel_ui::peniko::Mix::Multiply.into(),
        },
        ..Default::default()
    });
    fill(
        &mut scene,
        Rect::new(0., 0., 100., 100.),
        Affine::IDENTITY,
        Default::default(),
    );
    scene.pop_group();
    for _ in 0..2 {
        fill(
            &mut scene,
            Rect::new(0., 0., 100., 100.),
            Affine::IDENTITY,
            Default::default(),
        );
    }
    let frame = frame(scene);
    assert_eq!(
        draws(&frame, &selection(&frame)),
        [false, true, true, false, true]
    );
}

#[test]
fn capture_preserves_all_draws() {
    let mut scene = Scene::new();
    fill(
        &mut scene,
        Rect::new(0., 0., 100., 100.),
        Affine::IDENTITY,
        Composite::default(),
    );
    let frame = frame(scene);
    assert!(
        Plan::collect(std::iter::once(&frame), [400, 300], true)
            .rows
            .is_empty()
    );
}
