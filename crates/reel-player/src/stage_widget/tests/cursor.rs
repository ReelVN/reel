use super::*;
use reel_ui::dpi::PhysicalPosition;
use std::{cell::RefCell, rc::Rc};

fn topmost_cursor(frame: &TestFrame) -> Option<WidgetId> {
    let geometry = frame.geometry();
    let mut painter = geometry.get(frame.plan().layers.last()?.widget_id)?;
    loop {
        if painter.is_cursor {
            return Some(painter.id);
        }
        painter = &geometry[painter.parent?];
    }
}

pub(super) fn pointer(kind: PointerType, position: (f64, f64), down: Option<bool>) -> PointerEvent {
    let pointer = PointerInfo {
        pointer_id: Some(PointerId::PRIMARY),
        persistent_device_id: None,
        pointer_type: kind,
    };
    let state = PointerState {
        position: PhysicalPosition::new(position.0, position.1),
        ..Default::default()
    };
    if let Some(down) = down {
        let event = PointerButtonEvent {
            pointer,
            state,
            button: (kind == PointerType::Mouse).then_some(PointerButton::Primary),
        };
        if down {
            PointerEvent::Down(event)
        } else {
            PointerEvent::Up(event)
        }
    } else {
        PointerEvent::Move(PointerUpdate {
            pointer,
            current: state,
            coalesced: vec![],
            predicted: vec![],
        })
    }
}

fn fixture() -> (Fixture, NodeId, NodeId, NodeId, Rc<RefCell<Vec<bool>>>) {
    let mut f = Fixture::new(None);
    let mut stage = Stage::default();
    let picture = stage
        .create(
            NodeKind::Button {
                label: None,
                listening: true,
                focus_on_pointer: true,
                focusable: true,
            },
            NodeProps {
                width: Some(70.),
                height: Some(70.),
                anchor_x: 0.5,
                anchor_y: 0.5,
                background: Some(reel_ui::stage::StageBackground::Solid([255, 0, 0, 255])),
                modal: true,
                decorated: false,
                ..Default::default()
            },
            vec![],
        )
        .unwrap();
    let cursor = stage
        .create(
            NodeKind::Cursor,
            NodeProps {
                x: 3.,
                y: 4.,
                width: Some(70.),
                height: Some(70.),
                ..Default::default()
            },
            vec![picture],
        )
        .unwrap();
    let owner = stage
        .create(
            NodeKind::Button {
                label: None,
                listening: true,
                focus_on_pointer: true,
                focusable: true,
            },
            NodeProps {
                x: 100.,
                y: 80.,
                width: Some(100.),
                height: Some(50.),
                scale_x: 2.,
                scale_y: 2.,
                clip: true,
                opacity: 0.25,
                decorated: false,
                ..Default::default()
            },
            vec![cursor],
        )
        .unwrap();
    let foreground = stage
        .create(
            NodeKind::Stack,
            NodeProps {
                width: Some(640.),
                height: Some(420.),
                background: Some(reel_ui::stage::StageBackground::Solid([0, 0, 255, 255])),
                ..Default::default()
            },
            vec![],
        )
        .unwrap();
    let root = stage
        .create(
            NodeKind::Stack,
            NodeProps {
                width: Some(640.),
                height: Some(420.),
                ..Default::default()
            },
            vec![owner, foreground],
        )
        .unwrap();
    stage.replace(root).unwrap();
    f.stage = stage;
    f.root = root;
    f.red = picture;
    f.blue = owner;
    f.ui.set_stage(&f.stage);
    let widget = f.ui.widget().prepare();
    f.widget = widget.id();
    let visibility = Rc::new(RefCell::new(Vec::new()));
    let seen = visibility.clone();
    f.bridge = PresentationBridge::new(
        RenderRoot::new(
            widget,
            move |signal| {
                if let reel_ui::app::RenderRootSignal::SetCursorVisible(value) = signal {
                    seen.borrow_mut().push(value);
                }
            },
            RenderRootOptions {
                default_properties: Arc::new(DefaultProperties::new()),
                use_system_fonts: false,
                size_policy: WindowSizePolicy::User,
                size: PhysicalSize::new(640, 420),
                scale_factor: 1.,
                default_font: None,
            },
        ),
        SurfaceEpoch(1),
        4,
    );
    (f, owner, cursor, picture, visibility)
}

#[test]
fn cursor_uses_window_geometry_topmost_paint_and_excludes_subtree_input() {
    let (mut f, owner, cursor, picture, visibility) = fixture();
    let initial = f.record();
    f.accept(&initial);
    drop(initial);
    f.ui.route_pointer(
        &mut f.bridge,
        pointer(PointerType::Mouse, (110., 90.), None),
    )
    .unwrap();
    let frame = f.record();
    f.accept(&frame);
    let ids = f.widgets();
    assert_eq!(topmost_cursor(&frame), Some(ids[&cursor]));
    affine(
        frame
            .geometry()
            .get(ids[&picture])
            .unwrap()
            .window_transform,
        [1., 0., 0., 1., 78., 59.],
    );
    assert_eq!(visibility.borrow().as_slice(), &[false]);
    assert_eq!(
        frame.geometry().modal_scope(),
        None,
        "cursor descendants cannot create input scopes"
    );
    f.ui.route_text(
        &mut f.bridge,
        TextEvent::key_down(keyboard::Key::Named(keyboard::NamedKey::Tab)),
    )
    .unwrap();
    assert_eq!(f.bridge.root().focused_widget(), Some(ids[&owner]));
    f.ui.route_text(
        &mut f.bridge,
        TextEvent::key_down(keyboard::Key::Named(keyboard::NamedKey::Tab)),
    )
    .unwrap();
    assert_eq!(
        f.bridge.root().focused_widget(),
        Some(ids[&owner]),
        "cursor children are excluded from Tab traversal"
    );
    let before = f.widgets();
    for i in 0..100 {
        f.ui.route_pointer(
            &mut f.bridge,
            pointer(PointerType::Mouse, (110. + f64::from(i % 20), 90.), None),
        )
        .unwrap();
        let next = f.record();
        f.accept(&next);
    }
    assert_eq!(
        f.widgets(),
        before,
        "mouse motion does not relayout the scene or cursor"
    );
    f.ui.route_pointer(
        &mut f.bridge,
        pointer(PointerType::Mouse, (110., 90.), Some(true)),
    )
    .unwrap();
    f.ui.route_pointer(
        &mut f.bridge,
        pointer(PointerType::Mouse, (400., 300.), None),
    )
    .unwrap();
    let captured = f.record();
    f.accept(&captured);
    assert_eq!(
        topmost_cursor(&captured),
        Some(ids[&cursor]),
        "captured owner keeps its cursor outside its bounds"
    );
    f.ui.route_pointer(
        &mut f.bridge,
        pointer(PointerType::Mouse, (400., 300.), Some(false)),
    )
    .unwrap();
    assert_eq!(visibility.borrow().last(), Some(&true));
}

#[test]
fn cursor_modal_focus_loss_and_cleared_presentation_withdraw_without_stale_revival() {
    let (mut f, _, cursor, _, visibility) = fixture();
    let initial = f.record();
    f.accept(&initial);
    drop(initial);
    f.ui.route_pointer(
        &mut f.bridge,
        pointer(PointerType::Mouse, (110., 90.), None),
    )
    .unwrap();
    let old = f.record();
    f.accept(&old);
    f.ui.route_text(&mut f.bridge, TextEvent::WindowFocusChange(false))
        .unwrap();
    assert_eq!(visibility.borrow().last(), Some(&true));
    f.ui.route_text(&mut f.bridge, TextEvent::WindowFocusChange(true))
        .unwrap();
    assert_eq!(visibility.borrow().last(), Some(&true));
    f.ui.route_pointer(
        &mut f.bridge,
        pointer(PointerType::Mouse, (110., 90.), None),
    )
    .unwrap();
    let modal = f
        .stage
        .create(
            NodeKind::Stack,
            NodeProps {
                width: Some(640.),
                height: Some(420.),
                modal: true,
                ..Default::default()
            },
            vec![],
        )
        .unwrap();
    f.stage.add(f.root, modal, 2).unwrap();
    let next = f.record();
    f.accept(&next);
    drop(next);
    assert_eq!(visibility.borrow().last(), Some(&true));
    f.stage.remove(modal).unwrap();
    let next = f.record();
    f.accept(&next);
    drop(next);
    f.ui.route_pointer(
        &mut f.bridge,
        pointer(PointerType::Mouse, (110., 90.), None),
    )
    .unwrap();
    assert_eq!(visibility.borrow().last(), Some(&false));
    f.bridge.clear();
    assert_eq!(visibility.borrow().last(), Some(&true));
    let next = f.record();
    f.accept(&next);
    assert_ne!(topmost_cursor(&next), Some(f.widgets()[&cursor]));
    assert_eq!(
        visibility.borrow().last(),
        Some(&true),
        "accepting a frame is not new mouse input"
    );
    assert_ne!(
        f.bridge.resolve(PresentationNotice::new(
            old.key(),
            SurfaceEpoch(1),
            PresentationOutcome::Accepted(old.key().frame_id())
        )),
        NoticeResult::Accepted
    );
}

#[test]
fn pointer_coordinates_round_trip_accepted_canvas_fit_and_dpi() {
    let (mut f, owner, _, _, _) = fixture();
    let widget = f.ui.widget().prepare();
    f.widget = widget.id();
    let canvas = reel_ui::widgets::Canvas::new(widget, [320, 180]).prepare();
    let canvas_id = canvas.id();
    f.bridge = PresentationBridge::new(
        RenderRoot::new(
            canvas,
            |_| {},
            RenderRootOptions {
                default_properties: Arc::new(DefaultProperties::new()),
                use_system_fonts: false,
                size_policy: WindowSizePolicy::User,
                size: PhysicalSize::new(1280, 960),
                scale_factor: 2.,
                default_font: None,
            },
        ),
        SurfaceEpoch(1),
        4,
    );
    let initial = f.record();
    f.accept(&initial);
    // 640x480 logical viewport: 2x canvas fit with 60px top letterbox.
    // Physical mouse (440,480) -> window (220,240) -> stage (110,90).
    f.ui.route_pointer(
        &mut f.bridge,
        pointer(PointerType::Mouse, (440., 480.), None),
    )
    .unwrap();
    assert_eq!(
        f.ui.pointer_position(&f.bridge, f.widget),
        Some([110., 90.])
    );
    let destination =
        f.ui.pointer_destination(&f.bridge, f.widget, owner, [150., 100.])
            .unwrap();
    assert_eq!(destination, [300., 260.]);
    f.ui.route_pointer(
        &mut f.bridge,
        pointer(
            PointerType::Mouse,
            (destination[0] * 2., destination[1] * 2.),
            None,
        ),
    )
    .unwrap();
    assert_eq!(
        f.ui.pointer_position(&f.bridge, f.widget),
        Some([150., 100.])
    );
    // An unaccepted layout must not replace the coordinate system under input.
    f.bridge.edit_widget(canvas_id, |mut widget| {
        reel_ui::widgets::Canvas::set_size(&mut widget.downcast(), Some([640, 360]));
    });
    let resized = f.record();
    assert_eq!(
        f.ui.pointer_position(&f.bridge, f.widget),
        Some([150., 100.])
    );
    assert_eq!(
        f.ui.pointer_destination(&f.bridge, f.widget, owner, [150., 100.]),
        Some([300., 260.])
    );
    f.accept(&resized);
    assert_eq!(
        f.ui.pointer_position(&f.bridge, f.widget),
        Some([300., 200.])
    );
    assert_eq!(
        f.ui.pointer_destination(&f.bridge, f.widget, owner, [150., 100.]),
        Some([150., 160.])
    );
}
