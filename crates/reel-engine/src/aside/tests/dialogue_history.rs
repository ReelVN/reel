use super::*;
use crate::{HistoryInput, InteractionView};
use reel_ui::stage::NodeKind;

fn advance(vm: &mut Session) {
    reveal_and_advance(&mut vm.reading);
    models::drive(vm, true);
    collect(vm);
}

#[test]
fn history_configuration_controls_live_readings_and_validates_before_changes() {
    let code = r#"
    fn opening() {
        game.configure(history_limit: 500, history_bytes: 2097152);
        let history = game.history();
        for index in 0..500 { game.record(f"recorded {index}"); }
        if history.len() != 500 { throw "configured larger history was trimmed"; }
        let mut errors = 0;
        try { game.configure(history_limit: -1); } catch error { errors += 1; }
        try { game.configure(history_limit: 40, history_bytes: 0); } catch error { errors += 1; }
        if errors != 2 || history.len() != 500 { throw "invalid policy changed retention"; }
        reading(|| {
            game.record("nested");
            game.configure(history_limit: 40);
            if history.len() != 40 { throw "parked history lost its configured suffix"; }
        });
        if history.len() != 40 || history[0].text != "recorded 460" || history[39].text != "recorded 499" {
            throw "suspended reading did not follow current policy";
        }
        game.record("recorded 500");
        if history.len() != 40 || history[0].text != "recorded 461" {
            throw "a single new line dropped more than one old line";
        }
        game.configure(history_limit: 0);
        game.record("unretained");
        if history.len() != 0 { throw "disabled history retained rows"; }
        let speech = narrator("finished", wait: false);
        speech.append(" appended", history: "unretained append", wait: false);
        if history.len() != 0 { throw "open dialogue rebuilt disabled history"; }
        speech.wait();
    }
    "#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, true);
    assert_eq!(vm.reading.history_limits().max_lines, 0);
    assert_eq!(vm.reading.history_limits().max_bytes, 2097152);
    assert!(vm.reading.view().history.is_empty());
    let Some(InteractionView::Dialogue(dialogue)) = vm.reading.view().interaction else {
        panic!("open dialogue remains available with history disabled");
    };
    assert_eq!(dialogue.text(), "finished appended");
    assert!(dialogue.open);
    let active = dialogue.id();
    let next = vm.reading.next_interaction;
    let mut line = DialogueLineInput {
        speaker_id: None,
        speaker_name: "",
        content_id: "disabled-history-record",
        text: "unretained record".into(),
        history: HistoryInput::Omit,
    };
    vm.reading.record_history(&[line], "en").unwrap();
    assert_eq!(vm.reading.next_interaction, next);
    line.history = HistoryInput::Display;
    vm.reading.record_history(&[line], "en").unwrap();
    assert_eq!(vm.reading.next_interaction, next.map(|next| next + 1));
    line.content_id = "";
    assert_eq!(
        vm.reading.record_history(&[line], "en"),
        Err(SessionError::EmptyContentId)
    );
    assert_eq!(vm.reading.next_interaction, next.map(|next| next + 1));
    assert_eq!(vm.reading.view().interaction.unwrap().id(), active);
}

#[test]
fn clear_history_preserves_observers_and_current_display() {
    let code = r#"
    let history = game.history();
    fn opening() {
        game.record(rich("[b]previous chapter[/b]"));
        let kept = history[0];
        stage.replace(column() {
            text(value: derive(|| f"groups {history.len()}"));
            button("clear", on_click: |event| {
                game.reading().clear_history();
                game.reading().clear_history();
                if history != game.history() || history.len() != 0
                    || kept.text.markup != "[b]previous chapter[/b]" {
                    throw "clear changed identity or retained row";
                }
            });
        });
        narrator("waiting");
        if history.len() != 0 { throw "old history returned"; }
        game.record("next chapter");
        if history.len() != 1 || history[0].text != "next chapter"
            || history[0].group_id == kept.group_id { throw "append after clear"; }
        narrator("end", history: false);
    }
    "#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, true);
    assert_eq!(vm.reading.view().history.len(), 2);
    let active = vm.reading.view().interaction.unwrap().id();
    let button = vm.stage().nodes().find(|node| {
            matches!(&node.kind, NodeKind::Button { label: Some(label), .. } if label == "clear")
        }).unwrap().id;
    assert!(vm.click(button).unwrap());
    models::drive(&mut vm, true);
    assert_eq!(vm.reading.view().interaction.unwrap().id(), active);
    assert!(vm.reading.view().history.is_empty());
    assert!(
        vm.stage()
            .nodes()
            .any(|node| node.kind == NodeKind::Text("groups 0".into()))
    );
    collect(&mut vm);
    advance(&mut vm);
    assert_eq!(vm.reading.view().history.len(), 1);
    assert_eq!(vm.reading.view().history[0].text(), "next chapter");
    assert!(vm.reading.read_progress().ids().next().is_some());
}
