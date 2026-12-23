use super::*;
use reel_ui::stage::{VirtualListView, VirtualRow};

#[test]
fn bounce_checks_actual_visible_overflow_without_moving_logical_demand() {
    let (mut f, list, _, waiting) = fixture();
    f.edit(waiting, |props| props.y = -302.);
    let node = f.stage.node(f.root).unwrap();
    let mut kind = node.kind.clone();
    let NodeKind::Scroll { overscroll, .. } = &mut kind else {
        panic!()
    };
    *overscroll = reel_ui::widgets::ScrollOverscroll::Bounce;
    f.stage.update(f.root, kind, node.props.clone()).unwrap();
    let first = f.record();
    f.accept(&first);
    assert!(
        f.ui.virtual_feedback_visible(&mut f.bridge, f.widget)
            .unwrap()
    );
    for event in [
        super::cursor::pointer(PointerType::Touch, (20., 20.), Some(true)),
        super::cursor::pointer(PointerType::Touch, (20., 60.), None),
    ] {
        f.ui.handle_pointer(&mut f.bridge, event).unwrap();
    }
    let geometry = f.bridge.layout_geometry().unwrap();
    let widget = f
        .bridge
        .root()
        .get_widget(f.layouts()[&list].0)
        .unwrap()
        .downcast::<SceneWidget>()
        .unwrap();
    let state = widget.virtual_list.as_ref().unwrap();
    let demand = state.feedback.as_ref().unwrap();
    assert_eq!((demand.visible_start, demand.visible_end), (-4., 96.));
    let bounds = geometry
        .get(widget.id())
        .unwrap()
        .window_transform
        .transform_rect_bbox(state.visible);
    assert!(bounds.y0.abs() < 0.01 && (bounds.y1 - 100.).abs() < 0.01);
    assert!(
        !f.ui
            .virtual_feedback_visible(&mut f.bridge, f.widget)
            .unwrap(),
        "the missing retained image enters the fixed scroll clip during bounce"
    );
}

fn fixture() -> (Fixture, NodeId, NodeId, NodeId) {
    fixture_with_overflow(None)
}
fn fixture_with_overflow(descendant: Option<bool>) -> (Fixture, NodeId, NodeId, NodeId) {
    let (mut f, list, first) = virtual_fixture(100);
    let mut rows = vec![VirtualRow {
        node: first,
        index: 0,
        offset: 0.,
    }];
    for index in 1..6 {
        let row = f
            .stage
            .create(
                NodeKind::Button {
                    label: (index == 5 && descendant == Some(false)).then(|| "old".into()),
                    listening: true,
                    focus_on_pointer: true,
                    focusable: true,
                },
                NodeProps {
                    height: Some(40.),
                    y: if index == 5 && descendant == Some(false) {
                        -210.
                    } else {
                        0.
                    },
                    ..Default::default()
                },
                vec![],
            )
            .unwrap();
        if index == 5 && descendant == Some(true) {
            let overflow = f
                .stage
                .create(
                    NodeKind::Button {
                        label: Some("old".into()),
                        listening: true,
                        focus_on_pointer: true,
                        focusable: true,
                    },
                    NodeProps {
                        y: -210.,
                        width: Some(60.),
                        height: Some(40.),
                        ..Default::default()
                    },
                    vec![],
                )
                .unwrap();
            f.stage.add(row, overflow, 0).unwrap();
        }
        f.stage.add(list, row, index).unwrap();
        rows.push(VirtualRow {
            node: row,
            index,
            offset: index as f64 * 42.,
        });
    }
    let props = f.stage.node(list).unwrap().props.clone();
    f.stage
        .update(
            list,
            NodeKind::VirtualList(VirtualListView {
                revision: 1,
                total_height: 4200.,
                total_rows: 100,
                rows: rows.clone().into(),
                navigation: None,
            }),
            props.clone(),
        )
        .unwrap();
    let initial = f.record();
    f.accept(&initial);
    f.ui.set_assets(crate::assets::tests::with_reader(
        Default::default(),
        |wake| {
            let limits = QueueLimits {
                max_requests: 32,
                max_bytes: 768 << 20,
            };
            Box::new(reel_core::test_support::MemoryAssetIo::new(
                limits, limits, wake,
            ))
        },
    ));
    // The host deliberately withholds this new cache row's image completion.
    let waiting = f
        .stage
        .create(
            NodeKind::Image {
                sampling: Default::default(),
                source: "waiting.png".into(),
                fit: reel_ui::properties::ObjectFit::Contain,
                slice: None,
                slice_scale: 1.,
                repeat: [false; 2],
                tile_scale: 1.,
                corner_colors: None,
                corners: None,
                warp: None,
                alpha_layout: Default::default(),
                adjustment: Default::default(),
                slice_center: true,
                source_rect: None,
                origin: Some("retained.aside:8:5".into()),
            },
            NodeProps {
                width: Some(180.),
                height: Some(40.),
                ..Default::default()
            },
            vec![],
        )
        .unwrap();
    f.stage.add(list, waiting, 6).unwrap();
    rows.push(VirtualRow {
        node: waiting,
        index: 6,
        offset: 252.,
    });
    f.stage
        .update(
            list,
            NodeKind::VirtualList(VirtualListView {
                revision: 2,
                total_height: 4200.,
                total_rows: 100,
                rows: rows.into(),
                navigation: None,
            }),
            props,
        )
        .unwrap();
    (f, list, first, waiting)
}

#[test]
fn nested_missing_images_belong_to_the_rows_of_the_resolved_projection() {
    let (mut f, _, _, outer) = fixture();
    let image = f.stage.node(outer).unwrap().clone();
    let inner = f
        .stage
        .create(image.kind, image.props.clone(), vec![])
        .unwrap();
    let list = NodeKind::VirtualList(VirtualListView {
        revision: 1,
        total_rows: 1,
        total_height: 40.,
        rows: Arc::from([VirtualRow {
            node: inner,
            index: 0,
            offset: 0.,
        }]),
        navigation: None,
    });
    f.stage.update(outer, list, image.props.clone()).unwrap();
    f.stage.add(outer, inner, 0).unwrap();
    let mut images = crate::images::Images::new(f.ui.assets());
    let nested = StageView::capture(&f.stage);
    images.request_stage(&nested);
    let nested = nested.resolve_virtual_images(&images).unwrap().unwrap();
    f.stage.update(outer, NodeKind::Stack, image.props).unwrap();
    let flat = StageView::update(&f.stage, Some(&nested));
    images.request_stage(&flat);
    let flat = flat.resolve_virtual_images(&images).unwrap().unwrap();
    let (LayoutImages::Partial(nested), LayoutImages::Partial(flat)) =
        (nested.layout_images, flat.layout_images)
    else {
        panic!("both candidates are missing the same texture")
    };
    assert_eq!(*nested, BTreeSet::from([outer, inner]));
    assert_eq!(*flat, BTreeSet::from([outer]));
}

#[test]
fn current_candidate_checks_old_new_transformed_and_overflowing_rows() {
    for case in [
        "old-row",
        "old-child",
        "moved-row",
        "moved-child",
        "new-row",
        "new-child",
    ] {
        let descendant = match case {
            "old-row" => Some(false),
            "old-child" => Some(true),
            _ => None,
        };
        let (mut f, list, _, waiting) = fixture_with_overflow(descendant);
        let old = f.record();
        f.accept(&old);
        let image = f.stage.node(waiting).unwrap().kind.clone();
        match case {
            "old-row" | "old-child" => {
                let changed = f
                    .stage
                    .nodes()
                    .find_map(|node| {
                        matches!(&node.kind,NodeKind::Button{label:Some(label),..} if label=="old")
                            .then_some(node.id)
                    })
                    .unwrap();
                let mut props = f.stage.node(changed).unwrap().props.clone();
                props.width = Some(60.);
                f.stage
                    .update(
                        changed,
                        NodeKind::Button {
                            label: Some("new".into()),
                            listening: true,
                            focus_on_pointer: true,
                            focusable: true,
                        },
                        props.clone(),
                    )
                    .unwrap();
                let latest = f.record();
                f.accept(&latest);
                assert!(!f.ui.images_block_presentation());
                let widget = f
                    .bridge
                    .root()
                    .get_widget(f.layouts()[&changed].0)
                    .unwrap()
                    .downcast::<SceneWidget>()
                    .unwrap();
                assert!(
                    matches!(&widget.node.kind,NodeKind::Button{label:Some(label),..} if label=="new")
                );
                f.stage.update(changed, image, props).unwrap();
            }
            "moved-row" | "moved-child" => {
                let row = f.stage.node(list).unwrap().children[5];
                if case == "moved-row" {
                    let mut props = f.stage.node(row).unwrap().props.clone();
                    props.y = -210.;
                    props.width = Some(60.);
                    f.stage.update(row, image, props).unwrap();
                } else {
                    let child = f
                        .stage
                        .create(
                            image,
                            NodeProps {
                                y: -210.,
                                width: Some(60.),
                                height: Some(40.),
                                ..Default::default()
                            },
                            vec![],
                        )
                        .unwrap();
                    f.stage.add(row, child, 0).unwrap();
                }
            }
            "new-row" => f.edit(waiting, |props| props.y = -252.),
            "new-child" => {
                let props = f.stage.node(waiting).unwrap().props.clone();
                f.stage.update(waiting, NodeKind::Stack, props).unwrap();
                let child = f
                    .stage
                    .create(
                        image,
                        NodeProps {
                            y: -252.,
                            width: Some(60.),
                            height: Some(40.),
                            ..Default::default()
                        },
                        vec![],
                    )
                    .unwrap();
                f.stage.add(waiting, child, 0).unwrap();
            }
            _ => unreachable!(),
        }
        f.ui.set_stage(&f.stage);
        f.ui.sync(&mut f.bridge, f.widget).unwrap();
        assert!(f.ui.images_block_presentation(), "{case}");
    }
}

#[test]
fn a_shared_image_outside_the_list_blocks_only_inside_the_scroll_clip() {
    // The withheld row is in overscan. Place a sibling using the same path
    // before the list, then after its entire scrollable height.
    for position in [0, 1] {
        let (mut f, _, _, waiting) = fixture();
        let image = f.stage.node(waiting).unwrap().clone();
        let sibling = f.stage.create(image.kind, image.props, vec![]).unwrap();
        f.stage.add(f.root, sibling, position).unwrap();
        f.ui.set_stage(&f.stage);
        f.ui.sync(&mut f.bridge, f.widget).unwrap();

        let ids = f.layouts();
        let geometry = f.bridge.layout_geometry().unwrap();
        let scroll = geometry.get(ids[&f.root].0).unwrap();
        let picture = geometry.get(ids[&sibling].0).unwrap();
        let bounds = (scroll.window_transform.inverse() * picture.window_transform)
            .transform_rect_bbox(picture.size.to_rect());
        let visible = bounds.intersect(scroll.size.to_rect()).area() > 0.;
        assert_eq!(visible, position == 0, "sibling bounds {bounds:?}");
        assert!(f.ui.images_pending());
        assert_eq!(f.ui.images_block_presentation(), visible);
    }
}

#[test]
fn virtual_resources_use_current_content_and_wait_on_scope_unknown_size_and_uncovered_ranges() {
    for case in [
        "unchanged",
        "width",
        "appearance",
        "content",
        "reorder",
        "far",
        "modal",
        "outside",
        "unknown-size",
    ] {
        let (mut f, list, first, waiting) = fixture();
        match case {
            "width" => f.edit(f.root, |props| props.width = Some(120.)),
            "appearance" => f.edit(first, |props| props.background = Some([255, 0, 0, 255])),
            "content" => {
                let props = f.stage.node(first).unwrap().props.clone();
                f.stage
                    .update(
                        first,
                        NodeKind::Text(reel_core::text::Text::parse("new content").unwrap()),
                        props,
                    )
                    .unwrap();
            }
            "reorder" => {
                let node = f.stage.node(list).unwrap();
                let NodeKind::VirtualList(mut view) = node.kind.clone() else {
                    unreachable!()
                };
                let props = node.props.clone();
                let mut rows = view.rows.to_vec();
                let first_id = rows[0].node;
                rows[0].node = rows[1].node;
                rows[1].node = first_id;
                view.rows = rows.into();
                f.stage
                    .update(list, NodeKind::VirtualList(view), props)
                    .unwrap();
            }
            "far" => {
                let node = f.stage.node(f.root).unwrap();
                let mut kind = node.kind.clone();
                if let NodeKind::Scroll { offset, .. } = &mut kind {
                    offset.y = 1000.;
                }
                f.stage.update(f.root, kind, node.props.clone()).unwrap();
            }
            "modal" => f.edit(f.root, |props| props.modal = true),
            "unknown-size" => f.edit(waiting, |props| props.height = None),
            "outside" => {
                let extra = f
                    .stage
                    .create(NodeKind::Stack, NodeProps::default(), vec![])
                    .unwrap();
                f.stage.add(f.root, extra, 1).unwrap();
            }
            _ => {}
        }
        f.ui.set_stage(&f.stage);
        f.ui.sync(&mut f.bridge, f.widget).unwrap();
        assert!(f.ui.images_pending(), "{case}");
        assert_eq!(
            !f.ui.images_block_presentation(),
            matches!(
                case,
                "unchanged" | "width" | "appearance" | "content" | "reorder" | "outside"
            ),
            "{case}"
        );
        if case == "width" {
            let geometry = f.bridge.layout_geometry().unwrap();
            assert_eq!(
                geometry.get(f.layouts()[&first].0).unwrap().size.width,
                112.
            );
        }
    }
}

#[test]
fn hidden_candidate_retires_cache_demand_and_accepts_its_hidden_tree() {
    let (mut f, _, _, _) = fixture();
    let retained = f.record();
    f.accept(&retained);
    // The session host consumes the visible scroll's layout feedback before
    // dispatching input against the next accepted projection.
    assert!(f.ui.take_events().iter().any(
        |event| matches!(event, NodeEvent::Scroll(scroll) if scroll.node == f.root && !scroll.input)
    ));
    f.edit(f.root, |props| props.visible = false);
    let hidden = f.record();
    assert!(hidden.receipt.current);
    assert!(!f.ui.images_pending());
    f.accept(&hidden);
    assert!(f.ui.current_presentation_ready());
    assert!(
        hidden
            .geometry()
            .get(f.layouts()[&f.root].0)
            .unwrap()
            .is_stashed
    );
    assert!(click(&mut f, 20.).is_empty());
    assert!(f.ui.current_presentation_ready());
}

#[test]
fn virtual_image_receipts_cannot_release_new_projection_capture_gate() {
    let (mut f, list, first, waiting) = fixture();
    let retained = f.record();
    assert!(!retained.receipt.current);
    assert!(!f.ui.images_block_presentation());
    f.accept(&retained);
    assert!(!f.ui.current_presentation_ready());
    assert_eq!(
        click(&mut f, 20.),
        vec![first],
        "the accepted unchanged visible row retains its own action"
    );
    f.stage.remove(waiting).unwrap();
    let node = f.stage.node(list).unwrap();
    let props = node.props.clone();
    let NodeKind::VirtualList(mut view) = node.kind.clone() else {
        unreachable!()
    };
    view.rows = view
        .rows
        .iter()
        .filter(|r| r.node != waiting)
        .copied()
        .collect();
    f.stage
        .update(list, NodeKind::VirtualList(view), props)
        .unwrap();
    let older = f.record();
    assert!(older.receipt.current);
    f.edit(first, |props| props.background = Some([20, 40, 60, 255]));
    let newest = f.record();
    f.accept(&older);
    assert!(
        !f.ui.current_presentation_ready(),
        "late old stamp cannot accept the newer candidate"
    );
    f.accept(&newest);
    assert!(f.ui.current_presentation_ready());
}

fn click(f: &mut Fixture, y: f64) -> Vec<NodeId> {
    let mut clicked = Vec::new();
    for down in [true, false] {
        let event = PointerButtonEvent {
            pointer: PointerInfo {
                pointer_id: Some(PointerId::PRIMARY),
                persistent_device_id: None,
                pointer_type: PointerType::Mouse,
            },
            state: PointerState {
                position: reel_ui::dpi::PhysicalPosition::new(20., y),
                ..Default::default()
            },
            button: Some(PointerButton::Primary),
        };
        let result =
            f.ui.handle_pointer(
                &mut f.bridge,
                if down {
                    PointerEvent::Down(event)
                } else {
                    PointerEvent::Up(event)
                },
            )
            .unwrap();
        clicked.extend(result.events.into_iter().filter_map(|e| {
            if let NodeEvent::Click(e) = e {
                Some(e.node)
            } else {
                None
            }
        }));
    }
    clicked
}
