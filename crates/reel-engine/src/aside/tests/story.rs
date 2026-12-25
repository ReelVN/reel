use super::*;
use super::models::{prepared, drive};
use super::super::story::StorySave;
use super::super::saves::SaveResult;

fn select(session: &mut Reading, key: &str) {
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

fn replay(vm: &mut Session, save: StorySave) -> Result<(), AdapterError> {
    vm.begin_jump(&mut None, save)?;
    assert!(vm.advance_jump(&mut None, "en", SliceBudget::default(), || 0)?);
    vm.commit_jump(&mut None)
}

#[test]
fn chapter_rejects_a_write_through_a_captured_global_before_the_first_effect() {
    let mut vm = prepared(
        r#"
 let mut score=0;
 fn opening(){
 try{story.play("unsafe_write",{});}
 catch error{if score==0{narrator("unchanged");return;}}
 throw "changed caller state";
 }
 fn unsafe_write(state){let add=||{score+=1;};add();}
 "#,
    );
    drive(&mut vm, false);
    assert!(
        matches!(vm.reading.view().interaction,Some(crate::InteractionView::Dialogue(d)) if d.text()=="unchanged")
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
    let mut vm = prepared(source);
    let parent = vm.task();
    drive(&mut vm, false);
    assert_ne!(vm.task(), parent);
    assert!(vm.scheduler.delivery().is_none() && vm.scheduler.ticket().is_none());
    select(&mut vm.reading, "west");
    drive(&mut vm, false);
    let mut wire = vec![];
    vm.story_save(&None).unwrap().write_to(&mut wire).unwrap();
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
        use std::sync::{Arc, atomic::{AtomicBool, Ordering::Relaxed}};
        // First execution of the transition closure occurs during replay.
        let mut story = source::compile_story(&script, "model", 1, "opening").unwrap();
        let limits = bc::Limits::default();
        let encoded = story.program.encode(limits).unwrap();
        let bytes = encoded.as_bytes().to_vec();
        let pause = Arc::new(AtomicBool::new(false));
        let pending = pause.clone();
        story.program = bc::VerifiedProgram::decode_directory(
            encoded.directory(), bytes.len(), limits, move |at, n| {
                if pending.swap(false, Relaxed) {
                    return Err(std::io::ErrorKind::WouldBlock.into());
                }
                Ok(bytes[at as usize..][..n].to_vec())
            },
        ).unwrap();
        let mut vm = models::start(story);
        drive(&mut vm, false);
        let previous = vm.reading.view().interaction.unwrap().id();
        let task = vm.task();
        let save = StorySave::decode(&wire).unwrap();
        if valid {
            pause.store(true, Relaxed);
            vm.begin_jump(&mut None, save).unwrap();
            assert!(!vm.advance_jump(&mut None, "en", SliceBudget::default(), || 0).unwrap());
            assert!(vm.advance_jump(&mut None, "en", SliceBudget::default(), || 0).unwrap());
            vm.commit_jump(&mut None).unwrap();
            assert!(
                matches!(vm.reading.view().interaction,Some(crate::InteractionView::Dialogue(d)) if d.text()=="家")
            );
            reveal_and_advance(&mut vm.reading);
            assert_eq!(next_scene_line(&mut vm), Some("returned"));
        } else {
            assert!(replay(&mut vm, save).is_err());
            assert_eq!(vm.task(), task);
            assert_eq!(vm.reading.view().interaction.unwrap().id(), previous);
            select(&mut vm.reading, "north");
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
    let mut vm = prepared(source);
    let mut last = None;
    for reply in [SaveResult::Done, SaveResult::Failed("missing".into())] {
        drive(&mut vm, false);
        let request = vm.take_save_request().unwrap();
        assert!(vm.complete_save_request(request.id, reply).unwrap());
        last = Some(request.id);
    }
    drive(&mut vm, false);
    let save = vm.story_save(&None).unwrap();
    assert_eq!(save.event_count(), 2);
    replay(&mut vm, save).unwrap();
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
    let mut vm = prepared(source);
    drive(&mut vm, false);
    assert!(vm.story_save(&None).is_err());
    let locked = vm.reading.view().history[0].interaction_id().generation();
    assert!(vm.history_jump(&mut None, locked).is_err());
    models::advance_dialogue(&mut vm);
    assert!(vm.story_save(&None).is_err());
    models::advance_dialogue(&mut vm);
    let save = vm.story_save(&None).unwrap();
    assert_eq!(save.event_count(), 2);
    let lines = |s: &Reading| {
        s.view()
            .history
            .iter()
            .map(|line| line.text().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(lines(&vm.reading), ["locked", "score"]);
    replay(&mut vm, save).unwrap();
    assert_eq!(lines(&vm.reading), ["locked", "score"]);
    assert!(
        matches!(vm.reading.view().interaction,Some(crate::InteractionView::Dialogue(d)) if d.text()=="score")
    );
}

#[test]
fn speech_handle_reaches_each_author_wait_once() {
    let mut vm = prepared(
        r#"fn opening(){story.play("chapter",{});}
 fn chapter(data){let line=narrator("A",wait:false);line.wait();line.append("B");narrator("C");}"#,
    );
    drive(&mut vm, false);
    for count in 0..=2 {
        let save = vm.story_save(&None).unwrap();
        assert_eq!(save.event_count(), count);
        replay(&mut vm, save).unwrap();
        if count < 2 {
            models::advance_dialogue(&mut vm);
        }
    }
    assert!(
        matches!(vm.reading.view().interaction,Some(crate::InteractionView::Dialogue(d)) if d.text()=="C")
    );
}

#[test]
fn rollback_keeps_future_until_selection_and_rejects_missing_events() {
    let mut vm = prepared(
        r#"
        fn opening(){story.play("branch",{});}
        fn branch(data){
            saves.track_history(true);
            narrator("before");
            let path=choose([{key:"a",label:"First"},{key:"b",label:"Second"}]);
            if path=="a" {narrator("A");} else {narrator("B");}
        }"#,
    );
    drive(&mut vm, false);
    models::advance_dialogue(&mut vm);
    select(&mut vm.reading, "a");
    drive(&mut vm, false);
    let save = vm.story_save(&None).unwrap();
    let original = vm.reading.view().interaction.unwrap().id();
    for change in 0..3 {
        let mut broken = save.clone();
        match change {
            0 => {
                broken.events.pop();
            }
            1 => broken.events.push(broken.events[0].clone()),
            _ => broken.events.swap(0, 1),
        }
        assert!(replay(&mut vm, broken).is_err());
        assert_eq!(vm.reading.view().interaction.unwrap().id(), original);
    }
    let group = vm.reading.view().history[0].interaction_id().generation();
    vm.history_jump(&mut None, group).unwrap();
    assert!(
        vm.advance_jump(&mut None, "en", SliceBudget::default(), || 0)
            .unwrap()
    );
    vm.commit_jump(&mut None).unwrap();
    models::advance_dialogue(&mut vm);
    assert_eq!(vm.reading.view().history.last().unwrap().text(), "A");
    select(&mut vm.reading, "b");
    drive(&mut vm, false);
    assert_eq!(
        vm.reading
            .view()
            .history
            .iter()
            .map(|g| g.text())
            .collect::<Vec<_>>(),
        ["before", "B"]
    );
}
