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

pub(super) fn replay(vm: &mut Session, save: StorySave) -> Result<(), AdapterError> {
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
fn chapter_checks_dynamic_state_methods_and_static_fields() {
    for class in [
        "class Counter { let mut n:int=0; fn go(self){ count+=1; self.n=count; } }",
        "class Counter { static let mut n:int=0; fn go(self){ Counter.n+=1; } }",
    ] {
        let mut vm = prepared(&format!(
            r#"let mut count=0;
            {class}
            fn opening() {{
                try {{ story.play("visit", {{counter:Counter()}}); }}
                catch _error {{ narrator("rejected"); return; }}
            }}
            fn visit(s) {{ s.counter.go(); narrator("ran"); }}"#
        ));
        drive(&mut vm, false);
        assert!(matches!(vm.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "rejected"));
    }
}

#[test]
fn setup_and_chapter_errors_reach_the_parked_caller() {
    let mut vm = prepared(r#"
        class Style { let label: string = "caught"; }
        let style = Style();
        fn setup(s) { if s == 1 { throw "setup"; } null }
        fn visit(s, ctx) { throw style.label; }
        fn opening() {
            story.configure(context: setup);
            try { story.play("visit", 1); }
            catch e { if e != "setup" { throw e; } }
            try { story.play("visit", 2); }
            catch e { narrator(e); }
        }"#);
    drive(&mut vm, false);
    assert!(matches!(vm.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "caught"));
}

#[test]
fn recorded_results_and_errors_do_not_alias_chapter_data() {
    let mut vm = prepared(r#"
        fn opening() { story.play("visit", {items:[1]}); }
        fn visit(s) {
            let result = story.record("items", || { s.items });
            result[0] = 2;
            try { story.record("throw", || { throw s.items; }); }
            catch err { err[0] = 3; }
            narrator(f"{s.items[0]}");
        }"#);
    drive(&mut vm, false);
    let save = vm.story_save(&None).unwrap();
    assert_eq!(save.event_count(), 2);
    replay(&mut vm, save).unwrap();
    assert!(matches!(vm.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "1"));
}

#[test]
fn chapter_reports_the_binding_that_contains_a_live_handle() {
    let mut vm = prepared(r#"
        let theme = { labels: [] };
        fn opening() {
            theme.labels.append(text("live"));
            try { story.play("visit", {}); }
            catch error { narrator(f"{error}"); }
        }
        fn visit(s) { stage.replace(theme.labels[0]); }"#);
    drive(&mut vm, false);
    assert!(matches!(vm.reading.view().interaction,
        Some(crate::InteractionView::Dialogue(d)) if d.text().contains("::theme")));
}

#[test]
fn shared_chapter_tables_reject_writes_through_aliases() {
    let mut vm = prepared(r##"
        let paint = linear_gradient("#ffffff", "#999999");
        class Data { static let db:dict = { rows: [{score: 5}], names: ["one"] }; }
        fn opening() { story.play("visit", {}); }
        fn visit(s) {
            game.reading().set_auto(condition: true).set_skip(false).pause(false);
            s.style = {table: Data.db};
            let db = s.style.table;
            if db != Data.db { throw "copied shared table"; }
            stage.replace(text("label", text_gradient: paint));
            let row = db.rows[0];
            try { row.score += 1; } catch _e {}
            try { row["extra"] = 7; } catch _e {}
            try { db.names.append("two"); } catch _e {}
            if row.score != 5 || row.has_own("extra") || db.names.len() != 1 {
                throw "edited module data";
            }
            narrator(db.names[0]);
        }"##);
    drive(&mut vm, false);
    let save = vm.story_save(&None).unwrap();
    replay(&mut vm, save).unwrap();
    assert!(matches!(vm.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "one"));
}

#[test]
fn chapter_replays_keys_and_rejects_equal_sequence_score_changes() {
    let source = r#"
        fn opening() {
            let entry = {player: {score: 1}};
            let result = story.play("travel", entry, story_ver: 7);
            if result != 4 || entry.player.score != 1 {throw "entry alias";}
            narrator("returned");
        }
        fn travel(state) {
            story.site("crossroads");
            let way=choose([{key:"north",label:"N"},{key:"west",label:"W"}]);
            if way=="west" { state.player.score += 3; }
            narrator("home");
            return state.player.score;
        }"#;
    let mut vm = prepared(source);
    let parent = vm.task();
    drive(&mut vm, false);
    assert_ne!(vm.task(), parent);
    assert!(vm.fg.scheduler.delivery().is_none() && vm.fg.scheduler.ticket().is_none());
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
fn replay_restores_one_clock_and_continues_at_the_next_tick() {
    let mut vm = prepared(r#"
        fn opening() { story.play("visit", {}); }
        fn visit(s) {
            let root = stack();
            stage.replace(root);
            let timer = clock(interval: 0.25, owner: root);
            let other = clock(interval: 2, owner: root);
            spawn(|| { other.next(); }, owner: root);
            if timer.next() != 3 || timer.ticks != 3 || timer.elapsed != 0.75 { throw "missed ticks"; }
            let cue = spawn(|| { await wait(0.05, owner: root); 42 }, owner: root);
            if await cue != 42 { throw "missing cue"; }
            narrator("save");
            if timer.next() != 4 || timer.elapsed != 1 || other.ticks != 0 { throw "clock drift"; }
            narrator("continued");
        }
    "#);
    drive(&mut vm, false);
    activities::advance_clock(&mut vm, 0.75, 32);
    drive(&mut vm, false);
    activities::advance_clock(&mut vm, 0.85, 32);
    drive(&mut vm, false);
    let save = vm.story_save(&None).unwrap();
    replay(&mut vm, save).unwrap();
    models::advance_dialogue(&mut vm);
    let next = vm.logical_time() + 0.25;
    activities::advance_clock(&mut vm, next, 32);
    drive(&mut vm, false);
    assert!(matches!(vm.reading.view().interaction,
        Some(crate::InteractionView::Dialogue(line)) if line.text() == "continued"));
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
        fn opening(){
            let initial = story.record("title", || { 0 });
            story.play("match_game",{score:initial});
        }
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
fn edits_during_dialogue_keep_immutable_class_fields() {
    let mut vm = prepared(r#"
        class State {
            let label: string = "fixed";
            let mut n: int = 0;
            let mut word: string = "shared";
            let mut copy: string = "";
        }
        fn opening() { story.play("visit", State()); }
        fn visit(s: State) {
            let word = s.word;
            spawn(|| { await wait(0.05); s.n = 3; });
            narrator(s.label);
            s.copy = word;
            narrator(f"{s.label}:{s.n}");
        }"#);
    drive(&mut vm, false);
    activities::advance_clock(&mut vm, 0.1, 32);
    drive(&mut vm, false);
    models::advance_dialogue(&mut vm);
    let save = vm.story_save(&None).unwrap();
    replay(&mut vm, save).unwrap();
    assert!(matches!(vm.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "fixed:3"));
}

#[test]
fn replay_keeps_the_particle_activity_owned_by_the_restored_scene() {
    let mut vm = prepared(r#"
        fn opening() { story.play("rain", {}); }
        fn rain(state) {
            let field = particles("drop.png");
            stage.replace(field);
            let rain = emit(field, rate: 10, duration: 2);
            rain.pause();
            narrator("rain");
            rain.resume();
            narrator("resumed");
        }"#);
    drive(&mut vm, false);
    let save = vm.story_save(&None).unwrap();
    replay(&mut vm, save).unwrap();
    models::advance_dialogue(&mut vm);
    assert!(matches!(vm.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "resumed"));
}

#[test]
fn setup_rejects_live_window_changes_and_waits_for_uncommitted_frames() {
    let source = r#"
        fn setup(s) { null }
        fn opening() { story.configure(context: setup); story.play("visit", {}); }
        fn visit(s, ctx) { narrator("wait"); }"#;
    let mut original = prepared(source);
    drive(&mut original, false);
    let save = original.story_save(&None).unwrap();
    for setup in [
        "await stage.presented()",
        "await window.configure(width: 800)",
        "game.configure(text_speed: 2, width: 800)",
        r#"localization.set_locale("de")"#,
    ] {
        let mut title = prepared(&source
            .replace("fn setup(s) { null }", &format!("fn setup(s) {{ game.configure(text_speed: 8); {setup}; null }} fn after(s) {{}}"))
            .replace("context: setup); story.play(\"visit\", {});", "context: setup, resume: after); await saves.load(\"slot\");"));
        drive(&mut title, false);
        let request = title.take_save_request().unwrap();
        title.begin_jump(&mut None, save.clone()).unwrap();
        assert!(title.advance_jump(&mut None, "en", SliceBudget::default(), || 0).is_err());
        assert!(!title.jumping());
        assert_eq!(title.game_settings().text_speed, 30.);
        assert!(title.complete_save_request(request.id, SaveResult::Failed("load failed".into())).unwrap());
    }
}

#[test]
fn speech_handle_reaches_each_author_wait_once() {
    let mut vm = prepared(
        r#"fn opening(){story.play("chapter",{});}
 fn chapter(data){
     let line=narrator("A",wait:false);
     line.revealed().append("!",wait:false).wait();
     line.append("B");
     narrator("C");
 }"#,
    );
    drive(&mut vm, false);
    let id = vm.reading.view().interaction.unwrap().id();
    vm.reading.handle_local_input(vm.reading.root_owner(), InputAction::Advance(id)).unwrap();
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
        let error = replay(&mut vm, broken).unwrap_err().to_string();
        assert!(error.contains("story event") && error.contains("branch"), "{error}");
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

#[test]
fn story_configure_loads_from_title_with_live_context_and_resumes() {
    let source = r#"
        let GAME = "demo";
        let LABELS = { start: "line1", next: "line2" };
        class StoryState {
            let mut n: int = 1;
            let mut label: string = "init";
        }
        fn build_ctx(state: StoryState) {
            game.configure(text_speed: 8);
            let live_pref = await persistent.read("pref", default: "old");
            { pref: live_pref, view: state }
        }
        fn after_load(returned) {
            narrator(f"resumed:{returned.n}:{returned.label}");
        }
        fn opening() {
            story.configure(game_id: GAME, context: build_ctx, resume: after_load);
            let mode = choose([{key: "start", label: "Start"}, {key: "load", label: "Load"}]);
            if mode == "start" {
                story.play("model::ch1", StoryState());
                return;
            }
            try {
                await saves.load("incompatible");
                throw "incompatible slot should fail";
            } catch _err {}
            await saves.load("slot1");
            throw "old title task should not resume after load";
        }
        fn ch1(state: StoryState, ctx) {
            if !(state is StoryState) { throw "lost class type"; }
            game.configure(text_speed: if ctx.pref == "new" { 0 } else { 15 });
            narrator(f"{LABELS.start}:{ctx.pref}");
            ctx.view.n += 1;
            state.label = "saved";
            if state.n != 2 || ctx.view.label != "saved" { throw "detached scene"; }
            narrator(f"{LABELS.next}:{ctx.pref}");
            return state;
        }"#;
    let mut recorder = prepared(source);
    drive(&mut recorder, false);
    select(&mut recorder.reading, "start");
    drive(&mut recorder, false);
    let pref_req = recorder.take_save_request().unwrap();
    assert!(
        recorder
            .complete_save_request(pref_req.id, SaveResult::Data(None))
            .unwrap()
    );
    drive(&mut recorder, false);
    assert!(
        matches!(recorder.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "line1:old")
    );
    models::advance_dialogue(&mut recorder);
    assert!(
        matches!(recorder.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "line2:old")
    );
    let save = recorder.story_save(&None).unwrap();

    // Load from title screen when persistent "pref" has changed to "new":
    let mut vm = prepared(source);
    drive(&mut vm, false);
    select(&mut vm.reading, "load");
    drive(&mut vm, false);
    let req1 = vm.take_save_request().unwrap();
    let mut incompatible = save.clone();
    incompatible.story_ver += 1;
    let reason = vm.begin_jump(&mut None, incompatible).unwrap_err().to_string();
    assert!(reason.contains("story version"));
    assert!(
        vm.complete_save_request(req1.id, SaveResult::Failed(reason))
            .unwrap()
    );
    drive(&mut vm, false);
    let req2 = vm.take_save_request().unwrap();
    assert!(matches!(
        req2.operation,
        super::super::saves::SaveOperation::Load { ref slot } if slot == "slot1"
    ));
    vm.begin_jump(&mut None, save).unwrap();
    // Replay pauses in live build_ctx while awaiting persistent.read("pref"):
    assert!(!vm.advance_jump(&mut None, "en", SliceBudget::default(), || 0).unwrap());
    assert!(vm.jump_needs_storage());
    let live_req = vm.take_save_request().unwrap();
    let new_pref = {
        let mut s = prepared(r#"fn opening() { await persistent.write("k", "new"); }"#);
        drive(&mut s, false);
        let super::super::saves::SaveOperation::WriteData { data, .. } =
            s.take_save_request().unwrap().operation
        else {
            unreachable!()
        };
        data
    };
    assert!(
        vm.complete_save_request(live_req.id, SaveResult::Data(Some(new_pref)))
            .unwrap()
    );
    vm.maintain_save_results(1024).unwrap();
    assert!(vm.advance_jump(&mut None, "en", SliceBudget::default(), || 0).unwrap());
    assert_eq!(vm.game_settings().text_speed, 30.);
    vm.commit_jump(&mut None).unwrap();
    assert_eq!(vm.game_settings().text_speed, 0.);
    assert!(
        matches!(vm.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "line2:new")
    );
    models::advance_dialogue(&mut vm);
    assert!(
        matches!(vm.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "resumed:2:saved")
    );
}

#[test]
fn cross_chapter_load_replaces_active_chapter_and_returns_to_parent() {
    let source = r#"
        fn opening() {
            story.configure(game_id: "demo");
            let next = story.play("ch1", {tag: "a"});
            let done = story.play(next, {tag: "b"});
            narrator(f"done:{done}");
        }
        fn ch1(state) {
            narrator("in_ch1");
            return "ch2";
        }
        fn ch2(state) {
            narrator("in_ch2");
            return "end";
        }"#;
    let mut vm = prepared(source);
    drive(&mut vm, false);
    let ch1_save = vm.story_save(&None).unwrap();
    models::advance_dialogue(&mut vm);
    assert!(
        matches!(vm.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "in_ch2")
    );
    replay(&mut vm, ch1_save).unwrap();
    assert!(
        matches!(vm.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "in_ch1")
    );
    models::advance_dialogue(&mut vm);
    assert!(
        matches!(vm.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "done:ch2")
    );
}

fn replay_with_policy(
    vm: &mut Session,
    save: StorySave,
    policy: super::super::story::ReloadPolicy,
) -> Result<super::super::story::ReloadOutcome, AdapterError> {
    vm.begin_jump_with_policy(&mut None, save, policy)?;
    assert!(vm.advance_jump(&mut None, "en", SliceBudget::default(), || 0)?);
    vm.commit_jump_with_outcome(&mut None)
}

#[test]
fn best_effort_reload_restores_exact_site_on_text_and_style_edits() {
    use super::super::story::{ReloadOutcome, ReloadPolicy};
    let original = r#"
        fn opening() { story.play("scene", {score: 1}); }
        fn scene(state) {
            story.site("intro");
            narrator("Hello");
            story.site("crossroads");
            let way = choose([{key: "north", label: "North"}, {key: "west", label: "West"}]);
            if way == "west" {
                state.score += 2;
                story.site("west_arrival");
                narrator("Original west line");
            }
            narrator("End");
        }"#;
    let mut vm = prepared(original);
    drive(&mut vm, false);
    models::advance_dialogue(&mut vm);
    select(&mut vm.reading, "west");
    drive(&mut vm, false);
    assert!(matches!(
        vm.reading.view().interaction,
        Some(crate::InteractionView::Dialogue(d)) if d.text() == "Original west line"
    ));
    let save = vm.story_save(&None).unwrap();

    let edited = original
        .replace(r#"narrator("Hello")"#, r#"narrator("Hello, edited")"#)
        .replace(
            r#"narrator("Original west line")"#,
            r#"stage.replace(text("styled")); narrator("Updated west line")"#,
        );
    let mut reloaded = prepared(&edited);
    drive(&mut reloaded, false);
    let outcome = replay_with_policy(&mut reloaded, save, ReloadPolicy::BestEffortNearestSite)
        .expect("exact-site reload should succeed");
    assert_eq!(
        outcome,
        ReloadOutcome::ExactSite {
            site: "west_arrival".into(),
            events_replayed: 2,
        }
    );
    assert!(outcome.to_string().contains("exact site 'west_arrival'"));
    assert!(matches!(
        reloaded.reading.view().interaction,
        Some(crate::InteractionView::Dialogue(d)) if d.text() == "Updated west line"
    ));
}

#[test]
fn best_effort_reload_falls_back_to_nearest_earlier_compatible_site() {
    use super::super::story::{ReloadOutcome, ReloadPolicy};
    let original = r#"
        fn opening() { story.play("scene", {score: 1}); }
        fn scene(state) {
            story.site("intro");
            narrator("Line 1");
            story.site("crossroads");
            let way = choose([{key: "north", label: "North"}, {key: "west", label: "West"}]);
            if way == "west" {
                story.site("west_1");
                narrator("West 1");
                story.site("west_2");
                narrator("West 2");
            }
            narrator("End");
        }"#;
    let mut vm = prepared(original);
    drive(&mut vm, false);
    models::advance_dialogue(&mut vm);
    select(&mut vm.reading, "west");
    drive(&mut vm, false);
    models::advance_dialogue(&mut vm);
    assert!(matches!(
        vm.reading.view().interaction,
        Some(crate::InteractionView::Dialogue(d)) if d.text() == "West 2"
    ));
    let save = vm.story_save(&None).unwrap();
    assert_eq!(save.event_count(), 3);

    // Case 1: Target interaction site renamed/removed -> falls back to `west_1`.
    let target_changed = original.replace(
        r#"story.site("west_2");"#,
        r#"story.site("west_2_renamed");"#,
    );
    let mut strict_vm = prepared(&target_changed);
    drive(&mut strict_vm, false);
    assert!(
        replay_with_policy(&mut strict_vm, save.clone(), ReloadPolicy::Strict).is_err(),
        "Strict policy must reject mismatched target site"
    );

    let mut fallback_vm = prepared(&target_changed);
    drive(&mut fallback_vm, false);
    let outcome = replay_with_policy(
        &mut fallback_vm,
        save.clone(),
        ReloadPolicy::BestEffortNearestSite,
    )
    .expect("best-effort reload should fall back to west_1");
    assert!(matches!(
        outcome,
        ReloadOutcome::NearestSite {
            ref site,
            events_replayed: 2,
            dropped_events: 1,
            ..
        } if site == "west_1"
    ));
    assert!(outcome.to_string().contains("nearest compatible site 'west_1'"));
    assert!(matches!(
        fallback_vm.reading.view().interaction,
        Some(crate::InteractionView::Dialogue(d)) if d.text() == "West 1"
    ));

    // Case 2: Intermediate choice option removed -> falls back past `crossroads` to `intro`.
    let choice_changed = original.replace(
        r#"{key: "north", label: "North"}, {key: "west", label: "West"}"#,
        r#"{key: "north", label: "North"}, {key: "east", label: "East"}"#,
    );
    let mut branch_vm = prepared(&choice_changed);
    drive(&mut branch_vm, false);
    let outcome = replay_with_policy(&mut branch_vm, save, ReloadPolicy::BestEffortNearestSite)
        .expect("best-effort reload should fall back to intro");
    assert!(matches!(
        outcome,
        ReloadOutcome::NearestSite {
            ref site,
            events_replayed: 0,
            dropped_events: 3,
            ..
        } if site == "intro"
    ));
    assert!(matches!(
        branch_vm.reading.view().interaction,
        Some(crate::InteractionView::Dialogue(d)) if d.text() == "Line 1"
    ));
}

#[test]
fn best_effort_reload_falls_back_to_chapter_entry_on_incompatible_structure() {
    use super::super::story::{ReloadOutcome, ReloadPolicy};
    let original = r#"
        fn opening() { story.play("scene", {n: 1}, story_ver: 1); }
        fn scene(state) {
            story.site("first");
            narrator("Old first");
            story.site("second");
            narrator("Old second");
        }"#;
    let mut vm = prepared(original);
    drive(&mut vm, false);
    models::advance_dialogue(&mut vm);
    let save = vm.story_save(&None).unwrap();

    // Incompatible from the very first site (with a recorded call before the first line).
    let rewritten = r#"
        fn opening() { story.play("scene", {n: 1}, story_ver: 1); }
        fn scene(state) {
            let tag = story.record("tag", || { "fresh" });
            story.site("brand_new");
            narrator(f"New start:{tag}");
        }"#;
    let mut strict_vm = prepared(rewritten);
    drive(&mut strict_vm, false);
    assert!(replay_with_policy(&mut strict_vm, save.clone(), ReloadPolicy::Strict).is_err());

    let mut fallback_vm = prepared(rewritten);
    drive(&mut fallback_vm, false);
    let outcome = replay_with_policy(
        &mut fallback_vm,
        save.clone(),
        ReloadPolicy::BestEffortNearestSite,
    )
    .expect("best-effort reload should restart at chapter entry");
    assert!(matches!(
        outcome,
        ReloadOutcome::ChapterEntry { ref chapter_id, .. } if chapter_id.ends_with("::scene")
    ));
    assert!(outcome.to_string().contains("chapter entry"));
    assert!(matches!(
        fallback_vm.reading.view().interaction,
        Some(crate::InteractionView::Dialogue(d)) if d.text() == "New start:fresh"
    ));
    // Verify the chapter remains saveable after falling back to chapter entry.
    let next_save = fallback_vm.story_save(&None).unwrap();
    assert_eq!(next_save.event_count(), 1);
    assert_eq!(next_save.pending_site(), "brand_new");

    // Story version bump also falls back cleanly to chapter entry under BestEffortNearestSite,
    // while Strict continues to reject it.
    let bumped = original.replace("story_ver: 1", "story_ver: 2");
    let mut strict_bumped = prepared(&bumped);
    drive(&mut strict_bumped, false);
    assert!(replay_with_policy(&mut strict_bumped, save.clone(), ReloadPolicy::Strict).is_err());

    let mut best_effort_bumped = prepared(&bumped);
    drive(&mut best_effort_bumped, false);
    let outcome = replay_with_policy(
        &mut best_effort_bumped,
        save,
        ReloadPolicy::BestEffortNearestSite,
    )
    .expect("story_ver change should fall back to chapter entry");
    assert!(matches!(
        outcome,
        ReloadOutcome::ChapterEntry { ref reason, .. } if reason.contains("story version changed")
    ));
    assert!(matches!(
        best_effort_bumped.reading.view().interaction,
        Some(crate::InteractionView::Dialogue(d)) if d.text() == "Old first"
    ));
}

#[test]
fn replay_defers_particle_prewarm_and_finishes_skip_finish_animations_immediately() {
    let source = r#"
        fn opening() { story.play("stage_scene", {}); }
        fn stage_scene(s) {
            saves.track_history(true);
            let root = stack();
            let transient_snow = particles("flake.png");
            let surviving_snow = particles("flake.png");
            let mover = text("mover", x: 0);
            let keeper = text("keeper", x: 0);
            let target_mover = text("target_mover", x: 0);
            root.add(transient_snow);
            root.add(surviving_snow);
            root.add(mover);
            root.add(keeper);
            root.add(target_mover);
            stage.replace(root);

            emit(transient_snow, rate: 500, lifetime: 2, lifetime_spread: 0.5, duration: 4, prewarm: 2);
            emit(surviving_snow, rate: 100, lifetime: 2, prewarm: 3.5);
            let finished = tween(mover, x: 120, duration: 5).run(skip: "finish");
            let kept = tween(keeper, x: 80, duration: 5).run(skip: "keep");
            narrator("past");

            transient_snow.remove();
            let target_anim = tween(target_mover, x: 200, duration: 5).run(skip: "finish");
            narrator("target");
        }
    "#;
    let mut vm = prepared(source);
    drive(&mut vm, false);
    models::advance_dialogue(&mut vm);
    assert!(matches!(
        vm.reading.view().interaction,
        Some(crate::InteractionView::Dialogue(d)) if d.text() == "target"
    ));

    let group = vm.reading.view().history[1].interaction_id().generation();
    vm.history_jump(&mut None, group).unwrap();
    assert!(
        (0..16).any(|_| vm
            .advance_jump(&mut None, "en", SliceBudget::default(), || 0)
            .unwrap())
    );
    vm.commit_jump(&mut None).unwrap();

    // Surviving prewarmed particle emitter must have its prewarm materialized at target.
    let particle_nodes: Vec<_> = vm
        .stage()
        .nodes()
        .filter_map(|n| match &n.kind {
            reel_ui::stage::NodeKind::Particles(p) => Some(p),
            _ => None,
        })
        .collect();
    assert_eq!(particle_nodes.len(), 1);
    assert_eq!(particle_nodes[0].batches.len(), 1);
    assert_eq!(particle_nodes[0].batches[0].frame.elapsed, 3.5);

    // Check text node x values:
    // - mover (past skip: "finish") settled immediately to x == 120
    // - keeper (past skip: "keep") was NOT forced (x == 0)
    // - target_mover (target skip: "finish") was NOT prematurely forced (x == 0)
    let x_of = |label: &str| {
        vm.stage()
            .nodes()
            .find_map(|n| match &n.kind {
                reel_ui::stage::NodeKind::Text(t) if t.as_ref() == label => Some(n.props.x),
                _ => None,
            })
            .unwrap()
    };
    assert_eq!(x_of("mover"), 120.);
    assert_eq!(x_of("keeper"), 0.);
    assert_eq!(x_of("target_mover"), 0.);
}

#[test]
fn same_session_rollback_skips_intermediate_state_hashes_but_verifies_target() {
    let source = r#"
        fn opening() { story.play("count", { n: 0 }); }
        fn count(s) {
            saves.track_history(true);
            s.n += 1;
            narrator("step1");
            s.n += 1;
            narrator("step2");
            s.n += 1;
            narrator("step3");
            s.n += 1;
            narrator("step4");
        }
    "#;
    let mut vm = prepared(source);
    // Explicitly exercise full chapter replay from entry 0 (checkpoint miss).
    vm.set_checkpoint_config(super::super::story::CheckpointConfig {
        hot_capacity: 0,
        coarse_interval: 0,
        coarse_capacity: 0,
        max_bytes: 0,
    });
    drive(&mut vm, false);
    for _ in 0..3 {
        models::advance_dialogue(&mut vm);
    }
    assert!(matches!(
        vm.reading.view().interaction,
        Some(crate::InteractionView::Dialogue(d)) if d.text() == "step4"
    ));

    // Same-session rollback to step4 (3 past interactions + 1 target = 4 sites with mutated state):
    // should only compute BLAKE3 state hash ONCE at the target interaction.
    let group = vm.reading.view().history[3].interaction_id().generation();
    vm.history_jump(&mut None, group).unwrap();
    assert!(
        vm.advance_jump(&mut None, "en", SliceBudget::default(), || 0)
            .unwrap()
    );
    assert_eq!(vm.fg.story.state_hash_count(), 1);
    vm.commit_jump(&mut None).unwrap();

    // External / cross-session save load (`begin_jump`, rollback == false) must still hash all 4 sites.
    let save = vm.story_save(&None).unwrap();
    vm.begin_jump(&mut None, save.clone()).unwrap();
    assert!(
        vm.advance_jump(&mut None, "en", SliceBudget::default(), || 0)
            .unwrap()
    );
    assert_eq!(vm.fg.story.state_hash_count(), 4);
    vm.commit_jump(&mut None).unwrap();

    // Even when rollback == true, a tampered target state hash must still be rejected deterministically.
    let mut bad_target = save;
    bad_target.corrupt_target_state();
    vm.begin_jump(&mut None, bad_target).unwrap();
    vm.story.set_rollback(true);
    let err = vm
        .advance_jump(&mut None, "en", SliceBudget::default(), || 0)
        .unwrap_err()
        .to_string();
    assert!(err.contains("chapter state changed"), "{err}");
    assert!(!vm.jumping());
}

#[test]
fn aborted_jump_restores_auto_delay_and_unfreezes_newly_frozen_globals() {
    let source = r#"
        let shared = [1];
        fn opening() {
            story.configure(game_id: "demo");
            game.reading().set_auto(delay: 3.0);
            story.play("ch_a", {});
            shared.append(2);
            narrator(f"after:{game.reading().delay}:{shared.len()}");
        }
        fn ch_a(state) {
            narrator("in_a");
        }
        fn ch_b(state) {
            game.reading().set_auto(delay: 0.5);
            narrator(f"in_b:{shared[0]}");
        }"#;
    let source_for_save = r#"
        let shared = [1];
        fn opening() {
            story.configure(game_id: "demo");
            story.play("ch_b", {});
        }
        fn ch_a(state) {
            narrator("in_a");
        }
        fn ch_b(state) {
            game.reading().set_auto(delay: 0.5);
            narrator(f"in_b:{shared[0]}");
        }"#;

    let mut saver = prepared(source_for_save);
    drive(&mut saver, false);
    let save_b = saver.story_save(&None).unwrap();

    let mut vm = prepared(source);
    drive(&mut vm, false);
    assert_eq!(vm.reading.reading().delay(), std::time::Duration::from_secs(3));

    vm.begin_jump(&mut None, save_b).unwrap();
    assert!(vm.is_replaying());
    assert!(vm
        .advance_jump(&mut None, "en", SliceBudget::default(), || 0)
        .unwrap());
    assert!(!vm.is_replaying());
    assert_eq!(
        vm.reading.reading().delay(),
        std::time::Duration::from_millis(500)
    );

    // Abort before commit: auto_delay, narrative model delay, and `shared` mutability must all be restored.
    vm.abort_jump(&mut None).unwrap();
    assert!(!vm.jumping());
    assert!(!vm.is_replaying());
    assert_eq!(
        vm.reading.reading().delay(),
        std::time::Duration::from_secs(3)
    );

    models::advance_dialogue(&mut vm);
    assert!(
        matches!(vm.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "after:3:2"),
        "expected restored delay 3 and mutable shared array len 2, got {:?}",
        vm.reading.view().interaction
    );
}

#[test]
fn large_edit_replay_yields_to_slice_budget_and_releases_roots_on_abort() {
    let source = r#"
        fn opening() {
            story.play("ch", { items: [] });
        }
        fn ch(s) {
            spawn(|| {
                await wait(0.05);
                for i in 0..600 {
                    s.items.append(i);
                }
            });
            narrator("first");
            narrator(f"count:{s.items.len()}");
        }"#;
    let mut vm = prepared(source);
    drive(&mut vm, false);
    activities::advance_clock(&mut vm, 0.1, 32);
    drive(&mut vm, false);
    models::advance_dialogue(&mut vm);
    assert!(
        matches!(vm.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "count:600")
    );
    let save = vm.story_save(&None).unwrap();

    // Explicitly exercise full chapter replay from entry 0 (checkpoint miss).
    vm.set_checkpoint_config(super::super::story::CheckpointConfig {
        hot_capacity: 0,
        coarse_interval: 0,
        coarse_capacity: 0,
        max_bytes: 0,
    });

    // Replay with a tiny work + tight deadline budget and verify it yields multiple times before completing.
    vm.begin_jump(&mut None, save.clone()).unwrap();
    let mut yielded = 0usize;
    let mut clock = 0u64;
    loop {
        assert!(vm.is_replaying());
        let deadline = clock + 2;
        let budget = SliceBudget {
            work: 32,
            deadline_ns: Some(deadline),
            ..Default::default()
        };
        let ready = vm
            .advance_jump(&mut None, "en", budget, || {
                clock += 1;
                clock
            })
            .unwrap();
        if ready {
            break;
        }
        yielded += 1;
        assert!(yielded < 5000, "budgeted replay failed to converge");
    }
    assert!(
        yielded > 0,
        "expected large edit replay to yield at least once under tight SliceBudget"
    );
    assert!(!vm.is_replaying());
    vm.commit_jump(&mut None).unwrap();
    assert!(
        matches!(vm.reading.view().interaction, Some(crate::InteractionView::Dialogue(d)) if d.text() == "count:600")
    );

    // Abort mid-replay while pending_edit is in-flight and verify heap roots do not leak.
    let roots_before = vm.vm.heap().stats().roots;
    vm.begin_jump(&mut None, save).unwrap();
    // Allow a single replay turn per call. The first turns start the
    // chapter, so aborting after just one call would miss the edit entirely.
    let budget = SliceBudget {
        work: 16,
        deadline_ns: Some(1),
        ..Default::default()
    };
    for _ in 0..5000 {
        let mut first = true;
        if vm.applying_replay_edit() {
            break;
        }
        let ready = vm
            .advance_jump(&mut None, "en", budget, || {
                u64::from(!std::mem::take(&mut first))
            })
            .unwrap();
        assert!(!ready);
    }
    assert!(vm.applying_replay_edit());
    assert!(!vm.advance_jump(&mut None, "en", budget, || 1).unwrap());
    assert!(vm.applying_replay_edit());
    vm.abort_jump(&mut None).unwrap();
    assert_eq!(vm.vm.heap().stats().roots, roots_before);
}
