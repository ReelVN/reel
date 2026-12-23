//! Real source and ASB loads preserve old reading contents in current views.
use super::*;
use crate::aside::tests::scene_driver::{self, advance};
use crate::{
    Epoch, InputAction, InteractionView, SessionId,
    aside::{
        NativeBudget, RunOutcome, SessionBudget, VmLimits,
        checkpoint::{CheckpointLoad, CheckpointRecord},
    },
};

const HEADER: &str = r#"
use std::resume::{state,root,flow,point};
class World { let mut reward:int=0; }
state(World,"world");root(main,"game");
"#;

fn program(body: &str, boot: &str) -> String {
    format!(
        r#"{HEADER}
        fn main(state:World=model(World())){{reading(||{{
            let dialogue=game.dialogue();let history=game.history();let choice=game.choice();
            stage.replace(stack(){{text(derive(||dialogue.text));}});
            {boot}
            run_flow(story,state)
        }})}}
        fn story(state:World){{flow("story");{body}}}
    "#
    )
}

fn loaded(code: &str, version: u64, encoded: bool) -> (Session, SessionVm) {
    let story = scene_driver::compile_checkpoint_story(code, "reading_resume", version, encoded);
    let initializer = story.initializer;
    let session = Session::new(SessionId(632), Epoch(version)).unwrap();
    let mut vm = SessionVm::load_story(&session, story, VmLimits::default()).unwrap();
    vm.start(&session, initializer).unwrap();
    (session, vm)
}

#[track_caller]
fn next(vm: &mut SessionVm, session: &mut Session) -> RunOutcome {
    scene_driver::next_vm_outcome(vm, session, SessionBudget::RetryMinimum, 100_000)
}

fn settle(vm: &mut SessionVm, session: &mut Session) -> RunOutcome {
    loop {
        match next(vm, session) {
            RunOutcome::HostCall(ticket) => {
                vm.dispatch(session, ticket, "en", NativeBudget::RetryMinimum(128))
                    .unwrap();
            }
            outcome => {
                vm.sync_reading(session).unwrap();
                return outcome;
            }
        }
    }
}

fn started(code: &str, encoded: bool) -> (Session, SessionVm) {
    let (mut session, mut vm) = loaded(code, 1, encoded);
    start_root(&mut session, &mut vm);
    (session, vm)
}

fn start_root(session: &mut Session, vm: &mut SessionVm) {
    assert!(matches!(settle(vm, session), RunOutcome::Returned(_)));
    vm.discard_delivery(session).unwrap();
    vm.start_root(session, None).unwrap();
    assert!(matches!(settle(vm, session), RunOutcome::Waiting(_)));
}

fn capture(vm: &mut SessionVm, session: &Session) -> CheckpointRecord {
    let mut capture = vm.capture_checkpoint_begin(session).unwrap();
    assert!(
        !capture
            .step(vm, session, NativeBudget::Exact(0), 1)
            .unwrap()
    );
    let mut steps = 0;
    while !capture
        .step(vm, session, NativeBudget::RetryMinimum(1), 1)
        .unwrap()
    {
        steps += 1;
        assert!(steps < 100_000);
    }
    let saved = capture.finish(vm).unwrap();
    let mut bytes = Vec::new();
    saved.record().write_to(&mut bytes).unwrap();
    CheckpointRecord::decode(&bytes).unwrap()
}

fn restore(
    code: &str,
    encoded: bool,
    record: CheckpointRecord,
) -> Result<(Session, SessionVm), CheckpointError> {
    let (mut session, mut vm) = loaded(code, 2, encoded);
    let mut load = CheckpointLoad::new(record, &vm)?;
    assert!(
        scene_driver::drive_checkpoint_load(&mut load, &mut vm, &mut session, 100_000)?,
        "reading load exceeded its work budget"
    );
    Ok((session, vm))
}

fn dialogue(session: &Session) -> &crate::DialogueInteraction {
    match session.view().interaction.unwrap() {
        InteractionView::Dialogue(dialogue) => dialogue,
        _ => panic!("expected restored dialogue"),
    }
}

#[test]
fn checkpoint_keeps_rich_text_in_live_dialogue_bindings() {
    let code = program(
        r#"
        let content = rich("[i]styled[/i]");
        narrator(content);
        narrator(content.plain + ": " + content.markup);
        "#,
        "",
    );
    let (session, mut vm) = started(&code, true);
    let record = capture(&mut vm, &session);
    let (mut session, mut vm) = restore(&code, true, record).unwrap();
    assert_eq!(dialogue(&session).text(), "styled");
    advance(&mut session);
    assert!(matches!(
        settle(&mut vm, &mut session),
        RunOutcome::Waiting(_)
    ));
    assert_eq!(dialogue(&session).text(), "styled: [i]styled[/i]");
}

#[test]
fn saved_enum_payload_keeps_named_fields_across_declaration_reorder() {
    let story = program(
        r#"
        state.selection = Menu.Load(slot: 37, hint: "saved");
        point("captured"); narrator("Before");
        match state.selection {
            Menu.Back => narrator("unexpected unit case"),
            Menu.Load { slot, hint } => narrator(f"{hint} {slot}"),
        };
        "#,
        "",
    );
    let before = story.replace(
        "class World { let mut reward:int=0; }",
        "enum Menu { Back, Load(slot: int, hint: string) }\nclass World { let mut selection: Menu = Menu.Back; }",
    );
    let after = story.replace(
        "class World { let mut reward:int=0; }",
        "enum Menu { Load(hint: string, slot: int), Back }\nclass World { let mut selection: Menu = Menu.Back; }",
    );
    for encoded in [false, true] {
        let (session, mut vm) = started(&before, encoded);
        let record = capture(&mut vm, &session);
        let (mut session, mut vm) = restore(&after, encoded, record).unwrap();
        assert_eq!(dialogue(&session).text(), "Before");
        advance(&mut session);
        assert!(matches!(
            settle(&mut vm, &mut session),
            RunOutcome::Waiting(_)
        ));
        assert_eq!(dialogue(&session).text(), "saved 37");
    }
}

#[test]
fn restored_history_rows_expose_media_for_games() {
    let script = program(
        r#"
        game.record("Unvoiced line");
        game.record("Two voices", voice: ["first.ogg", "second.ogg"], portrait: {pose: "smile"});
        let speech = narrator("Custom replay note", wait: false);
        speech.note_history({path: "fragment.ogg", volume: 0.75});
        point("saved"); speech.wait();
        let groups = game.history();
        let plain = groups[0].lines.top();
        if plain.voices.len() != 0 || plain.notes.len() != 0 || plain.portrait != null {
            throw "unvoiced history media";
        }
        let recorded = groups[1].lines.top();
        if recorded.voice != "first.ogg" || recorded.voices.len() != 2
            || recorded.voices[0] != "first.ogg" || recorded.voices[1] != "second.ogg"
            || recorded.portrait.pose != "smile" {
            throw "restored history tracks and portrait";
        }
        let notes = groups[2].lines.top().notes;
        if notes.len() != 1 || notes[0].path != "fragment.ogg" || notes[0].volume != 0.75 {
            throw "restored note payload";
        }
        42
        "#,
        "",
    );
    let (session, mut vm) = started(&script, true);
    let record = capture(&mut vm, &session);
    let (mut session, mut vm) = restore(&script, true, record).unwrap();
    advance(&mut session);
    let outcome = settle(&mut vm, &mut session);
    let RunOutcome::Returned(delivery) = outcome else {
        panic!("restored history was unreadable: {outcome:?}");
    };
    assert_eq!(vm.vm().delivery_value(delivery).unwrap().as_int(), Some(42));
}

#[test]
fn current_root_keeps_old_page_pruned_history_and_partial_reveal_source_asb() {
    let a = program(
        r#"
        state.reward+=5;
        point("previous");narrator("Old visible row");
        game.reading().clear_history();
        point("saved");narrator("A旧正文ABCDE");
        state.reward+=1;state.reward
    "#,
        "",
    );
    let b = program(
        r#"
        state.reward+=500;
        point("previous");narrator("Changed earlier row");
        point("saved");narrator("B changed wording");
        state.reward+=2;state.reward
    "#,
        "game.reading().set_auto(condition:false).pause(true);",
    );
    for encoded in [false, true] {
        let (mut session, mut vm) = started(&a, encoded);
        advance(&mut session);
        assert!(matches!(
            settle(&mut vm, &mut session),
            RunOutcome::Waiting(_)
        ));
        let old_id = session.view().interaction.unwrap().id();
        session
            .reveal_more(session.root_owner(), old_id, 3)
            .unwrap();
        vm.sync_reading(&session).unwrap();
        let record = capture(&mut vm, &session);
        let (mut session, mut vm) = restore(&b, encoded, record).unwrap();
        assert_eq!(dialogue(&session).text(), "A旧正文ABCDE");
        assert_eq!(dialogue(&session).lines()[0].visible_text(), "A旧正");
        assert_eq!(session.view().history.len(), 1);
        assert_eq!(
            session.view().history[0].lines()[0].content().fallback(),
            "A旧正文ABCDE"
        );
        assert!(session.reading().paused());
        assert!(!session.reading().auto_ready());
        let display = vm.checkpoint_display().unwrap();
        assert_eq!(display.lines.len(), 2);
        assert_eq!(display.lines[0].fallback_text(), "Old visible row");
        assert_eq!(display.lines[1].visible_text(), "A旧正");
        assert_ne!(dialogue(&session).id().epoch(), old_id.epoch());
        assert_eq!(dialogue(&session).id().generation(), old_id.generation());
        assert_eq!(
            vm.scheduler.interaction().unwrap().interaction,
            dialogue(&session).id()
        );
        session.pause_reading(false);
        advance(&mut session);
        let result = settle(&mut vm, &mut session);
        let RunOutcome::Returned(delivery) = result else {
            panic!("restored story failed: {result:?}");
        };
        assert_eq!(vm.vm.delivery_value(delivery).unwrap().as_int(), Some(7));
    }
}

#[test]
fn choice_reuses_current_key_values_and_preserves_saved_options_source_asb() {
    let a = program(
        r#"
        state.reward+=3;point("choice");
        let result=choose([{key:"left",label:"A left"},{key:"right",label:"A right"}]);
        if result!="right"{throw "wrong saved option";}state.reward
    "#,
        "",
    );
    let b = program(
        r#"
        state.reward+=100;point("choice");
        let result=choose([{key:"right",label:"B right"},{key:"left",label:"B left"}]);
        if result!="right"{throw "wrong resumed key";}state.reward+7
    "#,
        "",
    );
    assert_saved_choice_returns_original_key(&a, &b);
}

#[test]
fn loop_built_choice_recovers_at_an_automatic_point_source_asb() {
    let a = program(
        r#"
        state.reward+=3;
        let options=[];
        for (key, label) in [("left","A left"),("right","A right")] {
            options.append({key,label});
        }
        let result=choose(options);
        if result!="right"{throw "wrong saved option";}state.reward
    "#,
        "",
    );
    let b = program(
        r#"
        state.reward+=100;
        let options=[];
        for (key, label) in [("right","B right"),("left","B left")] {
            options.append({key,label});
        }
        let result=choose(options);
        if result!="right"{throw "wrong resumed key";}state.reward+7
    "#,
        "",
    );
    assert_saved_choice_returns_original_key(&a, &b);
}

fn assert_saved_choice_returns_original_key(a: &str, b: &str) {
    for encoded in [false, true] {
        let (session, mut vm) = started(a, encoded);
        let record = capture(&mut vm, &session);
        let (mut session, mut vm) = restore(b, encoded, record).unwrap();
        let InteractionView::Choice(choice) = session.view().interaction.unwrap() else {
            panic!("choice missing");
        };
        assert_eq!(choice.options()[0].label(), "A left");
        let selected = choice.options()[1].id().clone();
        session
            .handle_local_input(session.root_owner(), InputAction::Select(selected))
            .unwrap();
        let RunOutcome::Returned(delivery) = settle(&mut vm, &mut session) else {
            panic!("choice did not finish");
        };
        assert_eq!(vm.vm.delivery_value(delivery).unwrap().as_int(), Some(10));
    }
}

#[test]
fn failed_choice_key_reservation_releases_the_decoder_root() {
    let limits = aside_vm::HeapLimits {
        max_roots: 1,
        ..Default::default()
    };
    let mut heap = Heap::new(aside_vm::SessionEpoch(1), limits).unwrap();
    let array = heap.alloc_array(&[Value::NULL]).unwrap();
    assert!(matches!(
        ChoiceKeys::new(&mut heap, array, RootOwner(1)),
        Err(AdapterError::Heap(aside_vm::HeapError::RootCapacity))
    ));
    assert_eq!(heap.stats().roots, 0);
}

#[test]
fn interrupted_and_rejected_choice_loads_release_the_decoder_and_retained_keys() {
    let a = program(r#"point("choice");choose([{key:"old",label:"Old"}]);0"#, "");
    let b = program(r#"point("choice");choose([{key:"new",label:"New"}]);0"#, "");
    let (session, mut vm) = started(&a, false);
    let record = capture(&mut vm, &session);
    for interrupt in [true, false] {
        let (mut session, mut vm) = loaded(&b, 2, false);
        let mut load = CheckpointLoad::new(record.clone(), &vm).unwrap();
        let ticket = (0..100_000)
            .find_map(|_| {
                assert!(
                    !scene_driver::drive_checkpoint_load(&mut load, &mut vm, &mut session, 1)
                        .unwrap()
                );
                let ticket = vm.scheduler.ticket()?;
                matches!(vm.scheduler.reader(), Some(CallReader::RestoredChoice(_)))
                    .then_some(ticket)
            })
            .expect("key matching must keep the ticket across one-unit grants");
        let roots = vm.vm.heap().stats().roots;
        if interrupt {
            vm.scheduler
                .retire_issued(vm.vm.heap_mut(), ticket.task)
                .unwrap();
            assert!(vm.scheduler.ticket().is_none());
        } else {
            let error =
                scene_driver::drive_checkpoint_load(&mut load, &mut vm, &mut session, 100_000)
                    .unwrap_err();
            assert!(
                error.to_string().contains("saved choice key is absent"),
                "{error}"
            );
            assert!(vm.scheduler.reader().is_none());
        }
        assert_eq!(vm.vm.heap().stats().roots + 2, roots);
        assert!(vm.scheduler.interaction().is_none());
    }
}

#[test]
fn speech_wait_restores_its_receiver_and_segment_without_replaying_narrator_source_asb() {
    let a = program(
        r#"
        point("speech");let speech=narrator("A staged segment",wait:false);
        state.reward+=9;point("segment");let same=speech.wait();
        if same!=speech{throw "receiver identity";}state.reward
    "#,
        "",
    );
    let b = program(
        r#"
        point("speech");let speech=narrator("B replacement segment",wait:false);
        state.reward+=900;point("segment");let same=speech.wait();
        if same!=speech{throw "restored receiver identity";}state.reward+1
    "#,
        "",
    );
    for encoded in [false, true] {
        let (session, mut vm) = started(&a, encoded);
        let record = capture(&mut vm, &session);
        let (mut session, mut vm) = restore(&b, encoded, record).unwrap();
        assert_eq!(dialogue(&session).text(), "A staged segment");
        assert_eq!(session.view().history.len(), 1);
        advance(&mut session);
        let RunOutcome::Returned(delivery) = settle(&mut vm, &mut session) else {
            panic!("speech did not finish");
        };
        assert_eq!(vm.vm.delivery_value(delivery).unwrap().as_int(), Some(10));
    }
}

#[test]
fn inferred_speech_wait_restores_after_script_edits() {
    let before = program(
        r#"
        state.reward += 9;
        let prepared = stage_speech(state.reward == 9);
        let prior = prepared.speech;
        let speech = if prior != null { prior } else { stage_speech(true).speech };
        let resumed = speech.wait();
        if resumed != speech { throw "receiver identity"; }
        state.reward + 1
    "#,
        "",
    ) + r#"
        fn stage_speech(visible: bool) -> dict {
            { speech: if visible { narrator("Original segment.", wait:false) } else { null } }
        }
    "#;
    let after = before
        .replace("Original segment.", "Edited segment.")
        .replace("state.reward + 1", "state.reward + 2");
    for encoded in [false, true] {
        let (session, mut vm) = started(&before, encoded);
        let record = capture(&mut vm, &session);
        let (mut session, mut vm) = restore(&after, encoded, record).unwrap();
        assert_eq!(dialogue(&session).text(), "Original segment.");
        assert_eq!(session.view().history.len(), 1);
        advance(&mut session);
        let RunOutcome::Returned(delivery) = settle(&mut vm, &mut session) else {
            panic!("inferred speech did not finish");
        };
        assert_eq!(vm.vm.delivery_value(delivery).unwrap().as_int(), Some(11));
    }
}

#[test]
fn staged_group_restores_both_speakers_at_an_automatic_wait() {
    let before = program(
        r#"
        state.reward += 9;
        let speech = say([ada.line("First voice"), teo.line("Second voice")], wait:false);
        speech.wait();
        state.reward + 1
    "#,
        "",
    ) + r#"
        let ada = character("Ada", id:"ada");
        let teo = character("Teo", id:"teo");
    "#;
    let after = before
        .replace("Second voice", "Current wording")
        .replace("state.reward + 1", "state.reward + 2");
    for encoded in [false, true] {
        let (session, mut vm) = started(&before, encoded);
        let record = capture(&mut vm, &session);
        let (mut session, mut vm) = restore(&after, encoded, record).unwrap();
        let lines = dialogue(&session).lines();
        assert_eq!(lines[0].speaker_id(), Some("ada"));
        assert_eq!(lines[1].speaker_id(), Some("teo"));
        assert_eq!(lines[1].content().fallback(), "Second voice");
        assert_eq!(session.view().history.len(), 1);
        advance(&mut session);
        let RunOutcome::Returned(delivery) = settle(&mut vm, &mut session) else {
            panic!("group did not finish");
        };
        assert_eq!(vm.vm.delivery_value(delivery).unwrap().as_int(), Some(11));
    }
}

#[test]
fn completed_dialogue_resumes_once_without_requesting_another_advance() {
    let a = program(
        r#"state.reward+=4;point("line");narrator("Completed A");state.reward"#,
        "",
    );
    let b = program(
        r#"
        state.reward+=400;point("line");narrator("Changed B");
        let d = game.dialogue();
        if d.active || d.ready || d.advance_requested || !d.read || d.text != "Completed A" {
            throw "lost completed page";
        }
        state.reward+2
        "#,
        "",
    );
    let (mut first, _) = started(&a, true);
    advance(&mut first);
    let (mut session, mut vm) = loaded(&a, 1, true);
    session.read_progress = first.read_progress;
    start_root(&mut session, &mut vm);
    assert!(dialogue(&session).previously_read());
    advance(&mut session);
    assert!(session.completion_pending());
    let record = capture(&mut vm, &session);
    let (mut session, mut vm) = restore(&b, true, record).unwrap();
    assert!(session.view().interaction.is_none());
    assert!(vm.checkpoint_display().unwrap().lines[0].playback_complete());
    let RunOutcome::Returned(delivery) = settle(&mut vm, &mut session) else {
        panic!("completed wait did not resume");
    };
    assert_eq!(vm.vm.delivery_value(delivery).unwrap().as_int(), Some(6));
}

#[test]
fn cleared_speech_page_stays_cleared_while_restored_wait_reveals_and_advances() {
    let a = program(
        r#"
        point("speech");let speech=narrator("Hidden A",wait:false);game.dialogue().clear();
        point("segment");speech.wait();42
    "#,
        "",
    );
    let b = program(
        r#"
        point("speech");let speech=narrator("Changed B",wait:false);game.dialogue().clear();
        point("segment");speech.wait();
        let d = game.dialogue();
        if !d.active || !d.advance_requested || d.ready || d.reveal != 0 || d.text != "" {
            throw "cleared speech lost its input or exposed text";
        }
        43
    "#,
        "",
    );
    let (session, mut vm) = started(&a, false);
    let record = capture(&mut vm, &session);
    let (mut session, mut vm) = restore(&b, false, record).unwrap();
    assert!(vm.checkpoint_display().unwrap().cleared);
    assert!(vm.checkpoint_display().unwrap().lines.is_empty());
    let id = session.view().interaction.unwrap().id();
    session.reveal_more(session.root_owner(), id, 2).unwrap();
    vm.sync_reading(&session).unwrap();
    assert!(vm.checkpoint_display().unwrap().cleared);
    assert!(vm.checkpoint_display().unwrap().lines.is_empty());
    advance(&mut session);
    let RunOutcome::Returned(delivery) = settle(&mut vm, &mut session) else {
        panic!("cleared wait did not resume");
    };
    assert_eq!(vm.vm.delivery_value(delivery).unwrap().as_int(), Some(43));
}
