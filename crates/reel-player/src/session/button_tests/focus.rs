//! Explicit author focus follows current accepted stage geometry without a native window.
use super::*;
use reel_engine::aside::{source, window::WindowReply};
use reel_ui::input::{ActionPhase, FocusVisibility, NavigationAction, NavigationEvent};

fn compiled_runtime(code: &str, encoded: bool) -> Game {
    let mut compiled = source::compile_story(code, "focus_player", 1, "main").unwrap();
    if encoded {
        use aside_vm::bytecode as bc;
        let bytes = bc::encode(compiled.program.package(), bc::Limits::default()).unwrap();
        compiled.program = bc::verify(
            bc::decode(&bytes, bc::Limits::default()).unwrap(),
            bc::Limits::default(),
        )
        .unwrap();
    }
    let mut story = Game::from_compiled(
        session(),
        compiled,
        "en",
        VmLimits::default(),
        crate::assets::tests::cwd_assets(Default::default()),
        Default::default(),
    )
    .unwrap();
    story.set_window_control_enabled(true);
    drain(&mut story);
    story
}

#[test]
fn pointer_buttons_skip_navigation_and_update_focusability_source_asb() {
    let code = r#"fn main() {
        let state = model({navigable: false, clicks: 0});
        let first = button("First", width: 100, height: 40);
        let side = button("Side", x: 120, width: 100, height: 40,
            focusable: bind(state.navigable), focus_on_pointer: false,
            on_click: || { state.clicks += 1; });
        let last = button("Last", x: 240, width: 100, height: 40,
            on_click: || { state.navigable = !state.navigable; });
        stage.replace(stack {
            first; side; last;
            text(derive(|| f"{state.clicks}:{side.hover}:{side.pressed}"), y: 60);
        });
        if await stage.focus(side) { throw "pointer-only button accepted focus"; }
    }"#;

    let mut story = compiled_runtime(code, false);
    let (mut bridge, root) = mount(&story);
    present(&mut story, &mut bridge, root, 1);
    let node = |label: &str| {
        story.session.stage().nodes().find(|node| {
            matches!(&node.kind, NodeKind::Button {label: Some(text), ..} if text == label)
        }).unwrap().id
    };
    let (first, side, last) = (node("First"), node("Side"), node("Last"));
    let request = story.session.take_window_request(true).unwrap().unwrap();
    assert!(!story.request_focus(&mut bridge, root, side, FocusVisibility::Show));
    story
        .session
        .step(
            reel_engine::aside::Step::Window(request.id, Ok(WindowReply::Focused(false))),
            || 0,
        )
        .unwrap();
    story.wake_input();
    drain(&mut story);
    assert!(story.request_focus(&mut bridge, root, first, FocusVisibility::Show));
    let navigate = |story: &mut Game, bridge: &mut PresentationBridge, action| {
        for phase in [ActionPhase::Pressed, ActionPhase::Released] {
            story
                .handle_text(
                    bridge,
                    TextEvent::Navigation(NavigationEvent {
                        action,
                        phase,
                        value: if phase == ActionPhase::Pressed {
                            1.
                        } else {
                            0.
                        },
                    }),
                )
                .unwrap();
        }
        story.wake_input();
        drain(story);
    };
    let focus = |bridge: &PresentationBridge, node| {
        assert_eq!(
            bridge.root().focused_widget(),
            Game::projected_node(bridge, root, node)
        );
    };
    navigate(&mut story, &mut bridge, NavigationAction::Right);
    focus(&bridge, last);
    navigate(&mut story, &mut bridge, NavigationAction::Left);
    focus(&bridge, first);
    for state in [keyboard::KeyState::Down, keyboard::KeyState::Up] {
        story
            .handle_text(
                &mut bridge,
                key(state, keyboard::Key::Named(keyboard::NamedKey::Tab)),
            )
            .unwrap();
    }
    focus(&bridge, last);
    let pointer = |story: &mut Game, bridge: &mut PresentationBridge, kind, x| {
        story.handle_pointer(bridge, mouse(kind, (x, 20.))).unwrap();
        story.wake_input();
        drain(story);
    };
    let state = |story: &Game, expected: &str| {
        assert!(
            story.session.stage().nodes().any(|node| {
                matches!(&node.kind, NodeKind::Text(text) if text.as_ref() == expected)
            }),
            "expected {expected}"
        );
    };
    pointer(&mut story, &mut bridge, "move", 160.);
    pointer(&mut story, &mut bridge, "down", 160.);
    state(&story, "0:true:true");
    focus(&bridge, last);
    pointer(&mut story, &mut bridge, "up", 160.);
    state(&story, "1:true:false");
    focus(&bridge, last);
    for kind in ["move", "down", "up"] {
        pointer(&mut story, &mut bridge, kind, 280.);
    }
    present(&mut story, &mut bridge, root, 2);
    assert!(story.request_focus(&mut bridge, root, first, FocusVisibility::Show));
    navigate(&mut story, &mut bridge, NavigationAction::Right);
    focus(&bridge, side);
    for kind in ["move", "down", "up"] {
        pointer(&mut story, &mut bridge, kind, 280.);
    }
    present(&mut story, &mut bridge, root, 3);
    assert!(!story.request_focus(&mut bridge, root, side, FocusVisibility::Show));
    focus(&bridge, last);
    pointer(&mut story, &mut bridge, "move", 160.);
    pointer(&mut story, &mut bridge, "down", 160.);
    story
        .handle_text(&mut bridge, TextEvent::WindowFocusChange(false))
        .unwrap();
    pointer(&mut story, &mut bridge, "up", 160.);
    state(&story, "1:false:false");
}
