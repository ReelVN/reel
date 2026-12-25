use super::*;
use reel_core::identity::{FrameId, SurfaceEpoch};
use reel_ui::{
    app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
    bridge::{NoticeResult, PresentationNotice, PresentationOutcome, RecordedSource},
    dpi::{PhysicalPosition, PhysicalSize},
};
use std::sync::Arc;

pub(crate) fn session() -> Reading {
    Reading::new(SessionId(42), Epoch(3)).unwrap()
}
pub(crate) fn mount(ui: &Game) -> (PresentationBridge, WidgetId) {
    mount_with_font(ui, None)
}
pub(super) fn mount_with_font(
    ui: &Game,
    font: Option<reel_ui::peniko::Blob<u8>>,
) -> (PresentationBridge, WidgetId) {
    let widget = ui.widget().prepare();
    let id = widget.id();
    let root = RenderRoot::new(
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
    (PresentationBridge::new(root, SurfaceEpoch(1), 4), id)
}
pub(super) fn accept(ui: &mut Game, bridge: &mut PresentationBridge, root: WidgetId, frame: u64) {
    let (source, stamp) = ui.record_view(bridge, root, FrameId(frame)).unwrap();
    assert_eq!(
        bridge.resolve(PresentationNotice::new(
            source.key(),
            SurfaceEpoch(1),
            PresentationOutcome::Accepted(FrameId(frame))
        )),
        NoticeResult::Accepted
    );
    ui.accept_view(bridge, &stamp);
}
pub(super) fn mount_with_test_font(driver: &Game) -> (PresentationBridge, WidgetId) {
    let data = include_bytes!("../../../../tests/fixtures/font-weight/400.ttf").to_vec();
    mount_with_font(driver, Some(data.into()))
}

pub(super) fn drive(driver: &mut Game) {
    for _ in 0..10_000 {
        let progress = driver
            .run_script(
                reel_engine::aside::SliceBudget {
                    instructions: 1,
                    ..Default::default()
                },
                1,
                || 0,
            )
            .unwrap();
        assert_eq!(driver.session.state(), StoryState::Running, "{progress:?}");
        if matches!(progress, Progress::Idle | Progress::Waiting) && !driver.has_runnable_tasks() {
            return;
        }
    }
    panic!("input callback did not settle");
}

pub(super) fn present(
    driver: &mut Game,
    bridge: &mut PresentationBridge,
    root: WidgetId,
    frame: u64,
) -> RecordedSource {
    driver.sync(bridge, root).unwrap();
    present_synced(driver, bridge, root, frame)
}

pub(super) fn present_synced(
    driver: &mut Game,
    bridge: &mut PresentationBridge,
    root: WidgetId,
    frame: u64,
) -> RecordedSource {
    let (recording, receipt) = driver
        .record(bridge, root, FrameId(frame))
        .unwrap()
        .expect("stable frame");
    assert_eq!(
        bridge.resolve(PresentationNotice::new(
            recording.key(),
            SurfaceEpoch(1),
            PresentationOutcome::Accepted(FrameId(frame))
        )),
        NoticeResult::Accepted
    );
    driver.presented_frame(bridge, &receipt, None, 0).unwrap();
    recording
}

#[test]
fn feedback_receipt_permits_controls_but_capture_needs_a_complete_frame() {
    let mut ui = Game::empty(
        session(),
        crate::assets::tests::cwd_assets(Default::default()),
    )
    .unwrap();
    let mut stage = reel_ui::stage::Stage::default();
    let node = stage
        .create(reel_ui::stage::NodeKind::Stack, Default::default(), vec![])
        .unwrap();
    stage.replace(node).unwrap();
    ui.set_stage(&stage);
    let (mut bridge, root) = mount(&ui);
    ui.sync_view(&mut bridge, root).unwrap();
    let (source, mut receipt) = ui.record_view(&mut bridge, root, FrameId(1)).unwrap();
    receipt.current = false;
    assert_eq!(
        bridge.resolve(PresentationNotice::new(
            source.key(),
            SurfaceEpoch(1),
            PresentationOutcome::Accepted(FrameId(1))
        )),
        NoticeResult::Accepted
    );
    assert!(ui.accept_view(&bridge, &receipt));
    assert!(!ui.current_presentation_ready());
    assert!(ui.binding.borrow().control_accepted.is_some());
    accept(&mut ui, &mut bridge, root, 2);
    assert!(ui.current_presentation_ready());
}
pub(crate) fn mouse(kind: &str, point: (f64, f64)) -> PointerEvent {
    let pointer = PointerInfo {
        pointer_id: Some(PointerId::PRIMARY),
        persistent_device_id: None,
        pointer_type: PointerType::Mouse,
    };
    let state = PointerState {
        position: PhysicalPosition::new(point.0, point.1),
        ..Default::default()
    };
    match kind {
        "move" => PointerEvent::Move(PointerUpdate {
            pointer,
            current: state,
            coalesced: vec![],
            predicted: vec![],
        }),
        "down" => PointerEvent::Down(PointerButtonEvent {
            pointer,
            state,
            button: Some(PointerButton::Primary),
        }),
        "up" => PointerEvent::Up(PointerButtonEvent {
            pointer,
            state,
            button: Some(PointerButton::Primary),
        }),
        _ => PointerEvent::Cancel(pointer),
    }
}

fn premature_transaction_projections(nodes: usize) -> usize {
    let code = format!(
        r#"fn main() {{
        let root=stack(); let nodes=[];
        for i in 0..{nodes} {{ let child=stack(width:1,height:1); root.add(child); nodes.append(child); }}
        stage.replace(root);
        let gate=completion(); gate.resolve(); await gate;
        for pass in 1..=4 {{ for node in nodes {{ node.x=pass; node.y=pass; }} }}
        await completion();
    }}"#
    );
    let mut driver = crate::session::Game::from_source(
        session(),
        &code,
        "transaction_projection",
        1,
        "main",
        "en",
        reel_engine::aside::VmLimits::default(),
    )
    .unwrap();
    let (mut bridge, root) = mount(&driver);
    let mut premature = 0;
    let mut settled = false;
    for _ in 0..100_000 {
        driver
            .run_script(
                reel_engine::aside::SliceBudget {
                    instructions: 32,
                    ..Default::default()
                },
                256,
                || 0,
            )
            .unwrap();
        assert!(!matches!(
            driver.session.state(),
            crate::session::StoryState::Faulted(_)
        ));
        let blocked = !driver.session.stage_ready() && !driver.session.virtual_feedback_boundary();
        let before = driver.session.stage().revision();
        driver.sync(&mut bridge, root).unwrap();
        premature += usize::from(blocked && driver.session.stage().revision() != before);
        if driver.session.stage_ready() && !driver.has_runnable_tasks() {
            let stage = driver.session.stage();
            let Some(root) = stage.root() else {
                continue;
            };
            let children = &stage.node(root).unwrap().children;
            if children.len() == nodes
                && children.iter().all(|id| {
                    let props = &stage.node(*id).unwrap().props;
                    props.x == 4. && props.y == 4.
                })
            {
                settled = true;
                break;
            }
        }
    }
    assert!(settled, "complete transaction was not published");
    premature
}

#[test]
fn unfinished_script_transactions_defer_property_projection() {
    assert_eq!(premature_transaction_projections(16), 0);
}
