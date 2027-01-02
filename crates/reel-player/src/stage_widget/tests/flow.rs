use super::*;
use reel_ui::stage::{FlowOptions, GridOptions};

#[test]
fn flow_remaining_width_wraps_real_text_and_reuses_shaping() {
    let font = crate::TEST_LATIN_FONT.to_vec();
    let mut f = Fixture::new(Some(font.into()));
    let voice = cell(&mut f, Some(40.), 24., 0.);
    let speaker = cell(&mut f, Some(100.), 24., 0.);
    let body = f
        .stage
        .create(
            NodeKind::Text(
                "A paragraph uses the width left after the voice button and the speaker. "
                    .repeat(8)
                    .into(),
            ),
            NodeProps {
                flex: 1.,
                font_size: 20.,
                ..Default::default()
            },
            vec![],
        )
        .unwrap();
    let root = f
        .stage
        .create(
            NodeKind::Row(FlowOptions::default()),
            NodeProps {
                width: Some(600.),
                gap: 12.,
                ..Default::default()
            },
            vec![voice, speaker, body],
        )
        .unwrap();
    f.stage.replace(root).unwrap();
    let frame = f.record();
    f.accept(&frame);
    let wide = bounds(&f, &frame, body).0;
    assert_eq!(wide.width, 436.);
    assert!(wide.height > 24.);
    assert_eq!(bounds(&f, &frame, root).0.height, wide.height);
    let stable = f.widgets();
    for _ in 0..16 {
        let frame = f.record();
        f.accept(&frame);
    }
    assert_eq!(f.widgets(), stable);
    f.edit(root, |p| p.width = Some(300.));
    let frame = f.record();
    f.accept(&frame);
    let narrow = bounds(&f, &frame, body).0;
    assert_eq!(narrow.width, 136.);
    assert!(narrow.height > wide.height);
    assert_eq!(bounds(&f, &frame, root).0.height, narrow.height);
}

fn cell(f: &mut Fixture, width: Option<f64>, height: f64, flex: f64) -> NodeId {
    f.stage
        .create(
            NodeKind::Button {
                label: None,
                listening: true,
                focus_on_pointer: true,
                focusable: true,
            },
            NodeProps {
                width,
                height: Some(height),
                flex,
                decorated: false,
                ..Default::default()
            },
            vec![],
        )
        .unwrap()
}
fn bounds(f: &Fixture, frame: &TestFrame, id: NodeId) -> (Size, Point) {
    let widget = f.widgets()[&id];
    let geometry = frame.geometry().get(widget).unwrap();
    (geometry.size, geometry.window_transform * Point::ORIGIN)
}

#[test]
fn flow_weights_share_remaining_space_and_idle_paint_reuses_layout() {
    let mut f = Fixture::new(None);
    let fixed = cell(&mut f, Some(80.), 20., 0.);
    let first = cell(&mut f, Some(999.), 20., 1.);
    let second = cell(&mut f, None, 40., 1.);
    let root = f
        .stage
        .create(
            NodeKind::Row(FlowOptions::default()),
            NodeProps {
                width: Some(320.),
                height: Some(80.),
                gap: 10.,
                ..Default::default()
            },
            vec![fixed, first, second],
        )
        .unwrap();
    f.stage.replace(root).unwrap();
    f.edit(first, |p| p.align_y = 0.625);
    let frame = f.record();
    f.accept(&frame);
    assert_eq!(
        bounds(&f, &frame, fixed),
        (Size::new(80., 20.), Point::ORIGIN)
    );
    assert_eq!(
        bounds(&f, &frame, first),
        (Size::new(110., 20.), Point::new(90., 38.))
    );
    assert_eq!(
        bounds(&f, &frame, second),
        (Size::new(110., 40.), Point::new(210., 0.))
    );
    let stable = f.widgets();
    for _ in 0..8 {
        let frame = f.record();
        f.accept(&frame);
    }
    assert_eq!(f.widgets(), stable);
    f.edit(first, |p| p.opacity = 0.4);
    let frame = f.record();
    f.accept(&frame);
    assert_eq!(f.widgets(), stable, "appearance preserves widget identity");
    f.edit(root, |p| p.width = Some(420.));
    let frame = f.record();
    f.accept(&frame);
    assert_eq!(bounds(&f, &frame, first).0.width, 160.);
    assert_eq!(bounds(&f, &frame, second).0.width, 160.);
}

#[test]
fn flow_grid_tracks_resize_hide_and_reorder_existing_nodes() {
    let mut f = Fixture::new(None);
    let children = (0..6)
        .map(|_| cell(&mut f, None, 20., 0.))
        .collect::<Vec<_>>();
    let root = f
        .stage
        .create(
            NodeKind::Grid(GridOptions {
                columns: 3,
                ..Default::default()
            }),
            NodeProps {
                width: Some(270.),
                padding: reel_ui::stage::EdgeInsets::all(5.),
                gap: 10.,
                ..Default::default()
            },
            children.clone(),
        )
        .unwrap();
    f.stage.replace(root).unwrap();
    let frame = f.record();
    f.accept(&frame);
    assert_eq!(bounds(&f, &frame, root).0, Size::new(270., 60.));
    assert_eq!(
        bounds(&f, &frame, children[5]),
        (Size::new(80., 20.), Point::new(185., 35.))
    );
    let ids = f.widgets();
    f.edit(children[1], |p| p.visible = false);
    let frame = f.record();
    f.accept(&frame);
    assert_eq!(bounds(&f, &frame, children[2]).1, Point::new(95., 5.));
    assert!(frame.geometry().get(ids[&children[1]]).unwrap().is_stashed);
    let mut order = children.clone();
    let moved = order.pop().unwrap();
    order.insert(0, moved);
    f.stage.reconcile_children(root, order).unwrap();
    let frame = f.record();
    f.accept(&frame);
    assert_eq!(bounds(&f, &frame, children[5]).1, Point::new(5., 5.));
    assert_eq!(f.widgets()[&children[5]], ids[&children[5]]);
    f.edit(root, |p| p.width = Some(330.));
    let frame = f.record();
    f.accept(&frame);
    assert_eq!(bounds(&f, &frame, children[5]).0.width, 100.);
    let target = children[5];
    let before = bounds(&f, &frame, target).1;
    let point = (before.x + 20., before.y + 10.);
    let mut press = |down| {
        f.ui.route_pointer(
            &mut f.bridge,
            cursor::pointer(PointerType::Mouse, point, Some(down)),
        )
        .unwrap()
        .events
    };
    press(true);
    let events = press(false);
    assert!(
        events
            .iter()
            .any(|e| matches!(e, NodeEvent::Click(click) if click.node == target))
    );

    // With child 1 hidden, the reordered first row is 5, 0, 2. It must keep
    // its own height even when the next row starts at the same coordinate.
    f.edit(root, |p| p.gap = 0.);
    for index in [5, 0, 2] {
        f.edit(children[index], |p| {
            p.height = Some(0.);
            p.align_y = 1.;
        });
    }
    f.edit(children[4], |p| {
        p.height = Some(4.);
        p.align_y = 0.625;
    });
    let frame = f.record();
    f.accept(&frame);
    assert_eq!(bounds(&f, &frame, children[2]).1.y, 5.);
    assert_eq!(bounds(&f, &frame, children[4]).1.y, 15.);
}

#[test]
fn four_side_padding_insets_flow_and_stack_children() {
    use reel_ui::stage::EdgeInsets;
    let mut f = Fixture::new(None);
    let child = cell(&mut f, Some(40.), 20., 0.);
    let row = f
        .stage
        .create(
            NodeKind::Row(FlowOptions::default()),
            NodeProps {
                padding: EdgeInsets::new(5., 15., 25., 35.),
                ..Default::default()
            },
            vec![child],
        )
        .unwrap();
    f.stage.replace(row).unwrap();
    let frame = f.record();
    f.accept(&frame);
    assert_eq!(
        bounds(&f, &frame, row).0,
        Size::new(40. + 35. + 15., 20. + 5. + 25.)
    );
    assert_eq!(bounds(&f, &frame, child).1, Point::new(35., 5.));

    let inner = cell(&mut f, Some(30.), 10., 0.);
    let stack = f
        .stage
        .create(
            NodeKind::Stack,
            NodeProps {
                padding: EdgeInsets::vh(8., 12.),
                ..Default::default()
            },
            vec![inner],
        )
        .unwrap();
    f.stage.replace(stack).unwrap();
    let frame = f.record();
    f.accept(&frame);
    assert_eq!(bounds(&f, &frame, stack).0, Size::new(30. + 24., 10. + 16.));
    assert_eq!(bounds(&f, &frame, inner).1, Point::new(12., 8.));
}

#[test]
fn pointer_events_none_passes_clicks_through_while_auto_child_remains_clickable() {
    use reel_ui::stage::PointerEvents;
    let mut f = Fixture::new(None);
    let underneath = f
        .stage
        .create(
            NodeKind::Button {
                label: None,
                listening: true,
                focus_on_pointer: true,
                focusable: true,
            },
            NodeProps {
                x: 0.,
                y: 0.,
                width: Some(200.),
                height: Some(100.),
                decorated: false,
                ..Default::default()
            },
            vec![],
        )
        .unwrap();
    let interactive_child = f
        .stage
        .create(
            NodeKind::Button {
                label: None,
                listening: true,
                focus_on_pointer: true,
                focusable: true,
            },
            NodeProps {
                x: 10.,
                y: 10.,
                width: Some(40.),
                height: Some(40.),
                decorated: false,
                ..Default::default()
            },
            vec![],
        )
        .unwrap();
    let overlay = f
        .stage
        .create(
            NodeKind::Stack,
            NodeProps {
                x: 0.,
                y: 0.,
                width: Some(200.),
                height: Some(100.),
                pointer_events: PointerEvents::None,
                ..Default::default()
            },
            vec![interactive_child],
        )
        .unwrap();
    let root = f
        .stage
        .create(
            NodeKind::Stack,
            NodeProps {
                width: Some(200.),
                height: Some(100.),
                ..Default::default()
            },
            vec![underneath, overlay],
        )
        .unwrap();
    f.stage.replace(root).unwrap();
    let frame = f.record();
    f.accept(&frame);

    let click_at = |f: &mut Fixture, pos: (f64, f64)| {
        let down = cursor::pointer(PointerType::Mouse, pos, Some(true));
        let _ = f.ui.route_pointer(&mut f.bridge, down).unwrap();
        let up = cursor::pointer(PointerType::Mouse, pos, Some(false));
        f.ui.route_pointer(&mut f.bridge, up).unwrap().events
    };

    // Click through the overlay (outside interactive_child) -> hits `underneath`.
    let events = click_at(&mut f, (120., 50.));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, NodeEvent::Click(click) if click.node == underneath)),
        "expected click to pass through pointer_events: none overlay to underneath button, got {:?}",
        events
    );

    // Click on interactive_child inside the pointer_events: none overlay -> hits `interactive_child`.
    let events = click_at(&mut f, (25., 25.));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, NodeEvent::Click(click) if click.node == interactive_child)),
        "expected auto child inside pointer_events: none overlay to remain clickable, got {:?}",
        events
    );
}

#[test]
fn box_shadow_and_linear_gradient_background_expand_paint_insets_and_record_draws() {
    use reel_ui::stage::{BoxShadow, StageBackground};
    let mut f = Fixture::new(None);
    let card = f
        .stage
        .create(
            NodeKind::Stack,
            NodeProps {
                x: 40.,
                y: 40.,
                width: Some(120.),
                height: Some(60.),
                corner_radius: 10.,
                background: Some(StageBackground::LinearGradient {
                    from: [0x1a, 0x24, 0x33, 0xff],
                    to: [0x0b, 0x0f, 0x18, 0xff],
                    angle: 180.,
                }),
                box_shadow: Some(BoxShadow {
                    x: 4.,
                    y: 8.,
                    blur: 16.,
                    color: [0, 0, 0, 0x80],
                    spread: 2.,
                }),
                ..Default::default()
            },
            vec![],
        )
        .unwrap();
    f.stage.replace(card).unwrap();
    let frame = f.record();
    f.accept(&frame);
    let widget = f.widgets()[&card];
    let geom = frame.geometry().get(widget).unwrap();
    assert!(
        geom.bounding_box.width() > 120. && geom.bounding_box.height() > 60.,
        "box_shadow must expand paint bounding_box beyond layout size: {:?}",
        geom.bounding_box
    );
}
