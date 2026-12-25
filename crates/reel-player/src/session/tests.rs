use super::*;
use reel_core::identity::{FrameId, SurfaceEpoch};
use reel_ui::{
    app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
    bridge::{BridgeLimits, NoticeResult, PresentationNotice, PresentationOutcome},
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
    (
        PresentationBridge::new(
            root,
            SurfaceEpoch(1),
            BridgeLimits {
                geometry: reel_ui::app::GeometryLimits { max_bytes: 1 << 20 },
                max_candidates: 4,
                max_bridge_bytes: 64 << 10,
                max_snapshot_bytes: 8 << 20,
            },
        )
        .unwrap(),
        id,
    )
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
#[test]
fn restart_can_wait_for_an_empty_stage_before_building_its_root() {
    let mut game = Game::from_source(
        session(),
        "fn main() { stage.replace(stack(width:40,height:30)); await stage.presented(); game.start(next); }
         fn next() { await stage.presented(); stage.replace(stack(width:90)); }",
        "first_frame", 1, "main", "en", Default::default(),
    ).unwrap();
    let (mut bridge, root) = mount(&game);
    assert!(
        game.record(&mut bridge, root, FrameId(1))
            .unwrap()
            .is_none()
    );
    for n in 1..=2 {
        for _ in 0..1000 {
            game.tick(Default::default(), || 0).unwrap();
            game.sync(&mut bridge, root).unwrap();
            if game.session.reader().identity().epoch == Epoch(2 + n)
                && game.session.presentation_request() != 0
                && game.initial_frame_ready()
            {
                break;
            }
        }
        let stage = game.session.stage();
        assert_eq!(
            stage
                .root()
                .and_then(|id| stage.node(id).unwrap().props.width),
            (n == 1).then_some(40.)
        );
        let id = FrameId(n);
        let (source, receipt) = game.record(&mut bridge, root, id).unwrap().unwrap();
        assert_ne!(receipt.stamp.presentation_request, 0);
        assert_eq!(
            bridge.resolve(PresentationNotice::new(
                source.key(),
                SurfaceEpoch(1),
                PresentationOutcome::Accepted(id)
            )),
            NoticeResult::Accepted
        );
        game.presented_frame(&bridge, &receipt, None, 0).unwrap();
        assert!(game.needs_tick());
    }
    for _ in 0..1000 {
        game.tick(Default::default(), || 0).unwrap();
        if game.session.stage().root().is_some() {
            break;
        }
    }
    let stage = game.session.stage();
    assert_eq!(
        stage.node(stage.root().unwrap()).unwrap().props.width,
        Some(90.)
    );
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
#[test]
fn author_scene_renders_edits_original_nodes_and_keeps_final_picture() {
    use crate::session::{Game, Progress, StoryState};
    use reel_core::budget::{BudgetCategory, BudgetPool, OwnedBytes, QueueLimits};
    use reel_core::identity::{AssetKey, ContentVersion, ResourceVersion};
    use reel_engine::aside::{SliceBudget, VmLimits};
    use reel_ui::frame::{BuildLimits, FrameBuild, FrameDraw, FrameInfo, FrameOp, StepBudget};
    use reel_ui::resources::{ResourceHandle, ResourceRegistry};

    fn labels(widget: WidgetRef<'_, dyn Widget>, out: &mut Vec<(WidgetId, String)>) {
        if let Some(label) = widget.downcast::<Label>() {
            out.push((widget.id(), label.text().to_string()));
        }
        for child in widget.children() {
            labels(child, out);
        }
    }
    fn present(
        driver: &mut Game,
        bridge: &mut PresentationBridge,
        root: WidgetId,
        frame: u64,
        resources: (&ResourceRegistry, &[ResourceHandle]),
    ) -> Vec<(WidgetId, String)> {
        driver.sync(bridge, root).unwrap();
        let (source, receipt) = driver
            .record(bridge, root, FrameId(frame))
            .unwrap()
            .expect("settled frame");
        let key = source.key();

        let pool = BudgetPool::new(
            BudgetCategory::CpuOutput,
            QueueLimits {
                max_requests: 16,
                max_bytes: 32 << 20,
            },
        );
        let mut build = FrameBuild::new(
            source,
            resources.0.freeze(resources.1, &pool).unwrap(),
            FrameInfo {
                logical_size: [640., 420.],
                physical_size: [640, 420],
            },
            BuildLimits { max_bytes: 8 << 20 },
            &pool,
        )
        .unwrap();
        while !build
            .step(StepBudget {
                max_commands: 64,
                max_units: 8192,
                max_bytes: 64 << 10,
            })
            .unwrap()
            .complete
        {}
        let frame = build.finish().unwrap();
        assert!(frame.commands().iter().any(|command| matches!(&command.op,
                FrameOp::Draw(FrameDraw::GlyphRun(run)) if run.font_size == 40. && !run.glyphs.is_empty() && run.glyphs.iter().all(|glyph| glyph.id != 0)
            )), "the Chinese title must produce glyphs from the fixture font");
        assert!(frame.commands().iter().any(
            |command| matches!(&command.op, FrameOp::PushGroup(group) if group.composite.alpha < 1.)
        ));
        assert_eq!(
            bridge.resolve(PresentationNotice::new(
                key,
                SurfaceEpoch(1),
                PresentationOutcome::Accepted(frame.frame_id())
            )),
            NoticeResult::Accepted
        );
        driver.presented_frame(bridge, &receipt, None, 0).unwrap();
        let root_widget = bridge
            .root()
            .get_widget(root)
            .unwrap()
            .downcast::<SessionWidget>()
            .unwrap();
        let mut output = Vec::new();
        labels(
            bridge.root().get_widget(root_widget.stage).unwrap(),
            &mut output,
        );
        output
    }
    fn advance(
        driver: &mut Game,
        bridge: &mut PresentationBridge,
        root: WidgetId,
        frame: &mut u64,
        resources: (&ResourceRegistry, &[ResourceHandle]),
    ) {
        for _ in 0..2 {
            let widget = bridge
                .root()
                .get_widget(root)
                .unwrap()
                .downcast::<SessionWidget>()
                .unwrap();
            let point = widget.viewport.to_rect().center();
            for kind in ["move", "down", "up"] {
                driver
                    .handle_pointer(bridge, mouse(kind, (point.x, point.y)))
                    .unwrap();
            }
            *frame += 1;
            present(driver, bridge, root, *frame, resources);
        }
    }
    fn run_to_wait(driver: &mut Game) {
        for _ in 0..10_000 {
            match driver
                .run_script(SliceBudget::default(), 256, || 0)
                .unwrap()
            {
                Progress::Finished => return,
                Progress::Faulted(_) => {
                    panic!("script fault: {:?}", driver.session.fault().unwrap())
                }
                _ => {}
            }
            if driver.session.stage_ready() && !driver.has_runnable_tasks() {
                return;
            }
        }
        panic!("author example did not yield");
    }
    let mut driver = Game::from_source(
        session(),
        include_str!("../../../reel-engine/tests/fixtures/scripts/author_stage.aside"),
        "main",
        1,
        "main",
        "zh-CN",
        VmLimits::default(),
    )
    .unwrap();
    let pool = BudgetPool::new(
        BudgetCategory::CpuOutput,
        QueueLimits {
            max_requests: 32,
            max_bytes: 128 << 20,
        },
    );
    let mut registry = ResourceRegistry::new(16, 1 << 20).unwrap();
    let mut handles = Vec::new();
    let font = {
        let bytes = crate::TEST_SHAPING_FONT.to_vec();
        let ticket = pool.reserve(bytes.len() as u64).unwrap();
        let handle = registry
            .register_font(
                ResourceVersion {
                    key: AssetKey("author-scene/font".into()),
                    version: ContentVersion([1; 32]),
                },
                OwnedBytes::new(bytes, ticket).unwrap(),
            )
            .unwrap();
        handles.push(handle);
        let lease = registry.acquire(handle).unwrap();
        let reel_ui::resources::ResourceView::Font(font) = lease.view() else {
            unreachable!()
        };
        font.clone()
    };
    let resources = (&registry, handles.as_slice());
    let (mut bridge, root) = mount_with_font(&driver, Some(font));
    let mut frame = 1;
    run_to_wait(&mut driver);
    let before = present(&mut driver, &mut bridge, root, frame, resources);
    let title_id = before
        .iter()
        .find(|(_, text)| text == "画面，由你定义")
        .unwrap()
        .0;
    advance(&mut driver, &mut bridge, root, &mut frame, resources);
    run_to_wait(&mut driver);
    frame += 1;
    let after = present(&mut driver, &mut bridge, root, frame, resources);
    assert!(
        after
            .iter()
            .any(|(id, text)| *id == title_id && text == "同一幅画面，新的语气")
    );
    assert_eq!(
        before.iter().map(|(id, _)| id).collect::<Vec<_>>(),
        after.iter().map(|(id, _)| id).collect::<Vec<_>>()
    );
    advance(&mut driver, &mut bridge, root, &mut frame, resources);
    run_to_wait(&mut driver);
    assert_eq!(driver.session.state(), StoryState::Finished);
    frame += 1;
    assert_eq!(
        present(&mut driver, &mut bridge, root, frame, resources),
        after
    );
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
