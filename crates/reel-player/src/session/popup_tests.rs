//! Real author callbacks use the same accepted frames in floating stage layers.
use reel_ui::kurbo::Rect;
use super::tests::{mount_with_font, mouse, session};
use super::*;
use crate::session::{Game, Progress, StoryState};
use reel_core::identity::{FrameId, SurfaceEpoch};
use reel_engine::aside::{SliceBudget, VmLimits, source};
use reel_ui::{
    app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
    bridge::{NoticeResult, PresentationNotice, PresentationOutcome, RecordedSource},
    dpi::PhysicalSize,
    stage::{NodeId, NodeKind},
    widgets::Canvas,
};
use std::sync::Arc;
fn compile(code: &str, encoded: bool) -> source::CompiledStory {
    let mut compiled = source::compile_story(code, "popup_player", 1, "main").unwrap();
    if encoded {
        use aside_vm::bytecode as bc;
        let bytes = bc::encode(compiled.program.package(), bc::Limits::default()).unwrap();
        compiled.program = bc::verify(
            bc::decode(&bytes, bc::Limits::default()).unwrap(),
            bc::Limits::default(),
        )
        .unwrap();
    }
    compiled
}
fn story(code: &str, encoded: bool) -> Game {
    let compiled = compile(code, encoded);
    let assets = crate::assets::tests::prepared_effect_assets(&compiled.effects);
    Game::from_compiled(
        session(),
        compiled,
        "en",
        VmLimits::default(),
        assets,
        Default::default(),
    )
    .unwrap()
}
fn bounds(frame: &RecordedSource, widget: WidgetId) -> Rect {
    let geometry = frame.geometry().get(widget).unwrap();
    geometry
        .window_transform
        .transform_rect_bbox(geometry.size.to_rect())
}
fn button_point(
    driver: &Game,
    bridge: &PresentationBridge,
    root: WidgetId,
    frame: &RecordedSource,
    label: &str,
) -> Point {
    let node = node(
        driver,
        |kind| matches!(kind,NodeKind::Button { label: Some(text),..} if text == label),
    );
    bounds(frame, Game::projected_node(bridge, root, node).unwrap()).center()
}
fn drive(driver: &mut Game) {
    for _ in 0..10_000 {
        let progress = driver
            .run_script(
                SliceBudget {
                    instructions: 3,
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
    panic!("popup callback did not settle");
}
fn present(
    driver: &mut Game,
    bridge: &mut PresentationBridge,
    root: WidgetId,
    frame: u64,
) -> RecordedSource {
    driver.sync(bridge, root).unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while driver.images_pending() {
        assert!(
            std::time::Instant::now() < deadline,
            "prepared source effects did not become ready"
        );
        std::thread::yield_now();
        driver.sync(bridge, root).unwrap();
    }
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
fn mount(driver: &Game, canvas: bool) -> (PresentationBridge, WidgetId) {
    let font = Some(reel_ui::peniko::Blob::new(Arc::new(
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/fixtures/font-weight/400.ttf"
        ))
        .to_vec(),
    )));
    if !canvas {
        return mount_with_font(&driver, font);
    }
    let widget = driver.widget().prepare();
    let id = widget.id();
    let root = RenderRoot::new(
        Canvas::new(widget, [320, 210]).prepare(),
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
fn counter(driver: &Game) -> String {
    driver
        .session
        .stage()
        .nodes()
        .find_map(|node| match &node.kind {
            NodeKind::Text(text) if text.as_ref().starts_with("counts:") => Some(text.to_string()),
            _ => None,
        })
        .unwrap()
}
fn node(driver: &Game, predicate: impl Fn(&NodeKind) -> bool) -> NodeId {
    driver
        .session
        .stage()
        .nodes()
        .find(|n| predicate(&n.kind))
        .unwrap()
        .id
}
fn click(driver: &mut Game, bridge: &mut PresentationBridge, point: Point) {
    for kind in ["move", "down", "up"] {
        driver
            .handle_pointer(bridge, mouse(kind, (point.x, point.y)))
            .unwrap();
    }
    drive(driver);
}

#[test]
fn source_and_asb_nonmodal_hover_popup_preserves_fixed_and_natural_anchors() {
    const SOURCE: &str = r#"fn main(){
        let data=model({built:0,closed:0,clicks:0,hover:false,caption:"Help"});
        let mut hint=null;
        let anchor=button(ANCHOR_SIZE decorated:false,padding:0,
            on_click:||{data.clicks+=1;data.caption="Updated Help";},
            on_interaction:|e|{
                data.hover=e.hover;
                if e.hover && hint==null {
                    data.built+=1;
                    hint=e.target.add(popup(placement:"top-start",offset:12,
                        modal:false){
                            text(derive(||data.caption),width:120,height:60);
                            PORTAL_CONTROL
                        });
                } else if !e.hover && hint!=null {
                    data.closed+=1;hint.remove();hint=null;
                }
            }){ANCHOR_CONTENT};
        stage.replace(stack(width:640,height:420){
            column(x:200,y:200,width:200){row(width:200,justify:"center"){anchor;}}
            text(derive(||f"counts:{data.built}:{data.closed}:{data.clicks}:{data.hover}"),y:380);
        });
        narrator("wait");
    }"#;
    for (fixed, encoded, image) in [
        (false, false, false),
        (false, true, false),
        (true, false, false),
        (true, true, false),
        (true, false, true),
        (true, true, true),
    ] {
        let source = SOURCE
            .replace(
                "ANCHOR_CONTENT",
                if image {
                    r#"image("panels.png",width:80,height:80,source_rect:(0,0,68,68));"#
                } else {
                    r#"text("AAA",font:"Reel Weight Fixture",font_size:30);"#
                },
            )
            .replace(
                "ANCHOR_SIZE",
                if fixed { "width:80,height:80," } else { "" },
            )
            .replace(
                "PORTAL_CONTROL",
                if fixed { "" } else { "button(\"Hint\");" },
            );
        let compiled = compile(&source, encoded);
        let assets = if image {
            crate::assets::Assets::directory(
                crate::assets::AssetOptions::default(),
                reel_package::resource_target::ResourceTarget::default().directory(
                    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("../../tests/fixtures/assets"),
                ),
            )
        } else {
            crate::assets::tests::prepared_effect_assets(&compiled.effects)
        };
        let mut driver = Game::from_compiled(
            session(),
            compiled,
            "en",
            VmLimits::default(),
            assets,
            Default::default(),
        )
        .unwrap();
        drive(&mut driver);
        let anchor = node(&driver, |kind| matches!(kind, NodeKind::Button { .. }));
        let (mut bridge, root) = mount(&driver, false);
        let first = present(&mut driver, &mut bridge, root, 1);
        let widget = Game::projected_node(&bridge, root, anchor).unwrap();
        let original = bounds(&first, widget);
        if fixed {
            assert_eq!(original.size(), reel_ui::kurbo::Size::new(80., 80.));
        }
        let point = original.center();
        let revision = first.geometry().get(widget).unwrap().input_revision;
        for (index, kind) in ["move", "down", "up"].into_iter().enumerate() {
            driver
                .handle_pointer(&mut bridge, mouse(kind, (point.x, point.y)))
                .unwrap();
            drive(&mut driver);
            let frame = present(&mut driver, &mut bridge, root, index as u64 + 2);
            drive(&mut driver);
            assert_eq!(
                bounds(&frame, widget),
                original,
                "portal preserves anchor size"
            );
            assert_eq!(frame.geometry().hit_test(point), Some(widget));
            assert_eq!(
                frame.geometry().get(widget).unwrap().input_revision,
                revision
            );
            let popup = node(&driver, |kind| matches!(kind, NodeKind::Popup(_)));
            let popup = Game::projected_node(&bridge, root, popup).unwrap();
            assert_eq!(bounds(&frame, popup).y1, original.y0 - 12.);
            assert_eq!(
                counter(&driver),
                if kind == "up" {
                    "counts:1:0:1:true"
                } else {
                    "counts:1:0:0:true"
                },
                "{kind}, fixed={fixed}, encoded={encoded}"
            );
        }
        node(
            &driver,
            |kind| matches!(kind, NodeKind::Text(text) if text.as_ref() == "Updated Help"),
        );
        for sequence in 5..=8 {
            let frame = present(&mut driver, &mut bridge, root, sequence);
            drive(&mut driver);
            assert_eq!(bounds(&frame, widget), original);
            assert_eq!(frame.geometry().hit_test(point), Some(widget));
            assert_eq!(
                frame.geometry().get(widget).unwrap().input_revision,
                revision
            );
            assert_eq!(
                counter(&driver),
                "counts:1:0:1:true",
                "stationary frame {sequence}, fixed={fixed}, encoded={encoded}"
            );
        }
        driver
            .handle_pointer(&mut bridge, mouse("move", (20., 350.)))
            .unwrap();
        drive(&mut driver);
        present(&mut driver, &mut bridge, root, 9);
        assert_eq!(counter(&driver), "counts:1:1:1:false");
        assert_eq!(Game::physical_stages(&bridge, root).count(), 1);
    }
}

#[test]
fn source_and_asb_nested_popups_and_internal_modals_share_the_active_input_scope() {
    const SOURCE: &str = r#"fn main(){
        let data=model({inner:0,nested:0,closed:0,base:0,outer:0});
        let inside=button("nested-anchor",y:40,width:80,height:30);
        inside.add(popup(width:110,height:40,offset:4,
            on_dismiss:|e|{data.closed+=1;e.target.remove();}){
            button("nested",width:110,height:40,on_click:||{data.nested+=1;});
        });
        let anchor=button("outer-anchor",x:20,y:20,width:80,height:30);
        anchor.add(popup(width:160,height:110,modal:false,
            on_dismiss:|e|{data.outer+=1;}){
            stack(width:160,height:110,modal:true){
                button("inner",width:80,height:30,on_click:||{data.inner+=1;});
                inside;
            }
        });
        stage.replace(stack(width:640,height:420){
            anchor;
            button("base",x:450,y:20,width:100,height:40,modal:true,on_click:||{data.base+=1;});
            text(derive(||f"counts:{data.inner}:{data.nested}:{data.closed}:{data.base}:{data.outer}"),y:380);
        });
        narrator("wait");
    }"#;

    let mut driver = story(SOURCE, false);
    drive(&mut driver);
    let (mut bridge, root) = mount(&driver, false);
    let first = present(&mut driver, &mut bridge, root, 1);
    let outer = bridge
        .root()
        .get_widget(root)
        .unwrap()
        .downcast::<SessionWidget>()
        .unwrap()
        .popup_layers[0]
        .node;
    let gate = Game::transition_target(&bridge, root, Some(outer)).unwrap();
    bridge.set_input_gates(&[gate]);
    let nested = button_point(&driver, &bridge, root, &first, "nested");
    click(&mut driver, &mut bridge, nested);
    let second = present(&mut driver, &mut bridge, root, 2);
    assert_eq!(counter(&driver), "counts:0:1:0:0:0");
    let inner = button_point(&driver, &bridge, root, &second, "inner");
    click(&mut driver, &mut bridge, inner);
    let third = present(&mut driver, &mut bridge, root, 3);
    assert_eq!(
        counter(&driver),
        "counts:0:1:1:0:0",
        "outside closes only the higher nested popup, without clicking through"
    );
    let inner = button_point(&driver, &bridge, root, &third, "inner");
    click(&mut driver, &mut bridge, inner);
    let fourth = present(&mut driver, &mut bridge, root, 4);
    assert_eq!(
        counter(&driver),
        "counts:1:1:1:0:0",
        "the nonmodal popup's ordinary inner modal wins over a later base modal"
    );
    let base = button_point(&driver, &bridge, root, &fourth, "base");
    click(&mut driver, &mut bridge, base);
    present(&mut driver, &mut bridge, root, 5);
    assert_eq!(
        counter(&driver),
        "counts:1:1:1:0:0",
        "the enclosing nonmodal popup does not capture across its inner modal"
    );
}
