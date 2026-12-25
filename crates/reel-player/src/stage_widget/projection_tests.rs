use super::*;
use reel_ui::{
    app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
    dpi::{PhysicalPosition, PhysicalSize},
};

fn mount(view: &StageView) -> (RenderRoot, WidgetId) {
    let widget = StageWidget::new(Some(view)).prepare();
    let id = widget.id();
    (
        RenderRoot::new(
            widget,
            |_| {},
            RenderRootOptions {
                default_properties: Arc::new(DefaultProperties::new()),
                use_system_fonts: false,
                size_policy: WindowSizePolicy::User,
                size: PhysicalSize::new(640, 420),
                scale_factor: 1.,
                default_font: None,
            },
        ),
        id,
    )
}
fn sync(root: &mut RenderRoot, id: WidgetId, view: &StageView) {
    root.edit_widget(id, |mut widget| {
        StageWidget::sync(&mut widget.downcast::<StageWidget>(), view)
    });
}
fn scene(root: &RenderRoot, id: WidgetId) -> WidgetRef<'_, SceneWidget> {
    let stage = root
        .get_widget(id)
        .unwrap()
        .downcast::<StageWidget>()
        .unwrap();
    root.get_widget(stage.root.as_ref().unwrap().id())
        .unwrap()
        .downcast::<SceneWidget>()
        .unwrap()
}
fn scroll(offset: f64) -> NodeKind {
    NodeKind::Scroll {
        overscroll: Default::default(),
        axis: ScrollAxis::Vertical,
        follow_end: false,
        snap_y: None,
        align: reel_ui::widgets::ScrollAlign::Start,
        offset: Vec2::new(0., offset),
    }
}

#[test]
fn virtual_feedback_keeps_committed_topology_and_input_ownership() {
    let mut stage = Stage::default();
    let child = stage
        .create(
            NodeKind::Column(Default::default()),
            NodeProps::default(),
            vec![],
        )
        .unwrap();
    let root = stage
        .create(scroll(0.), NodeProps::default(), vec![child])
        .unwrap();
    stage.replace(root).unwrap();
    let view = StageView::capture(&stage);
    stage
        .update(root, scroll(25.), NodeProps::default())
        .unwrap();
    let mut props = stage.node(child).unwrap().props.clone();
    props.y = 15.;
    props.opacity = 0.75;
    stage
        .update(child, NodeKind::Column(Default::default()), props.clone())
        .unwrap();
    assert!(view.permits_feedback(&stage));
    for field in 0..3 {
        let mut changed = props.clone();
        match field {
            0 => changed.visible = false,
            1 => changed.enabled = false,
            _ => changed.modal = true,
        }
        stage
            .update(child, NodeKind::Column(Default::default()), changed)
            .unwrap();
        assert!(!view.permits_feedback(&stage));
    }
    stage
        .update(child, NodeKind::Row(Default::default()), props)
        .unwrap();
    assert!(!view.permits_feedback(&stage));
}

#[test]
fn replacement_stage_with_matching_ids_and_revisions_replaces_widgets() {
    fn stage(kind: NodeKind) -> Stage {
        let mut stage = Stage::default();
        let id = stage
            .create(
                kind,
                NodeProps {
                    width: Some(100.),
                    height: Some(40.),
                    ..Default::default()
                },
                vec![],
            )
            .unwrap();
        stage.replace(id).unwrap();
        stage
    }
    let first = stage(NodeKind::Button {
        label: Some("same".into()),
        listening: true,
        focus_on_pointer: true,
        focusable: true,
    });
    let second = stage(NodeKind::Button {
        label: Some("same".into()),
        listening: true,
        focus_on_pointer: true,
        focusable: true,
    });
    assert_eq!(
        (first.root(), first.revision()),
        (second.root(), second.revision())
    );
    let a = StageView::capture(&first);
    let b = StageView::update(&second, Some(&a));
    assert!(!a.matches(&second));
    assert!(!Arc::ptr_eq(
        a.root.as_ref().unwrap(),
        b.root.as_ref().unwrap()
    ));
    let (mut root, widget) = mount(&a);
    let old = scene(&root, widget).id();
    sync(&mut root, widget, &b);
    assert_ne!(scene(&root, widget).id(), old);
    let third = stage(NodeKind::Slider {
        range: reel_ui::widgets::SliderRange::new(0., 1., None).unwrap(),
        value: 0.5,
        listening: true,
        art: Default::default(),
    });
    let c = StageView::update(&third, Some(&b));
    sync(&mut root, widget, &c);
    assert!(scene(&root, widget).slider.is_some());
}

#[test]
fn optimistic_control_proposal_is_reconciled_through_unchanged_ancestors() {
    let mut stage = Stage::default();
    let control = stage
        .create(
            NodeKind::Toggle {
                label: None,
                value: false,
                listening: true,
                appearance: reel_ui::stage::ToggleAppearance::Checkbox,
            },
            NodeProps {
                width: Some(100.),
                height: Some(40.),
                ..Default::default()
            },
            vec![],
        )
        .unwrap();
    let inner = stage
        .create(NodeKind::Stack, NodeProps::default(), vec![control])
        .unwrap();
    let outer = stage
        .create(NodeKind::Stack, NodeProps::default(), vec![inner])
        .unwrap();
    stage.replace(outer).unwrap();
    let view = StageView::capture(&stage);
    let (mut root, widget) = mount(&view);
    let control_id = {
        let outer = scene(&root, widget);
        let inner = root
            .get_widget(outer.children[0].1.id())
            .unwrap()
            .downcast::<SceneWidget>()
            .unwrap();
        inner.children[0].1.id()
    };
    for down in [true, false] {
        let event = PointerButtonEvent {
            pointer: PointerInfo {
                pointer_id: Some(PointerId::PRIMARY),
                persistent_device_id: None,
                pointer_type: PointerType::Mouse,
            },
            state: PointerState {
                position: PhysicalPosition::new(20., 20.),
                ..Default::default()
            },
            button: Some(PointerButton::Primary),
        };
        root.handle_pointer_event(if down {
            PointerEvent::Down(event)
        } else {
            PointerEvent::Up(event)
        });
    }
    assert!(matches!(
        root.get_widget(control_id)
            .unwrap()
            .downcast::<SceneWidget>()
            .unwrap()
            .node
            .kind,
        NodeKind::Toggle { value: true, .. }
    ));
    assert!(
        scene(&root, widget).sync_dirty,
        "proposal bubbles to unchanged ancestors"
    );
    sync(&mut root, widget, &view);
    assert!(matches!(
        root.get_widget(control_id)
            .unwrap()
            .downcast::<SceneWidget>()
            .unwrap()
            .node
            .kind,
        NodeKind::Toggle { value: false, .. }
    ));
    assert!(!scene(&root, widget).sync_dirty);
    assert!(
        matches!(
            view.root.as_ref().unwrap().children[0].children[0]
                .node
                .kind,
            NodeKind::Toggle { value: false, .. }
        ),
        "optimistic edits must not mutate shared projections"
    );
}
