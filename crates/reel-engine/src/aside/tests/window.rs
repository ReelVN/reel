use super::*;
use reel_core::window::{WindowCapabilities, WindowInfo};
use std::sync::Arc;

#[test]
fn pointer_requests_have_owned_results_and_one_pending_slot() {
    let code = r#"fn opening() {
        let panel = stack(width: 320, height: 200);
        let root = stack(children: [panel]);
        stage.replace(root);
        if await stage.move_pointer(10, 20, owner: panel) { throw "unsupported"; }
        narrator("attach");
        let request = stage.move_pointer(100, 120, owner: panel);
        let mut busy = false;
        try { stage.move_pointer(20, 40, owner: panel); } catch error { busy = true; }
        if !busy { throw "unbounded queue"; }
        if !await request { throw "host refused"; }
        let cancelled = stage.move_pointer(50, 60, owner: panel);
        panel.remove();
        let mut rejected = false;
        try { await cancelled; } catch error { rejected = true; }
        if !rejected { throw "retired owner"; }
        narrator("done");
    }"#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, false);
    assert!(vm.take_window_request(true).unwrap().is_none());
    vm.set_window_info(Arc::new(WindowInfo {
        capabilities: WindowCapabilities {
            pointer_move: true,
            ..Default::default()
        },
        ..Default::default()
    }));
    reveal_and_advance(&mut vm.reading);
    models::drive(&mut vm, false);
    let request = vm.take_window_request(true).unwrap().unwrap();
    assert!(matches!(
        request.command,
        crate::aside::window::WindowCommand::MovePointer {
            position: [100., 120.],
            ..
        }
    ));
    vm.complete_window_request(
        request.id,
        Ok(crate::aside::window::WindowReply::PointerMoved(true)),
    )
    .unwrap();
    assert!(
        !vm.complete_window_request(
            request.id,
            Ok(crate::aside::window::WindowReply::PointerMoved(true))
        )
        .unwrap()
    );
    models::drive(&mut vm, false);
    assert!(vm.take_window_request(true).unwrap().is_none());
    assert!(
        matches!(vm.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text()=="done")
    );
}

#[test]
fn focus_requests_wait_for_acceptance_and_preserve_owned_results() {
    use crate::aside::window::{WindowCommand, WindowReply};
    let code = r#"use reel::types::{FocusOperation, WindowOperation};
    fn opening() {
        let next = button("Next", visible: false);
        let panel = stack(children: [next, button("Skip")]);
        stage.replace(panel);
        next.visible = true;
        let request: FocusOperation = stage.focus(next);
        let base: WindowOperation = request;
        let mut busy = false;
        try { stage.focus(next); } catch error { busy = true; }
        if !busy { throw "unbounded focus requests"; }
        let focused: bool = await request;
        if !focused { throw "focus declined"; }
        if await stage.focus(next) { throw "expected false"; }
        let cancelled = stage.focus(next, owner: panel);
        panel.remove();
        let mut rejected = false;
        try { await cancelled; } catch error { rejected = true; }
        if !rejected { throw "retired focus owner"; }
        let live = stack();
        stage.replace(live);
        let scoped = scope(body: |s| stage.focus(live));
        rejected = false;
        try { await scoped; } catch error { rejected = true; }
        if !rejected { throw "default focus scope"; }
        narrator("focused");
    }"#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, true);
    collect(&mut vm);
    assert_eq!(vm.presentation_request(), 1);
    assert!(!vm.has_window_requests());
    assert!(vm.take_window_request(true).unwrap().is_none());
    vm.accept_presentation(0).unwrap();
    assert!(vm.take_window_request(true).unwrap().is_none());
    vm.accept_presentation(1).unwrap();
    assert!(vm.has_window_requests());
    let request = vm.take_window_request(true).unwrap().unwrap();
    let WindowCommand::Focus { target, .. } = request.command else {
        panic!("focus request");
    };
    assert!(vm.focus_target_permits_input(target).unwrap());
    vm.complete_window_request(request.id, Ok(WindowReply::Focused(true)))
        .unwrap();
    models::drive(&mut vm, true);
    assert_eq!(vm.presentation_request(), 2);
    assert!(vm.take_window_request(true).unwrap().is_none());
    vm.accept_presentation(2).unwrap();
    let request = vm.take_window_request(true).unwrap().unwrap();
    vm.complete_window_request(request.id, Ok(WindowReply::Focused(false)))
        .unwrap();
    models::drive(&mut vm, true);
    assert!(!vm.focus_target_permits_input(target).unwrap());
    assert!(vm.take_window_request(true).unwrap().is_none());
    assert!(!vm.has_window_requests());
    assert!(matches!(vm.reading.view().interaction,
            Some(crate::InteractionView::Dialogue(d)) if d.text() == "focused"));
}

#[test]
fn desktop_policies_are_capability_checked_and_owned() {
    use crate::aside::window::{WindowCommand, WindowReply};
    let mut vm = models::prepared(
        r#"fn opening() {
        let root = stack();
        stage.replace(root);
        let mut rejected = false;
        try { window.configure(cursor_hide_after: 5); } catch e { rejected = true; }
        if !rejected { throw "unsupported cursor"; }
        rejected = false;
        try { window.minimize(); } catch e { rejected = true; }
        if !rejected { throw "unsupported minimize"; }
        narrator("attach");
        rejected = false;
        try { window.configure(cursor_hide_after: -1); } catch e { rejected = true; }
        if !rejected { throw "negative idle interval"; }
        let r = window.configure(cursor_visible: true, cursor_hide_after: 5,
            always_on_top: true, pause_on_blur: true, owner: root);
        rejected = false;
        try { window.minimize(); } catch e { rejected = true; }
        if !rejected { throw "concurrent window request"; }
        let info = await r;
        if !info.capabilities.cursor || !info.capabilities.always_on_top ||
            !info.capabilities.pause_on_blur || !info.capabilities.minimize ||
            !info.cursor_visible || info.cursor_hide_after != 5.0 ||
            !info.always_on_top || !window.info().pause_on_blur { throw "host reply"; }
        await window.minimize(owner: root);
        let cancelled = scope(body: |s| window.configure(cursor_visible: false));
        rejected = false;
        try { await cancelled; } catch e { rejected = true; }
        if !rejected { throw "owner retirement"; }
        narrator("done");
    }"#,
    );
    models::drive(&mut vm, false);
    let mut info = WindowInfo {
        capabilities: WindowCapabilities {
            cursor: true,
            always_on_top: true,
            pause_on_blur: true,
            minimize: true,
            ..Default::default()
        },
        ..Default::default()
    };
    vm.set_window_info(Arc::new(info.clone()));
    reveal_and_advance(&mut vm.reading);
    models::drive(&mut vm, false);
    let request = vm.take_window_request(true).unwrap().unwrap();
    let WindowCommand::Configure(change) = request.command else {
        panic!()
    };
    assert_eq!(change.cursor_visible, Some(true));
    assert_eq!(change.cursor_hide_after, Some(5.0));
    assert_eq!(change.always_on_top, Some(true));
    assert_eq!(change.pause_on_blur, Some(true));
    assert_eq!(change.fullscreen, None);
    assert!(!change.minimize);
    info.cursor_visible = true;
    info.cursor_hide_after = 5.;
    info.always_on_top = true;
    info.pause_on_blur = true;
    let info = Arc::new(info);
    vm.complete_window_request(request.id, Ok(WindowReply::Configured(info.clone())))
        .unwrap();
    models::drive(&mut vm, false);
    let request = vm.take_window_request(true).unwrap().unwrap();
    let WindowCommand::Configure(change) = request.command else {
        panic!()
    };
    assert!(change.minimize);
    assert_eq!(change.cursor_hide_after, None);
    vm.complete_window_request(request.id, Ok(WindowReply::Configured(info)))
        .unwrap();
    models::drive(&mut vm, false);
    assert!(vm.take_window_request(true).unwrap().is_none());
    assert!(
        matches!(vm.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text()=="done")
    );
}
