use super::*;
mod cursor;
mod flow;
mod scroll_bounce;
use crate::session::Game;
use reel_core::identity::{FrameId, SurfaceEpoch};
use reel_engine::{Epoch, Reading, SessionId};
use reel_ui::{
    app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
    bridge::{
        NoticeResult, PresentationBridge, PresentationNotice, PresentationOutcome, RecordedSource,
    },
    dpi::PhysicalSize,
    kurbo::{Affine, Rect},
    stage::NodeProps,
};
use std::sync::Arc;

struct Fixture {
    ui: Game,
    bridge: PresentationBridge,
    widget: WidgetId,
    stage: Stage,
    root: NodeId,
    red: NodeId,
    blue: NodeId,
    frame: u64,
}

fn virtual_fixture(total: usize) -> (Fixture, NodeId, NodeId) {
    virtual_fixture_with_font(total, None)
}
fn virtual_fixture_with_font(
    total: usize,
    font: Option<reel_ui::peniko::Blob<u8>>,
) -> (Fixture, NodeId, NodeId) {
    use reel_ui::stage::{VirtualListView, VirtualRow};
    let mut f = Fixture::new(font);
    let mut stage = Stage::default();
    let row = stage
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
    let list = stage
        .create(
            NodeKind::VirtualList(VirtualListView {
                revision: 1,
                total_height: total as f64 * 42.,
                total_rows: total,
                rows: Arc::from([VirtualRow {
                    node: row,
                    index: 0,
                    offset: 0.,
                }]),
                navigation: None,
            }),
            NodeProps {
                padding: 4.,
                gap: 2.,
                ..Default::default()
            },
            vec![row],
        )
        .unwrap();
    let scroll = stage
        .create(
            NodeKind::Scroll {
                overscroll: Default::default(),
                axis: ScrollAxis::Vertical,
                follow_end: false,
                snap_y: None,
                align: reel_ui::widgets::ScrollAlign::Start,
                offset: Vec2::ZERO,
            },
            NodeProps {
                width: Some(200.),
                height: Some(100.),
                ..Default::default()
            },
            vec![list],
        )
        .unwrap();
    stage.replace(scroll).unwrap();
    f.stage = stage;
    f.root = scroll;
    (f, list, row)
}

impl Fixture {
    fn new(font: Option<reel_ui::peniko::Blob<u8>>) -> Self {
        Self::with_canvas(font, None)
    }
    fn with_canvas(font: Option<reel_ui::peniko::Blob<u8>>, canvas: Option<[u32; 2]>) -> Self {
        let mut stage = Stage::default();
        let red = stage
            .create(
                NodeKind::Stack,
                NodeProps {
                    x: 30.,
                    y: 20.,
                    width: Some(60.),
                    height: Some(30.),
                    background: Some([255, 0, 0, 255]),
                    ..Default::default()
                },
                vec![],
            )
            .unwrap();
        let blue = stage
            .create(
                NodeKind::Text("Stable caption".into()),
                NodeProps {
                    x: 80.,
                    y: 40.,
                    width: Some(60.),
                    height: Some(60.),
                    background: Some([0, 0, 255, 255]),
                    ..Default::default()
                },
                vec![],
            )
            .unwrap();
        let root = stage
            .create(
                NodeKind::Stack,
                NodeProps {
                    x: 200.,
                    y: 100.,
                    width: Some(100.),
                    height: Some(80.),
                    rotation: 90.,
                    scale_x: 2.,
                    anchor_x: 0.5,
                    anchor_y: 0.5,
                    clip: true,
                    ..Default::default()
                },
                vec![red, blue],
            )
            .unwrap();
        stage.replace(root).unwrap();
        let mut ui = Game::empty(
            Reading::new(SessionId(1), Epoch(1)).unwrap(),
            crate::assets::tests::cwd_assets(Default::default()),
        )
        .unwrap();
        ui.set_stage(&stage);
        let widget = ui.widget().prepare();
        let id = widget.id();
        let widget = if let Some(size) = canvas {
            reel_ui::core::NewWidget::new(reel_ui::widgets::Canvas::new(widget, size)).erased()
        } else {
            widget.erased()
        };
        let root_widget = RenderRoot::new(
            widget,
            |_| {},
            RenderRootOptions {
                default_properties: Arc::new(DefaultProperties::new()),
                use_system_fonts: false,
                size_policy: WindowSizePolicy::User,
                size: PhysicalSize::new(640, 420),
                scale_factor: 1.,
                default_font: font,
            },
        );
        let bridge = PresentationBridge::new(root_widget, SurfaceEpoch(1), 4);
        Self {
            ui,
            bridge,
            widget: id,
            stage,
            root,
            red,
            blue,
            frame: 0,
        }
    }
    fn edit(&mut self, id: NodeId, edit: impl FnOnce(&mut NodeProps)) {
        let node = self.stage.node(id).unwrap();
        let mut props = node.props.clone();
        edit(&mut props);
        self.stage.update(id, node.kind.clone(), props).unwrap();
    }
    fn record(&mut self) -> TestFrame {
        self.ui.set_stage(&self.stage);
        self.ui.sync_view(&mut self.bridge, self.widget).unwrap();
        self.frame += 1;
        let (source, receipt) = self
            .ui
            .record_view(&mut self.bridge, self.widget, FrameId(self.frame))
            .unwrap();
        TestFrame { source, receipt }
    }
    fn accept(&mut self, source: &TestFrame) {
        assert_eq!(
            self.bridge.resolve(PresentationNotice::new(
                source.key(),
                SurfaceEpoch(1),
                PresentationOutcome::Accepted(source.key().frame_id())
            )),
            NoticeResult::Accepted
        );
        self.ui.accept_view(&self.bridge, &source.receipt);
    }
    fn widgets(&self) -> BTreeMap<NodeId, WidgetId> {
        let id = Game::stage_widget(&self.bridge, self.widget).unwrap();
        self.bridge
            .root()
            .get_widget(id)
            .unwrap()
            .downcast::<StageWidget>()
            .unwrap()
            .nodes
            .clone()
    }
}
fn affine(actual: Affine, expected: [f64; 6]) {
    assert!(
        actual
            .as_coeffs()
            .into_iter()
            .zip(expected)
            .all(|(a, b)| (a - b).abs() < 1e-9),
        "actual={actual:?}, expected={expected:?}"
    );
}

#[test]
fn animation_updates_hit_geometry_without_copying_distant_siblings() {
    let mut f = Fixture::new(None);
    let mut last = f.blue;
    for x in 0..64 {
        last = f
            .stage
            .create(
                NodeKind::Stack,
                NodeProps {
                    width: Some(4.),
                    height: Some(4.),
                    x: x as f64 * 5.,
                    ..Default::default()
                },
                vec![],
            )
            .unwrap();
        f.stage.add(f.root, last, x + 2).unwrap();
    }
    let first = f.record();
    f.accept(&first);
    let ids = f.widgets();
    let moving = ids[&f.red];
    let fixed = ids[&last];
    let old = first.geometry().get(moving).unwrap();
    f.edit(f.red, |p| p.x += 20.);
    let candidate = f.record();
    let new = candidate.geometry().get(moving).unwrap();
    assert_eq!(new.bounding_box.y0 - old.bounding_box.y0, 40.);
    assert!(std::ptr::eq(
        first.geometry().get(fixed).unwrap(),
        candidate.geometry().get(fixed).unwrap()
    ));
    assert_eq!(
        f.bridge
            .accepted_geometry(&first.key())
            .unwrap()
            .get(moving),
        Some(old)
    );
    f.accept(&candidate);
    assert_eq!(
        f.bridge
            .accepted_geometry(&candidate.key())
            .unwrap()
            .get(moving),
        Some(new)
    );
    f.edit(f.red, |p| p.opacity = 0.5);
    let faded = f.record();
    assert!(std::ptr::eq(faded.geometry().get(moving).unwrap(), new));
}

#[test]
fn custom_slider_thumb_matches_pointer_travel() {
    let mut f = Fixture::new(None);
    let mut stage = Stage::default();
    let track = stage
        .create(NodeKind::Stack, NodeProps::default(), vec![])
        .unwrap();
    let thumb = stage
        .create(
            NodeKind::Stack,
            NodeProps {
                y: 4.,
                height: Some(20.),
                ..Default::default()
            },
            vec![],
        )
        .unwrap();
    let range = reel_ui::widgets::SliderRange::new(0., 1., None).unwrap();
    let kind = |value| NodeKind::Slider {
        range,
        value,
        listening: true,
        art: reel_ui::stage::SliderArt {
            track: Some(track),
            thumb: Some(thumb),
            thumb_width: 40.,
        },
    };
    let props = NodeProps {
        x: 20.,
        y: 10.,
        width: Some(200.),
        height: Some(30.),
        ..Default::default()
    };
    let slider = stage
        .create(kind(0.25), props.clone(), vec![track, thumb])
        .unwrap();
    let root = stage
        .create(NodeKind::Stack, NodeProps::default(), vec![slider])
        .unwrap();
    stage.replace(root).unwrap();
    f.stage = stage;
    f.root = root;
    let first = f.record();
    f.accept(&first);
    let layouts = f.widgets();
    let track_geometry = first.geometry().get(layouts[&track]).unwrap();
    assert_eq!(track_geometry.size, Size::new(200., 30.));
    let thumb_geometry = first.geometry().get(layouts[&thumb]).unwrap();
    assert_eq!(thumb_geometry.size, Size::new(40., 20.));
    assert_eq!(
        thumb_geometry.window_transform.translation(),
        Vec2::new(60., 14.)
    );

    let event = cursor::pointer(PointerType::Mouse, (200., 20.), Some(true));
    let result = f.ui.route_pointer(&mut f.bridge, event).unwrap();
    assert!(
        result
            .events
            .iter()
            .any(|event| matches!(event, NodeEvent::Change(NodeChange {
        node, value: ControlValue::Number(value), ..
    }) if *node == slider && *value == 1.))
    );
    f.stage.update(slider, kind(1.), props).unwrap();
    let end = f.record();
    f.accept(&end);
    assert_eq!(f.widgets(), layouts);
    assert_eq!(
        end.geometry()
            .get(layouts[&thumb])
            .unwrap()
            .window_transform
            .translation(),
        Vec2::new(180., 14.)
    );
}

mod virtual_scroll_cost;

struct TestFrame {
    source: RecordedSource,
    receipt: crate::session::RecordedProjection,
}
impl std::ops::Deref for TestFrame {
    type Target = RecordedSource;
    fn deref(&self) -> &Self::Target {
        &self.source
    }
}

mod virtual_list;

mod composition;
