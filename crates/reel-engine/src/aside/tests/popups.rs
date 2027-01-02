use super::{stage_driver::button, *};
use reel_ui::{
    stage::{NodeKind, NodePopupDismiss},
    widgets::{PopupDismiss, PopupPlacement},
};

#[track_caller]
fn pump(vm: &mut Session) {
    drive_stage(vm, 10_000, 32, StageGc::Never);
}

#[test]
fn popup_scope_overlays_base_modals_and_keeps_its_parent_and_callback() {
    let code = r#"fn opening() {
        let result = text("result");
        let menu = popup(on_dismiss: |event| {
            if event.reason != "back" { throw "wrong close reason"; }
            result.x += 10;
            event.target.remove();
        }).with(placement: "top_end", offset: 4);
        menu.add(button("choose", on_click: || { result.x += 1; }));
        stage.replace(stack {
            result;
            button("anchor") { menu; }
            column(modal: true) { button("base", on_click: || { result.x += 100; }); }
        });
    }"#;

    let mut vm = models::prepared(code);
    pump(&mut vm);
    let popup = vm
        .stage()
        .nodes()
        .find(|n| matches!(n.kind, NodeKind::Popup(_)))
        .unwrap();
    let id = popup.id;
    let parent = popup.parent;
    assert!(popup.props.modal);
    assert!(
        matches!(popup.kind, NodeKind::Popup(view) if view.placement == PopupPlacement::TopEnd && view.offset == 4.)
    );
    assert!(!vm.click(button(&vm, "base")).unwrap());
    assert!(vm.click(button(&vm, "choose")).unwrap());
    pump(&mut vm);
    assert_eq!(vm.stage().node(id).unwrap().parent, parent);
    assert!(vm.stage().has_popups());
    assert!(
        vm.dismiss_popup(&NodePopupDismiss {
            node: id,
            reason: PopupDismiss::Back
        })
        .unwrap()
    );
    pump(&mut vm);
    assert!(vm.stage().node(id).is_none());
    assert!(!vm.stage().has_popups());
    assert!(
        !vm.dismiss_popup(&NodePopupDismiss {
            node: id,
            reason: PopupDismiss::Back
        })
        .unwrap()
    );
    assert!(vm.click(button(&vm, "base")).unwrap());
    pump(&mut vm);
    let result = vm
        .stage()
        .nodes()
        .find(|n| matches!(&n.kind, NodeKind::Text(t) if t.as_ref() == "result"))
        .unwrap();
    assert_eq!(result.props.x, 111.);
}
