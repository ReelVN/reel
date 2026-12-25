use super::*;
use super::models::{prepared, drive};
use super::super::story::StorySave;
use super::super::saves::SaveResult;

fn select(session: &mut Session, key: &str) {
    let crate::InteractionView::Choice(choice) = session.view().interaction.unwrap() else {
        panic!("expected a decision")
    };
    let id = choice
        .options()
        .iter()
        .find(|o| o.key() == key)
        .unwrap()
        .id()
        .clone();
    session
        .handle_local_input(session.root_owner(), InputAction::Select(id))
        .unwrap();
}

fn replay(vm: &mut SessionVm, s: &mut Session, save: StorySave) -> Result<(), AdapterError> {
    vm.begin_jump(s, save)?;
    assert!(vm.advance_jump(s, "en", SliceBudget::default(), || 0)?);
    vm.commit_jump(s)
}

#[test]
fn chapter_rejects_a_write_through_a_captured_global_before_the_first_effect() {
    let (mut session, mut vm) = prepared(
        r#"
 let mut score=0;
 fn opening(){
 try{story.play("unsafe_write",{});}
 catch error{if score==0{narrator("unchanged");return;}}
 throw "changed caller state";
 }
 fn unsafe_write(state){let add=||{score+=1;};add();}
 "#,
        false,
    );
    drive(&mut vm, &mut session, false);
    assert!(
        matches!(session.view().interaction,Some(crate::InteractionView::Dialogue(d)) if d.text()=="unchanged")
    );
}
#[test]
fn chapter_replays_keys_and_rejects_equal_sequence_score_changes() {
    let source = r#"
        fn opening() {
            let entry = {score: 1};
            let result = story.play("travel", entry, story_ver: 7);
            if result != 4 || entry.score != 1 {throw "entry alias";}
            narrator("returned");
        }
        fn travel(state) {
            story.site("crossroads");
            let way=choose([{key:"north",label:"N"},{key:"west",label:"W"}]);
            if way=="west" { state.score += 3; }
            narrator("home");
            return state.score;
        }"#;
    let (mut s, mut vm) = prepared(source, false);
    let parent = vm.task();
    drive(&mut vm, &mut s, false);
    assert_ne!(vm.task(), parent);
    assert!(vm.scheduler.delivery().is_none() && vm.scheduler.ticket().is_none());
    select(&mut s, "west");
    drive(&mut vm, &mut s, false);
    let mut wire = vec![];
    vm.story_save(&s).unwrap().write_to(&mut wire).unwrap();
    let current = source
        .replace(
            r#"{key:"north",label:"N"},{key:"west",label:"W"}"#,
            r#"{key:"west",label:"西"},{key:"north",label:"北"}"#,
        )
        .replace(
            r#"narrator("home")"#,
            r#"let title=stage.transition(change:||{return "new";},duration:0.2);
 if title!="new" {throw "skipped change";}
 let hints=stage.input();
 await delay(0.1).run();
 narrator("家")"#,
        );
    for (script, valid) in [
        (current.clone(), true),
        (current.replace("+= 3", "+= 5"), false),
        (current.replace("story_ver: 7", "story_ver: 8"), false),
        (current.replace("crossroads", "changed"), false),
    ] {
        let (mut s, mut vm) = prepared(&script, true);
        drive(&mut vm, &mut s, false);
        let previous = s.view().interaction.unwrap().id();
        let task = vm.task();
        let result = replay(&mut vm, &mut s, StorySave::decode(&wire).unwrap());
        assert_eq!(result.is_ok(), valid, "{result:?}");
        if valid {
            assert!(
                matches!(s.view().interaction,Some(crate::InteractionView::Dialogue(d)) if d.text()=="家")
            );
            reveal_and_advance(&mut s);
            assert_eq!(next_scene_line(&mut vm, &mut s), Some("returned"));
        } else {
            assert_eq!(vm.task(), task);
            assert_eq!(s.view().interaction.unwrap().id(), previous);
            select(&mut s, "north");
        }
    }
}

#[test]
fn replay_consumes_external_success_and_failure_once() {
    let source = r#"
        fn opening(){story.play("meta",{});}
        fn meta(state){
            await persistent.write("seen", true);
            try { await persistent.read("bad"); throw "lost error"; }
            catch error { if error!="missing" {throw error;} }
            narrator("saved");
        }"#;
    let (mut s, mut vm) = prepared(source, true);
    let mut last = None;
    for reply in [SaveResult::Done, SaveResult::Failed("missing".into())] {
        drive(&mut vm, &mut s, false);
        let request = vm.take_save_request().unwrap();
        assert!(vm.complete_save_request(request.id, reply).unwrap());
        last = Some(request.id);
    }
    drive(&mut vm, &mut s, false);
    let save = vm.story_save(&s).unwrap();
    assert_eq!(save.event_count(), 2);
    replay(&mut vm, &mut s, save).unwrap();
    assert!(vm.take_save_request().is_none());
    assert!(
        !vm.complete_save_request(last.unwrap(), SaveResult::Done)
            .unwrap()
    );
}

#[test]
fn game_scope_records_only_its_return_and_honors_author_switches() {
    let source = r#"
        fn opening(){story.play("match_game",{score:0});}
        fn match_game(state) {
saves.track_history(true);story.allow_save(false); story.allow_rollback(false);
            narrator("locked");
            story.allow_save(true); story.allow_rollback(true);
let won=story.record("game",||{
 narrator("game");
 return 1+story.record("round",||{return 7;});
});
            state.score+=won;
            narrator("score");
        }"#;
    let (mut s, mut vm) = prepared(source, false);
    drive(&mut vm, &mut s, false);
    assert!(vm.story_save(&s).is_err());
    let locked = s.view().history[0].interaction_id().generation();
    assert!(vm.history_jump(&mut s, locked).is_err());
    models::advance_dialogue(&mut vm, &mut s);
    assert!(vm.story_save(&s).is_err());
    models::advance_dialogue(&mut vm, &mut s);
    let save = vm.story_save(&s).unwrap();
    assert_eq!(save.event_count(), 2);
    let lines = |s: &Session| {
        s.view()
            .history
            .iter()
            .map(|line| line.text().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(lines(&s), ["locked", "score"]);
    replay(&mut vm, &mut s, save).unwrap();
    assert_eq!(lines(&s), ["locked", "score"]);
    assert!(
        matches!(s.view().interaction,Some(crate::InteractionView::Dialogue(d)) if d.text()=="score")
    );
}

#[test]
fn speech_handle_reaches_each_author_wait_once() {
    let (mut s, mut vm) = prepared(
        r#"fn opening(){story.play("chapter",{});}
 fn chapter(data){let line=narrator("A",wait:false);line.wait();line.append("B");narrator("C");}"#,
        false,
    );
    drive(&mut vm, &mut s, false);
    for count in 0..=2 {
        let save = vm.story_save(&s).unwrap();
        assert_eq!(save.event_count(), count);
        replay(&mut vm, &mut s, save).unwrap();
        if count < 2 {
            models::advance_dialogue(&mut vm, &mut s);
        }
    }
    assert!(
        matches!(s.view().interaction,Some(crate::InteractionView::Dialogue(d)) if d.text()=="C")
    );
}

#[test]
fn rollback_keeps_future_until_selection_and_rejects_missing_events() {
    let (mut session, mut vm) = prepared(
        r#"
        fn opening(){story.play("branch",{});}
        fn branch(data){
            saves.track_history(true);
            narrator("before");
            let path=choose([{key:"a",label:"First"},{key:"b",label:"Second"}]);
            if path=="a" {narrator("A");} else {narrator("B");}
        }"#,
        false,
    );
    drive(&mut vm, &mut session, false);
    models::advance_dialogue(&mut vm, &mut session);
    select(&mut session, "a");
    drive(&mut vm, &mut session, false);
    let save = vm.story_save(&session).unwrap();
    let original = session.view().interaction.unwrap().id();
    for change in 0..3 {
        let mut broken = save.clone();
        match change {
            0 => {
                broken.events.pop();
            }
            1 => broken.events.push(broken.events[0].clone()),
            _ => broken.events.swap(0, 1),
        }
        assert!(replay(&mut vm, &mut session, broken).is_err());
        assert_eq!(session.view().interaction.unwrap().id(), original);
    }
    let group = session.view().history[0].interaction_id().generation();
    vm.history_jump(&mut session, group).unwrap();
    assert!(
        vm.advance_jump(&mut session, "en", SliceBudget::default(), || 0)
            .unwrap()
    );
    vm.commit_jump(&mut session).unwrap();
    models::advance_dialogue(&mut vm, &mut session);
    assert_eq!(session.view().history.last().unwrap().text(), "A");
    select(&mut session, "b");
    drive(&mut vm, &mut session, false);
    assert_eq!(
        session
            .view()
            .history
            .iter()
            .map(|g| g.text())
            .collect::<Vec<_>>(),
        ["before", "B"]
    );
}
