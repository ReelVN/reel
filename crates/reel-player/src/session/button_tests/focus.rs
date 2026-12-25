//! Explicit author focus follows current accepted stage geometry without a native window.
use super::*;
use reel_engine::aside::{
    source,
    window::{WindowCommand, WindowReply},
};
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
fn first_frame_focus_waits_for_the_new_control_source_asb() {
    let mut story = compiled_runtime(
        r#"fn main() {
            let root = stack(width: 640, height: 420);
            stage.replace(root);
            let target = root.add(button(x: 200, y: 200, width: 160, height: 80));
            if !await stage.focus(target, owner: root) { throw "initial focus declined"; }
        }"#,
        false,
    );
    assert!(!story.session.has_window_requests());
    let (mut bridge, root) = mount(&story);
    present(&mut story, &mut bridge, root, 1);
    story.clear_presented().unwrap();
    assert!(story.accepted_stage(&bridge, root).is_none());
    assert!(story.session.take_window_request(false).unwrap().is_none());
    present(&mut story, &mut bridge, root, 2);
    assert!(story.accepted_stage(&bridge, root).is_some());
    let request = story.session.take_window_request(true).unwrap().unwrap();
    let WindowCommand::Focus { target, visibility } = request.command else {
        panic!("focus request");
    };
    assert!(story.session.focus_target_permits_input(target).unwrap());
    assert!(story.request_focus(&mut bridge, root, target, visibility));
    story
        .session
        .step(
            reel_engine::aside::Step::Window(request.id, Ok(WindowReply::Focused(true))),
            || 0,
        )
        .unwrap();
    story.wake_input();
    drain(&mut story);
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

#[test]
fn late_next_focus_waits_for_accepted_frame_and_routes_confirm_source_asb() {
    for (visibility, prior_visible) in [("show", false), ("preserve", false), ("preserve", true)] {
        let code = r#"
        let data = model({focused: false, count: 0});
        fn main() {
            let next = button("Next", visible: false, width: 100, height: 40,
                on_click: || { data.count += 1; });
            stage.replace(column(modal: true) {
                next;
                button("Skip", width: 100, height: 40, on_click: || { throw "Skip activated"; });
                text(derive(|| f"result:{data.focused}:{data.count}:{next.focus_visible}"));
            });
            await stage.presented();
            next.visible = true;
            if !await stage.focus(next, visibility: "VISIBILITY") { throw "Next focus declined"; }
            data.focused = true;
        }
    "#
        .replace("VISIBILITY", visibility);

        let mut story = compiled_runtime(&code, false);
        let (mut bridge, root) = mount(&story);
        present(&mut story, &mut bridge, root, 1);
        let node = |label: &str| {
            story.session.stage().nodes().find(|node| {
            matches!(&node.kind, NodeKind::Button { label: Some(text), .. } if text.as_str() == label)
        }).unwrap().id
        };
        let next = node("Next");
        let skip = node("Skip");
        let skip_widget = Game::projected_node(&bridge, root, skip).unwrap();
        assert_eq!(bridge.root().focused_widget(), Some(skip_widget));
        story.wake_input();
        drain(&mut story);
        assert!(!story.session.has_window_requests());
        assert!(story.session.take_window_request(true).unwrap().is_none());
        story.sync(&mut bridge, root).unwrap();
        assert!(!story.request_focus(&mut bridge, root, next, FocusVisibility::Show));
        let (recording, receipt) = story
            .record(&mut bridge, root, FrameId(2))
            .unwrap()
            .unwrap();
        bridge.resolve(PresentationNotice::new(
            recording.key(),
            SurfaceEpoch(1),
            PresentationOutcome::Skipped,
        ));
        story.presented_frame(&bridge, &receipt, None, 0).unwrap();
        assert!(!story.session.has_window_requests());
        assert_eq!(bridge.root().focused_widget(), Some(skip_widget));
        present(&mut story, &mut bridge, root, 3);
        assert_eq!(bridge.root().focused_widget(), Some(skip_widget));
        let request = story.session.take_window_request(true).unwrap().unwrap();
        let WindowCommand::Focus {
            target,
            visibility: policy,
        } = request.command
        else {
            panic!("focus request");
        };
        assert_eq!(target, next);
        assert_eq!(
            policy,
            if visibility == "show" {
                FocusVisibility::Show
            } else {
                FocusVisibility::Preserve
            }
        );
        if prior_visible {
            story
                .handle_text(
                    &mut bridge,
                    TextEvent::Navigation(NavigationEvent {
                        action: NavigationAction::Up,
                        phase: ActionPhase::Pressed,
                        value: 1.,
                    }),
                )
                .unwrap();
        }
        assert!(story.session.focus_target_permits_input(next).unwrap());
        assert!(story.request_focus(&mut bridge, root, next, policy));
        story
            .session
            .step(
                reel_engine::aside::Step::Window(request.id, Ok(WindowReply::Focused(true))),
                || 0,
            )
            .unwrap();
        story.sync_input(&mut bridge, root).unwrap();
        story.wake_input();
        drain(&mut story);
        assert_eq!(
            bridge.root().focused_widget(),
            Game::projected_node(&bridge, root, next)
        );
        let expected = format!("result:true:0:{}", visibility == "show" || prior_visible);
        assert!(
            story.session.stage().nodes().any(|node| {
                matches!(&node.kind, NodeKind::Text(value) if value.as_ref() == expected)
            }),
            "{visibility}, prior_visible={prior_visible}"
        );
        present(&mut story, &mut bridge, root, 4);
        for phase in [ActionPhase::Pressed, ActionPhase::Released] {
            story
                .handle_text(
                    &mut bridge,
                    TextEvent::Navigation(NavigationEvent {
                        action: NavigationAction::Confirm,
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
        drain(&mut story);
        assert!(story.session.stage().nodes().any(|node| {
            matches!(&node.kind, NodeKind::Text(value) if value.as_ref() == "result:true:1:true")
        }));
    }
}

#[test]
fn clearing_focus_cancels_confirmation_and_respects_modal_scope_source_asb() {
    let mut story = compiled_runtime(
        r#"fn main() {
            let state = model({clicks: 0});
            let target = button("Target", width: 120, height: 60,
                on_click: || { state.clicks += 1; });
            let panel = stack(width: 640, height: 420, modal: true, children: [target]);
            let root = stack(children: [panel, text(derive(|| f"clicks:{state.clicks}"))]);
            stage.replace(root);
            if !await stage.focus(target, owner: panel) { throw "initial focus"; }
            if await stage.focus(null, owner: root) { throw "outside modal cleared focus"; }
            if !await stage.focus(null, owner: panel) { throw "modal clear declined"; }
        }"#,
        false,
    );
    let (mut bridge, root) = mount(&story);
    let navigation = |story: &mut Game, bridge: &mut PresentationBridge, action, phase| {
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
    };
    for frame in 1..=3 {
        present(&mut story, &mut bridge, root, frame);
        let request = story.session.take_window_request(true).unwrap().unwrap();
        let applied = match request.command {
            WindowCommand::Focus { target, visibility } => {
                story.request_focus(&mut bridge, root, target, visibility)
            }
            WindowCommand::ClearFocus { owner: Some(owner) } => {
                story.clear_focus(&mut bridge, root, owner)
            }
            _ => panic!("focus request"),
        };
        assert_eq!(applied, frame != 2);
        story
            .session
            .step(
                reel_engine::aside::Step::Window(request.id, Ok(WindowReply::Focused(applied))),
                || 0,
            )
            .unwrap();
        if frame == 1 {
            navigation(
                &mut story,
                &mut bridge,
                NavigationAction::Confirm,
                ActionPhase::Pressed,
            );
        }
        story.wake_input();
        drain(&mut story);
    }
    assert_eq!(bridge.root().focused_widget(), None);
    // Acceptance of another frame must preserve the explicit empty selection.
    present(&mut story, &mut bridge, root, 4);
    assert_eq!(bridge.root().focused_widget(), None);
    navigation(
        &mut story,
        &mut bridge,
        NavigationAction::Confirm,
        ActionPhase::Released,
    );
    navigation(
        &mut story,
        &mut bridge,
        NavigationAction::Confirm,
        ActionPhase::Pressed,
    );
    navigation(
        &mut story,
        &mut bridge,
        NavigationAction::Confirm,
        ActionPhase::Released,
    );
    story.wake_input();
    drain(&mut story);
    assert_eq!(bridge.root().focused_widget(), None);
    assert!(
        story
            .session
            .stage()
            .nodes()
            .any(|n| matches!(&n.kind, NodeKind::Text(s) if s.as_ref() == "clicks:0"))
    );
    navigation(
        &mut story,
        &mut bridge,
        NavigationAction::Right,
        ActionPhase::Pressed,
    );
    assert!(bridge.root().focused_widget().is_some());
    navigation(
        &mut story,
        &mut bridge,
        NavigationAction::Confirm,
        ActionPhase::Pressed,
    );
    navigation(
        &mut story,
        &mut bridge,
        NavigationAction::Confirm,
        ActionPhase::Released,
    );
    story.wake_input();
    drain(&mut story);
    assert!(
        story
            .session
            .stage()
            .nodes()
            .any(|n| matches!(&n.kind, NodeKind::Text(s) if s.as_ref() == "clicks:1"))
    );
}
