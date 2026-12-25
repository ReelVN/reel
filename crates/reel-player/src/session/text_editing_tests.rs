//! Accepted editing work passes through the player input and projection gates.
use super::tests::{drive, mount_with_test_font, present, session};
use super::*;
use reel_engine::aside::VmLimits;
use reel_ui::stage::{NodeId, NodeKind};
fn input(driver: &Game, node: NodeId) -> (&str, bool) {
    let NodeKind::TextInput { value, options, .. } =
        &driver.session.stage().node(node).unwrap().kind
    else {
        unreachable!()
    };
    (value, options.pending_edit)
}
#[test]
fn accepted_text_replays_after_undo_outside_physical_dispatch() {
    const CODE: &str = r#"fn main() {
        let data=model({body:"",changes:0});
        let editor=text_input(value:bind(data.body),width:300,height:40,font:"Reel Weight Fixture",on_change:||{data.changes+=1;});
        stage.replace(column{editor;text(derive(||f"changes:{data.changes}"));});
        narrator("wait");
    }"#;
    let mut driver = Game::from_source(
        session(),
        CODE,
        "text_replay",
        1,
        "main",
        "en",
        VmLimits::default(),
    )
    .unwrap();
    drive(&mut driver);
    let node = driver
        .session
        .stage()
        .nodes()
        .find(|n| matches!(n.kind, NodeKind::TextInput { .. }))
        .unwrap()
        .id;
    let (mut bridge, root) = mount_with_test_font(&driver);
    present(&mut driver, &mut bridge, root, 1);
    driver
        .handle_text(
            &mut bridge,
            TextEvent::key_down(keyboard::Key::Named(keyboard::NamedKey::Tab)),
        )
        .unwrap();
    driver
        .handle_text(&mut bridge, TextEvent::ClipboardPaste("AA".into()))
        .unwrap();
    drive(&mut driver);
    present(&mut driver, &mut bridge, root, 2);
    assert_eq!(input(&driver, node), ("AA", false));
    let mut undo = TextEvent::key_down(keyboard::Key::Character("z".into()));
    let TextEvent::Keyboard(key) = &mut undo else {
        unreachable!()
    };
    key.modifiers = if cfg!(target_os = "macos") {
        keyboard::Modifiers::META
    } else {
        keyboard::Modifiers::CONTROL
    };
    driver.handle_text(&mut bridge, undo).unwrap();
    driver.sync(&mut bridge, root).unwrap();
    assert!(input(&driver, node).1, "undo owns an unfinished edit");
    for character in ["A", "B"] {
        driver
            .handle_text(
                &mut bridge,
                TextEvent::key_down(keyboard::Key::Character(character.into())),
            )
            .unwrap();
    }
    driver
        .handle_text(&mut bridge, TextEvent::WindowFocusChange(false))
        .unwrap();
    // No new physical input or focus reacquisition authorizes the replay.
    for _ in 0..12 {
        drive(&mut driver);
        driver.sync(&mut bridge, root).unwrap();
        drive(&mut driver);
        if input(&driver, node) == ("AB", false) {
            break;
        }
    }
    driver.sync(&mut bridge, root).unwrap();
    assert_eq!(
        input(&driver, node),
        ("AB", false),
        "undo, A and B must be replayed in order"
    );
    assert!(
        driver
            .session
            .stage()
            .nodes()
            .any(|n| matches!(&n.kind,NodeKind::Text(text) if text.as_ref()=="changes:4")),
        "one change per committed transaction"
    );
}
