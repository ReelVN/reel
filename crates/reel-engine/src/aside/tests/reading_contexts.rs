//! Real pages exercise moved reading data and the same retained observable models.
use super::*;
use crate::{InputOutcome, InteractionView};
use reel_ui::stage::NodeKind;

fn advance(vm: &mut Session) {
    let id = vm.reading.view().interaction.unwrap().id();
    for _ in 0..2 {
        if vm
            .reading
            .handle_local_input(vm.reading.root_owner(), InputAction::Advance(id))
            .unwrap()
            == InputOutcome::Completed
        {
            break;
        }
    }
    models::drive(vm, true);
}

fn has_text(vm: &Session, text: &str) -> bool {
    vm.stage()
        .nodes()
        .any(|n| n.kind == NodeKind::Text(text.into()))
}

#[test]
fn reading_nested_page_restores_original_models_open_speech_and_shared_delay() {
    let code = r#"use reel::types::{Reading,Scope};
    fn opening() {
        let parent:Reading=game.reading().set_auto(true,delay:3,condition:false).pause(true);
        let dialogue=game.dialogue();let choice=game.choice();let history=game.history();
        let line=narrator(rich("parent"),wait:false);
        let saved={child:null};
        let result=reading(body:|page:Scope| {
            let child:Reading=game.reading();saved.child=child;
            if child==parent || child.auto || child.paused || child.skipping || !child.auto_ready
                || child.delay!=3 || game.history().len()!=0 || game.dialogue().active {
                throw "fresh reading";
            }
            if parent.pause(false).set_auto(delay:5)!=parent || child.paused || child.auto
                || child.delay!=5 || parent.paused || !parent.auto || parent.auto_ready {
                throw "receiver escaped its context";
            }
            scope(body:|| {
                if game.reading()!=child || game.history()!=game.history() {throw "scope copied reading";}
            });
            narrator("child checkpoint");
            42
        });
        if result!=42 || game.reading()!=parent || game.dialogue()!=dialogue
            || game.choice()!=choice || game.history()!=history || history.len()!=1
            || dialogue.text.plain!="parent" || dialogue.content_id==null
            || !parent.auto || parent.paused || parent.delay!=5 || parent.auto_ready {
            throw "parent was rebuilt or polluted";
        }
        let mut retired=0;
        try {saved.child.pause(false);}catch error{retired+=1;}
        if retired!=1 || saved.child.paused || saved.child.auto {throw "retired reading changed final values";}
        line.wait();
        if history.len()!=1 || history[0].text.plain!="parent" {throw "history replaced";}
        stage.replace(text("reading complete"));
    }"#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, true);
    assert!(matches!(vm.reading.view().interaction,
            Some(InteractionView::Dialogue(d)) if d.text()=="child checkpoint"));
    assert_eq!(vm.reading.fg.parked_readings.len(), 1);
    advance(&mut vm);
    assert!(matches!(vm.reading.view().interaction,
            Some(InteractionView::Dialogue(d)) if d.text()=="parent"));
    assert!(vm.reading.fg.parked_readings.is_empty());
    assert_eq!(vm.reading.read_progress().ids().count(), 1);
    advance(&mut vm);
    assert!(
        vm.stage()
            .nodes()
            .any(|n| n.kind == NodeKind::Text("reading complete".into()))
    );
    assert_eq!(vm.reading.read_progress().ids().count(), 2);
    assert_eq!(vm.reading.view().history.len(), 1);
    assert!(vm.fg.narratives.frames.is_empty());
}

#[test]
fn reading_accepts_completed_main_awaits_without_confusing_scheduler_wait_with_interaction() {
    let code = r#"fn opening() {
        let worker=spawn(||17);
        if await worker!=17 {throw "task result";}
        if reading(body:||41)!=41 {throw "reading after task await";}
        let value=scope(body:|| {
            let ready=completion();spawn(||ready.resolve(29));await ready
        });
        if value!=29 || reading(body:||43)!=43 {throw "reading after scope completion";}
        stage.replace(text("await then reading"));
    }"#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, true);
    assert!(has_text(&vm, "await then reading"));
    assert!(vm.fg.narratives.frames.is_empty());
    assert!(vm.reading.fg.parked_readings.is_empty());
}

#[test]
fn reading_outer_finish_handles_nested_wait_with_original_result_identity() {
    let code = r#"fn opening() {
        let parent=game.reading();let history=game.history();
        let root=column();stage.replace(root);
        let expected={page:"title"};let state={runs:0};
        let result=reading(body:|outer| {
            game.reading().set_auto(true,condition:false).pause(true);
            outer.add(root,button("leave nested",on_click:||outer.finish(expected)));
            reading(body:|| {
                state.runs+=1;game.reading().set_auto(delay:7);
                narrator("nested checkpoint");throw "child body continued";
            });
            throw "parent body continued";
        });
        if result!=expected || state.runs!=1 || game.reading()!=parent || game.history()!=history
            || history.len()!=0 || parent.paused || parent.auto || !parent.auto_ready
            || parent.delay!=7 {throw "restored reading exit";}
        root.add(text("saved exit"));
    }"#;

    let mut vm = models::prepared(code);
    models::drive(&mut vm, true);
    let button = stage_driver::button(&vm, "leave nested");
    vm.click(button).unwrap();
    for _ in 0..10_000 {
        if vm
            .fg.scopes
            .live
            .iter()
            .any(|s| matches!(s.exit, Some(crate::aside::scopes::ScopeExit::Finish)))
        {
            break;
        }
        match stage_driver::step_one_instruction(&mut vm) {
            SessionStep::Vm(RunOutcome::HostCall(ticket)) => {
                vm.dispatch(&mut None, ticket, "en", NativeBudget::Exact(32))
                    .unwrap();
            }
            SessionStep::Vm(RunOutcome::Fault(id)) => {
                panic!("before reading exit: {:?}", vm.vm.delivery_fault(id))
            }
            _ => {}
        }
    }
    assert!(
        vm.fg.scopes
            .live
            .iter()
            .any(|s| matches!(s.exit, Some(crate::aside::scopes::ScopeExit::Finish)))
    );
    assert_eq!(vm.reading.fg.parked_readings.len(), 2);
    collect(&mut vm);
    models::drive(&mut vm, true);
    assert!(has_text(&vm, "saved exit"));
    assert_eq!(vm.stage().nodes().count(), 2);
    assert!(vm.reading.view().interaction.is_none());
    assert!(vm.reading.fg.parked_readings.is_empty());
    assert!(vm.fg.narratives.frames.is_empty());
}

#[test]
fn reading_scope_budget_failures_preserve_parent_for_cold_and_warm_admission() {
    for warm in [false, true] {
        let warmup = if warm { "reading(body:||{});" } else { "" };
        let code = format!(
            r#"fn opening(){{game.reading();{warmup}
                game.reading().set_skip(true,unread:true,after_choices:true);
                reading(body:||{{}});
            }}"#
        );
        let mut vm = models::prepared(&code);
        let mut entries = 0;
        let ticket = loop {
            let RunOutcome::HostCall(ticket) = next(&mut vm) else {
                panic!("reading admission");
            };
            if native_symbol(&vm, ticket) == "reel::reading" && ticket.input == NativeInput::Entry {
                entries += 1;
                if entries == if warm { 2 } else { 1 } {
                    break ticket;
                }
            }
            vm.dispatch(&mut None, ticket, "en", NativeBudget::Exact(32))
                .unwrap();
        };
        let before = vm.reading.reading();
        let next_id = vm.reading.next_reading;
        let roots = vm.vm.heap().stats().roots;
        let usage = vm.vm.heap().budget_usage();
        let reservation = usage.reserve(usage.remaining_bytes()).unwrap();
        assert!(
            vm.dispatch(&mut None, ticket, "en", NativeBudget::Exact(32))
                .is_err()
        );
        assert_eq!(vm.reading.reading(), before);
        assert_eq!(vm.reading.next_reading, next_id);
        assert!(vm.reading.fg.parked_readings.is_empty());
        assert!(vm.fg.narratives.frames.is_empty());
        assert!(vm.fg.scopes.live.is_empty());
        assert!(vm.fg.narratives.current.is_some());
        assert_eq!(vm.vm.heap().stats().roots, roots);
        drop(reservation);
        collect(&mut vm);
        vm.dispatch(&mut None, ticket, "en", NativeBudget::Exact(32))
            .unwrap();
        models::drive(&mut vm, false);
        assert!(vm.reading.fg.parked_readings.is_empty());
    }
}
