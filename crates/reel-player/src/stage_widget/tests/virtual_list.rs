//! Virtual row layout, navigation and accepted geometry.
use super::*;

#[test]
fn virtual_list_navigation_waits_for_accepted_rows_and_cancels_old_confirmation() {
    use reel_ui::input::{ActionPhase as P, NavigationAction as A, NavigationEvent};
    use reel_ui::stage::VirtualRow;
    for tab in [false, true] {
        let (mut f, list, first) = virtual_fixture(100);
        let nav = |action, phase| {
            TextEvent::Navigation(NavigationEvent {
                action,
                phase,
                value: 1.,
            })
        };
        let advance = || {
            if tab {
                TextEvent::key_down(keyboard::Key::Named(keyboard::NamedKey::Tab))
            } else {
                nav(A::Down, P::Pressed)
            }
        };
        let initial = f.record();
        f.accept(&initial);
        f.ui.route_text(&mut f.bridge, advance()).unwrap();
        assert_eq!(f.bridge.root().focused_widget(), Some(f.widgets()[&first]));
        let next = f.ui.route_text(&mut f.bridge, advance()).unwrap();
        assert!(next.events.iter().any(|event| matches!(event,
            NodeEvent::VirtualList(feedback) if feedback.navigation == Some(VirtualListNavigation { request: 1, ready: false, index: 1, resolved_index: 1, forward: true })
        )));
        assert!(
            next.events
                .iter()
                .filter_map(|event| match event {
                    NodeEvent::VirtualList(feedback) => Some(feedback),
                    _ => None,
                })
                .all(|feedback| feedback.retained.contains(&first))
        );
        f.ui.route_text(&mut f.bridge, nav(A::Confirm, P::Pressed))
            .unwrap();
        let second = f
            .stage
            .create(
                NodeKind::Button {
                    label: None,
                    listening: true,
                    focus_on_pointer: true,
                    focusable: true,
                },
                NodeProps {
                    height: Some(40.),
                    ..Default::default()
                },
                vec![],
            )
            .unwrap();
        f.stage.add(list, second, 1).unwrap();
        let node = f.stage.node(list).unwrap();
        let NodeKind::VirtualList(mut view) = node.kind.clone() else {
            panic!()
        };
        let props = node.props.clone();
        view.revision += 1;
        view.rows = Arc::from([
            VirtualRow {
                node: first,
                index: 0,
                offset: 0.,
            },
            VirtualRow {
                node: second,
                index: 1,
                offset: 42.,
            },
        ]);
        view.navigation = Some(VirtualListNavigation {
            request: 1,
            ready: true,
            index: 1,
            resolved_index: 1,
            forward: true,
        });
        f.stage
            .update(list, NodeKind::VirtualList(view), props)
            .unwrap();
        let pending = f.record();
        assert!(
            f.ui.take_events()
                .iter()
                .filter_map(|event| match event {
                    NodeEvent::VirtualList(feedback) => Some(feedback),
                    _ => None,
                })
                .all(|feedback| feedback.navigation.is_some()),
            "recording does not complete navigation"
        );
        assert_eq!(f.bridge.root().focused_widget(), Some(f.widgets()[&first]));
        f.accept(&pending);
        assert_eq!(f.bridge.root().focused_widget(), Some(f.widgets()[&second]));
        assert!(
            f.ui.take_events().iter().any(|event| matches!(event,
                NodeEvent::VirtualList(feedback) if feedback.navigation.is_none()
            )),
            "accepted focus completes the engine request"
        );
        let release =
            f.ui.route_text(&mut f.bridge, nav(A::Confirm, P::Released))
                .unwrap();
        assert!(
            !release
                .events
                .iter()
                .any(|event| matches!(event, NodeEvent::Click(_)))
        );
        f.ui.route_text(&mut f.bridge, nav(A::Confirm, P::Pressed))
            .unwrap();
        let release =
            f.ui.route_text(&mut f.bridge, nav(A::Confirm, P::Released))
                .unwrap();
        assert!(
            release
                .events
                .iter()
                .any(|event| matches!(event, NodeEvent::Click(click) if click.node == second))
        );
    }
}

#[test]
fn virtual_list_measures_changed_rows_and_coalesces_latest_viewport() {
    let (mut f, list, row) = virtual_fixture(10_000);
    let initial = f.record();
    f.accept(&initial);
    f.ui.take_events();
    f.edit(row, |props| props.height = Some(85.));
    f.edit(f.root, |props| props.width = Some(140.));
    let resized = f.record();
    f.accept(&resized);
    for offset in [50., 100., 200.] {
        let props = f.stage.node(f.root).unwrap().props.clone();
        f.stage
            .update(
                f.root,
                NodeKind::Scroll {
                    overscroll: Default::default(),
                    axis: ScrollAxis::Vertical,
                    follow_end: false,
                    snap_y: None,
                    align: reel_ui::widgets::ScrollAlign::Start,
                    offset: Vec2::new(0., offset),
                },
                props,
            )
            .unwrap();
        let frame = f.record();
        f.accept(&frame);
    }
    let feedback: Vec<_> =
        f.ui.take_events()
            .into_iter()
            .filter_map(|event| match event {
                NodeEvent::VirtualList(feedback) => Some(feedback),
                _ => None,
            })
            .collect();
    assert_eq!(
        feedback.len(),
        1,
        "unconsumed demand has one latest value per list"
    );
    assert_eq!(feedback[0].node, list);
    assert_eq!(feedback[0].width, 132.);
    assert_eq!(feedback[0].offset.y, 200.);
    assert_eq!(
        feedback[0].measurements.as_ref(),
        &[VirtualRowMeasurement {
            node: row,
            height: 85.
        }]
    );
}
