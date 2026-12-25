use super::*;
use reel_ui::stage::NodeKind;

fn click(vm: &mut Session, label: &str) {
    let id = stage_driver::button(vm, label);
    vm.click(id).unwrap();
    models::drive(vm, false);
}
fn has_text(vm: &Session, label: &str) -> bool {
    vm.stage()
        .nodes()
        .any(|n| n.kind == NodeKind::Text(label.into()))
}

#[test]
fn when_cancel_and_owner_retirement_cancel_once() {
    let mut vm = models::prepared(
        r#"fn opening(){
            let owner=stack();stage.replace(owner);
            let done=when(||false,owner:owner);
            stage.replace(text("new"));
            let mut retired=false;try {await done;} catch error {retired=true;}
            if !retired {throw "owner remained";}
            if done.pending || done.cancel() {throw "cancel repeated";}
            let other=when(||false);if !other.cancel(){throw "cancel";}
            let mut cancelled=false;try {await other;} catch error {cancelled=true;}
            if !cancelled {throw "cancel remained";}
            stage.replace(text("cancelled"));
        }"#,
    );
    models::drive(&mut vm, false);
    assert!(has_text(&vm, "cancelled"));
}

#[test]
fn when_invalid_initial_and_changed_predicates_fail_the_same_result() {
    let mut vm = models::prepared(
        r#"fn opening(){
            let initial=when(||12);
            let mut caught=false;
            try {await initial;} catch error {
                if f"{error}"!="when predicate must return bool" {throw "wrong initial failure";}
                caught=true;
            }
            if !caught || initial.pending {throw "initial remains pending";}
            let state=model({invalid:false});
            stage.replace(button("invalidate",on_click:||{state.invalid=true;}));
            let changed=when(||if state.invalid {12} else {false});
            caught=false;
            try {await changed;} catch error {
                if f"{error}"!="when predicate must return bool" {throw "wrong changed failure";}
                caught=true;
            }
            if !caught || changed.pending || changed.cancel() {throw "changed remains pending";}
            stage.replace(text("invalid settled"));
        }"#,
    );
    models::drive(&mut vm, false);
    click(&mut vm, "invalidate");
    assert!(has_text(&vm, "invalid settled"));
}
