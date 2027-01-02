use super::*;
use crate::{InputOutcome, InteractionView};

fn advance(session: &mut Reading) {
    let id = session.view().interaction.unwrap().id();
    let owner = session.root_owner();
    if session
        .handle_local_input(owner, InputAction::Advance(id))
        .unwrap()
        == InputOutcome::Revealed
    {
        assert_eq!(
            session
                .handle_local_input(owner, InputAction::Advance(id))
                .unwrap(),
            InputOutcome::Completed
        );
    }
}

#[test]
fn dialogue_append_defaults_and_nonblocking_speech() {
    let code = r#"
    fn opening() {
        let d=game.dialogue();let history=game.history();
        let speech=character("Mio",id:"mio")(rich("[b]A[/b]"),wait:false);
        let row=d.lines[0];let group=history[0];let recorded=group.lines[0];
        speech.append("e",wait:false);
        if d.text.plain!="Ae" {throw "nonblocking append did not continue";}
        let cue=completion();
        stage.replace(button("continue",on_click:||cue.resolve()));
        await cue;
        speech.append("́",wait:false);
        let result=speech.append(rich("\n[b]C[/b]"),history:false);
        if result!=speech {throw "waiting append changed its speech handle";}
        if d.lines[0]!=row || history[0]!=group || group.lines[0]!=recorded {
            throw "waiting append changed dialogue or history identity";
        }
        if d.text.plain!="Aé\nC" || group.text.plain!="Aé" {
            throw "waiting append lost styled display or history selection";
        }
        speech.append("D",history:"H",wait:true);
        if d.text.plain!="Aé\nCD" || group.text.plain!="AéH" {
            throw "repeated waiting append lost its prefix or replacement history";
        }
        narrator("Replacement",wait:false);
        let mut rejected=0;
        try {speech.append("stale");}catch error {rejected+=1;}
        let mixed=say([character("One").line("one"),character("Two").line("two")],wait:false);
        try {mixed.append("ambiguous");}catch error {rejected+=1;}
        if rejected!=2 {throw "invalid waiting append was accepted";}
        stage.replace(text("completed"));
    }
    "#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, true);
    let id = vm.reading.view().interaction.unwrap().id();
    assert!(matches!(vm.reading.view().interaction,
            Some(InteractionView::Dialogue(d)) if !d.awaiting_advance() && d.text()=="Ae"));
    // Between advance points, input can reveal but cannot finish the speech.
    assert_eq!(
        vm.reading
            .handle_local_input(vm.reading.root_owner(), InputAction::Advance(id))
            .unwrap(),
        InputOutcome::Revealed
    );
    assert_eq!(
        vm.reading
            .handle_local_input(vm.reading.root_owner(), InputAction::Advance(id))
            .unwrap(),
        InputOutcome::Pending
    );
    assert!(vm.reading.take_completion().is_none());
    let cue = vm
        .stage()
        .nodes()
        .find_map(|node| match &node.kind {
            reel_ui::stage::NodeKind::Button {
                label: Some(label), ..
            } if label == "continue" => Some(node.id),
            _ => None,
        })
        .unwrap();
    vm.click(cue).unwrap();
    models::drive(&mut vm, true);
    assert!(matches!(vm.reading.view().interaction,
            Some(InteractionView::Dialogue(d)) if d.id()==id && d.awaiting_advance()
                && d.text()=="Aé\nC" && d.lines()[0].visible_text()=="Aé"));
    advance(&mut vm.reading);
    models::drive(&mut vm, true);
    assert!(matches!(vm.reading.view().interaction,
            Some(InteractionView::Dialogue(d)) if d.id()==id && d.awaiting_advance() && d.text()=="Aé\nCD"));
    advance(&mut vm.reading);
    models::drive(&mut vm, true);
    assert!(
        vm.stage()
            .nodes()
            .any(|node| node.kind == reel_ui::stage::NodeKind::Text("completed".into()))
    );
    vm.finish(&mut None).unwrap();
}

const CLEAR_ASSERTIONS: &str = r#"
fn assert_clear(d, active) {
    if d.lines.len()!=0 || d.current_line_ids.len()!=0 || d.text!="" || d.speaker_name!="" {
        throw "clear retained visible dialogue";
    }
    if d.speaker_id!=null || d.content_id!=null || d.reveal!=0 || d.read || d.ready {
        throw "clear retained display identity or progress";
    }
    if d.active!=active {throw "clear changed interaction ownership";}
}
"#;

fn assert_no_old_body(vm: &Session, body: &str) {
    assert!(
        !vm.stage()
            .nodes()
            .any(|node| { node.kind == reel_ui::stage::NodeKind::Text(body.into()) })
    );
}

#[test]
fn clear_during_wait_preserves_advance_and_clears_display() {
    let code = format!(
        r#"{CLEAR_ASSERTIONS}
        fn opening() {{
            let d=game.dialogue();let history=game.history();
            stage.replace(column(){{
                text(value:bind(d.text),reveal:bind(d.reveal));
                view(||column(){{for row in d.lines{{text(value:bind(row.text));}}}});
                button("clear",on_click:||{{
                    let group=history[0];d.clear();assert_clear(d,true);
                    if d.advance_requested || history.len()!=1 || history[0]!=group {{
                        throw "clear altered history or retained request";
                    }}
                }});
            }});
            narrator("Waiting body");
            assert_clear(d,false);
            stage.replace(text("resumed"));await completion();
        }}"#
    );

    let mut vm = models::prepared(&code);
    models::drive(&mut vm, false);
    let id = vm.reading.view().interaction.unwrap().id();
    let pending = vm.fg.scheduler.interaction().unwrap().wait;
    vm.reading
        .handle_local_input(vm.reading.root_owner(), InputAction::Advance(id))
        .unwrap();
    models::drive(&mut vm, false);
    let clear = vm
        .stage()
        .nodes()
        .find_map(|node| match &node.kind {
            reel_ui::stage::NodeKind::Button {
                label: Some(label), ..
            } if label == "clear" => Some(node.id),
            _ => None,
        })
        .unwrap();
    assert!(vm.click(clear).unwrap());
    models::drive(&mut vm, true);
    assert_eq!(vm.fg.scheduler.interaction().unwrap().wait, pending);
    assert_eq!(vm.reading.view().interaction.unwrap().id(), id);
    assert!(
        matches!(vm.reading.view().interaction, Some(InteractionView::Dialogue(d))
            if !d.advance_requested() && d.awaiting_advance())
    );
    vm.reading
        .advance_reveal(
            vm.reading.root_owner(),
            id,
            std::time::Duration::from_secs(1),
            30.,
        )
        .unwrap();
    models::drive(&mut vm, true);
    assert_no_old_body(&vm, "Waiting body");
    advance(&mut vm.reading);
    models::drive(&mut vm, true);
    assert!(
        vm.stage()
            .nodes()
            .any(|node| { node.kind == reel_ui::stage::NodeKind::Text("resumed".into()) })
    );
    assert_eq!(vm.reading.view().history.len(), 1);
}
