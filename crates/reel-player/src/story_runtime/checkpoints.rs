//! Real storage and authored controls exercise replacement with independently compiled code.
mod media;
use super::save_cost::{Screen, has_text};
use super::*;
use crate::saves::{DirectorySaves, SaveService, SaveStorage};
use reel_core::{budget::QueueLimits, wake::WakeSignal};
use reel_engine::{Epoch, InputAction, InteractionView, Session, SessionId};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const OLD_LINE: &str =
    "The original page stays half revealed while its saved world crosses versions.";

fn source(current: bool) -> String {
    let (class, field, inner, outer, prefix, suffix, label, default, extra, entry) = if current {
        (
            "CurrentStats",
            "points",
            "current_chapter",
            "current_story",
            "world.primary.points+=1000;",
            "world.primary.points+=100;",
            "B current custom view",
            "throw \"current default constructor executed\";",
            "let extra:int=99;",
            "stage.replace(menu(\"B title\"));",
        )
    } else {
        (
            "Stats",
            "score",
            "chapter",
            "story",
            "world.primary.score+=5;",
            "world.primary.score+=old_reward;",
            "A custom view",
            "let value=model(Stats());self.primary=value;self.alias=value;for i in 0..512{self.items.append(i);}",
            "",
            "start_story();",
        )
    };
    let fields = if current {
        ",fields:{points:\"score\"}"
    } else {
        ""
    };
    let extra_view = if current {
        "page.add(text(value:derive(||f\"extra={world.primary.extra}\"),y:140));"
    } else {
        ""
    };
    let old_local = if current {
        ""
    } else {
        "let old_reward=world.primary.score-2;"
    };
    let line = if current {
        "B changed the text at the saved point"
    } else {
        OLD_LINE
    };
    let next = if current { "B new suffix" } else { "A suffix" };
    format!(
        r#"
        use std::resume::{{state,root,flow,point}};
        {unrelated}
        class {class} {{ {extra} let mut {field}:int=7; }}
        state({class},"stats"{fields});
        class World {{
            let primary:{class};let alias:{class};
            let mut bootstraps:int=0;let mut items:array=[];
            fn init(self){{{default}}}
        }}
        state(World,"world");root(start_story,"game");
        fn menu(label){{
            let status=model({{value:""}});
            stack(width:800,height:600){{
                button("Save",width:90,height:40,on_click:||{{
                    try {{await saves.save("slot",title:"Version checkpoint");status.value="saved";}}
                    catch error {{status.value="save failed";}}
                }});
                button("Load",x:100,width:90,height:40,on_click:||{{
                    try {{await saves.load("slot");status.value="old load returned";}}
                    catch error {{status.value="load failed";}}
                }});
                text(label,y:50);text(value:derive(||status.value),y:170);
            }}
        }}
        fn {inner}(world:World){{
            flow("chapter");{prefix}{old_local}
            point("line");narrator("{line}");
            {suffix}
        }}
        fn {outer}(world:World){{
            flow("story");point("chapter");{inner}(world);
            if world.primary!=world.alias||world.items.len()!=512||world.items[511]!=511{{throw "shared State changed";}}
            point("suffix");narrator("{next}");
        }}
        fn start_story(world:World=model(World())){{
            game.configure(width:800,height:600,text_speed:30);
            world.bootstraps+=1;
            let page=menu("{label}");let dialogue=game.dialogue();
            page.add(text(value:derive(||f"score={{world.primary.{field}}} same={{world.primary==world.alias}} boots={{world.bootstraps}}"),y:80));
            page.add(text(value:derive(||dialogue.text),y:110));
            {extra_view}
            stage.replace(page);run_flow({outer},world);
        }}
        fn main(){{{entry}}}
    "#,
        unrelated = if current { "fn moved_before(){17}" } else { "" }
    )
}

fn runtime(source: &str, version: u64, storage: Arc<DirectorySaves>) -> StoryRuntime {
    runtime_with_limit(source, version, storage, 64 << 20)
}

fn runtime_with_limit(
    source: &str,
    version: u64,
    storage: Arc<DirectorySaves>,
    max_bytes: u64,
) -> StoryRuntime {
    let driver = AsideSessionUi::from_source(
        Session::new(SessionId(510), Epoch(1)).unwrap(),
        source,
        "player_checkpoint",
        version,
        "main",
        "en",
        Default::default(),
    )
    .unwrap();
    let service = SaveService::new(
        storage,
        QueueLimits {
            max_requests: 1,
            max_bytes,
        },
        WakeSignal::new(|| {}),
    );
    StoryRuntime::new(driver, Some(service))
}
fn drain(runtime: &mut StoryRuntime) {
    let deadline = Instant::now() + Duration::from_secs(120);
    while matches!(
        runtime.next_turn(),
        SessionTurn::Local(_) | SessionTurn::Restoring(_)
    ) || runtime.pending_save().is_some()
    {
        assert!(
            Instant::now() < deadline,
            "checkpoint runtime did not settle"
        );
        runtime.tick(SliceBudget::default(), || 0).unwrap();
        std::thread::yield_now();
    }
}
fn close(runtime: &mut StoryRuntime) {
    runtime.close().unwrap();
    drain(runtime);
    assert!(runtime.close_complete());
}
fn dialogue(runtime: &StoryRuntime) -> (String, usize, String) {
    let Some(InteractionView::Dialogue(dialogue)) =
        runtime.driver().ui().session().view().interaction
    else {
        panic!("dialogue")
    };
    (
        dialogue.text().to_owned(),
        dialogue.reveal().revealed_count,
        dialogue.lines()[0].content_id().to_owned(),
    )
}
fn reveal_some(runtime: &mut StoryRuntime, count: usize) {
    let driver = runtime.driver_mut_interrupting_capture().unwrap();
    let session = driver.ui_mut().session_mut();
    let id = session.view().interaction.unwrap().id();
    session
        .reveal_more(session.root_owner(), id, count)
        .unwrap();
    runtime.wake_input();
}
fn advance(runtime: &mut StoryRuntime) {
    let session = runtime.driver_mut().unwrap().ui_mut().session_mut();
    let id = session.view().interaction.unwrap().id();
    for _ in 0..2 {
        session
            .handle_local_input(session.root_owner(), InputAction::Advance(id))
            .unwrap();
        if session
            .view()
            .interaction
            .is_none_or(|interaction| interaction.id() != id)
        {
            break;
        }
    }
    runtime.wake_input();
    drain(runtime);
}

fn save_old_page(
    code: &str,
    storage: &Arc<DirectorySaves>,
    expected_history_len: usize,
) -> (String, usize, String) {
    let mut old = runtime(code, 1, storage.clone());
    drain(&mut old);
    let mut screen = Screen::new(&old);
    assert!(screen.present(&mut old));
    drain(&mut old);
    reveal_some(&mut old, 8);
    drain(&mut old);
    let before = dialogue(&old);
    assert_eq!(before.0, OLD_LINE);
    assert_eq!(before.1, 8);
    assert!(screen.present(&mut old));
    screen.click(&mut old, 40.);
    drain(&mut old);
    has_text(&old, "saved");
    assert_eq!(storage.list().unwrap().len(), 1);
    assert_eq!(
        old.driver().ui().session().view().history.len(),
        expected_history_len
    );
    close(&mut old);
    before
}

#[test]
fn starting_a_new_session_inherits_history_policy_and_allows_entry_override() {
    for override_limit in [None, Some(5)] {
        let folder = tempfile::tempdir().unwrap();
        let storage = Arc::new(DirectorySaves::new(folder.path(), 64 << 20));
        let configure = override_limit.map_or(String::new(), |limit| {
            format!("game.configure(history_limit:{limit},history_bytes:32768);")
        });
        let code = format!(
            r#"
            fn main() {{
                game.configure(history_limit:3,history_bytes:65536);
                game.start(next);
            }}
            fn next() {{
                {configure}
                for i in 0..12 {{ game.record(f"Recorded {{i}}"); }}
                stage.replace(text("Replacement ready"));
            }}
        "#
        );
        let mut current = runtime(&code, 1, storage);
        drain(&mut current);
        let session = current.driver().ui().session();
        assert_eq!(session.identity().epoch, Epoch(2));
        let expected = reel_engine::HistoryLimits {
            max_lines: override_limit.unwrap_or(3),
            max_bytes: if override_limit.is_some() {
                32768
            } else {
                65536
            },
        };
        assert_eq!(session.history_limits(), expected);
        assert_eq!(session.view().history.len(), expected.max_lines);
        assert_eq!(session.view().history.last().unwrap().text(), "Recorded 11");
        close(&mut current);
    }
}

#[test]
fn loading_a_checkpoint_uses_current_history_policy_and_allows_root_override() {
    let folder = tempfile::tempdir().unwrap();
    let storage = Arc::new(DirectorySaves::new(folder.path(), 64 << 20));
    let old_code = source(false).replace(
        "flow(\"chapter\");",
        r#"flow("chapter"); for i in 0..8 { game.record(f"Earlier {i}"); }"#,
    );
    save_old_page(&old_code, &storage, 9);

    for root_override in [false, true] {
        let code = if root_override {
            source(true).replace(
                "game.configure(width:800,height:600,text_speed:30);",
                "game.configure(width:800,height:600,text_speed:30,history_limit:5,history_bytes:32768);",
            )
        } else {
            source(true)
        };
        let mut current = runtime(&code, 2, storage.clone());
        drain(&mut current);
        current
            .driver_mut()
            .unwrap()
            .ui_mut()
            .session_mut()
            .set_history_limits(reel_engine::HistoryLimits {
                max_lines: 3,
                max_bytes: 65536,
            });
        let identity = current.driver().ui().session().identity();
        let mut screen = Screen::new(&current);
        assert!(screen.present(&mut current));
        screen.click(&mut current, 140.);
        drain(&mut current);
        let session = current.driver().ui().session();
        assert_ne!(session.identity(), identity);
        let expected = reel_engine::HistoryLimits {
            max_lines: if root_override { 5 } else { 3 },
            max_bytes: if root_override { 32768 } else { 65536 },
        };
        assert_eq!(session.history_limits(), expected);
        assert_eq!(session.view().history.len(), expected.max_lines);
        assert_eq!(session.view().history.last().unwrap().text(), OLD_LINE);
        assert_eq!(dialogue(&current).1, 8);
        close(&mut current);
    }
    storage.delete("slot").unwrap();
    assert!(folder.path().read_dir().unwrap().next().is_none());
}

#[test]
fn disk_checkpoint_rebuilds_current_root_and_resumes_saved_page_into_new_suffix() {
    let folder = tempfile::tempdir().unwrap();
    let storage = Arc::new(DirectorySaves::new(folder.path(), 64 << 20));
    let automatic = |code: String| {
        code.replace("state(World,\"world\");", "")
            .replace("point(\"line\");", "")
            .replace("point(\"chapter\");", "")
            .replace("point(\"suffix\");", "")
    };
    let before = save_old_page(&automatic(source(false)), &storage, 1);
    let code = automatic(source(true))
        .replace("World", "CurrentWorld")
        .replace(
            "stage.replace(page);run_flow",
            r#"
        let preference = await persistent.read("candidate-write", default: "current preference");
        page.add(text(preference, y: 200));
        try { await persistent.write("candidate-write", true); }
        catch error { page.add(text("storage write rejected", y: 230)); }
        try { await window.configure(width: 800, height: 600); }
        catch error { page.add(text("window change rejected", y: 260)); }
        stage.replace(page);run_flow
        "#,
        );
    let mut current = runtime(&code, 27, storage.clone());
    drain(&mut current);
    current
        .driver_mut()
        .unwrap()
        .adapter_mut()
        .set_window_info(Arc::new(reel_core::window::WindowInfo {
            capabilities: reel_core::window::WindowCapabilities {
                resize: true,
                ..Default::default()
            },
            ..Default::default()
        }));
    let identity = current.driver().ui().session().identity();
    has_text(&current, "B title");
    let mut screen = Screen::new(&current);
    assert!(screen.present(&mut current));
    screen.click(&mut current, 140.);
    drain(&mut current);
    assert_ne!(current.driver().ui().session().identity(), identity);
    has_text(&current, "B current custom view");
    has_text(&current, "score=12 same=true boots=2");
    has_text(&current, "extra=99");
    has_text(&current, "current preference");
    has_text(&current, "storage write rejected");
    has_text(&current, "window change rejected");
    assert!(storage.read_data("candidate-write").unwrap().is_none());
    assert_eq!(dialogue(&current), before);
    let history = current.driver().ui().session().view().history;
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].text(), OLD_LINE);
    assert!(screen.present(&mut current));
    drain(&mut current);
    advance(&mut current);
    assert_eq!(dialogue(&current).0, "B new suffix");
    has_text(&current, "score=112 same=true boots=2");
    let history = current.driver().ui().session().view().history;
    assert_eq!(history.len(), 2);
    assert_eq!(history[0].text(), OLD_LINE);
    assert_eq!(history[1].text(), "B new suffix");
    assert_eq!(
        current
            .driver()
            .ui()
            .session()
            .read_progress()
            .ids()
            .count(),
        1
    );
    close(&mut current);
    storage.delete("slot").unwrap();
    assert!(folder.path().read_dir().unwrap().next().is_none());
}

#[test]
fn history_jump_restores_data_at_an_earlier_dialogue_and_truncates_the_transcript() {
    let folder = tempfile::tempdir().unwrap();
    let storage = Arc::new(DirectorySaves::new(folder.path(), 64 << 20));
    let code = r#"
        use std::resume::{state, root, flow};
        class World { let mut score: int = 0; }
        state(World, "world"); root(story_root, "story-root");
        fn line(text: string) { flow("line"); narrator(text); }
        fn story(world: World) {
            flow("story");
            world.score += 1; line("First dialogue");
            world.score += 4; line("Second dialogue");
        }
        fn story_root(world: World = model(World())) {
            game.configure(width: 800, height: 600, text_speed: 0);
            saves.track_history(true);
            let status = model({ value: "tracking" });
            stage.replace(stack {
                button("Jump", width: 90, height: 40, on_click: || {
                    let group = game.history()[0].group_id;
                    if !saves.can_jump(group) { throw "missing retained history group"; }
                    await saves.jump(group);
                    throw "old session continued after jump";
                });
                button("Reset", x: 100, width: 90, height: 40, on_click: || {
                    let group = game.history()[0].group_id;
                    if !saves.can_jump(group) { throw "lost history after jump"; }
                    saves.track_history(false);
                    saves.track_history(true);
                    if saves.can_jump(group) { throw "stale history after reset"; }
                    try { await saves.jump(group); }
                    catch error { status.value = "cleared"; return; }
                    throw "jumped through a discarded checkpoint";
                });
                text(value: derive(|| f"score={world.score}"), y: 60);
                text(value: derive(|| status.value), y: 100);
            });
            run_flow(story, world);
        }
        fn main() { story_root(); }
    "#;
    let mut runtime = runtime(code, 1, storage.clone());
    drain(&mut runtime);
    let mut screen = Screen::new(&runtime);
    assert!(screen.present(&mut runtime));
    drain(&mut runtime);
    reveal_some(&mut runtime, usize::MAX);
    drain(&mut runtime);
    assert!(screen.present(&mut runtime));
    drain(&mut runtime);
    advance(&mut runtime);
    assert_eq!(dialogue(&runtime).0, "Second dialogue");
    has_text(&runtime, "score=5");
    assert!(screen.present(&mut runtime));
    let old = runtime.driver().ui().session().identity();
    screen.click(&mut runtime, 40.);
    drain(&mut runtime);
    assert_ne!(old, runtime.driver().ui().session().identity());
    assert_eq!(dialogue(&runtime).0, "First dialogue");
    let restored = runtime.driver().ui().session();
    let history = restored.view().history;
    assert_eq!(history.len(), 1);
    // The new session already owns the point before its first presentation.
    let first = history[0].interaction_id().generation();
    assert!(
        runtime
            .driver()
            .adapter()
            .history_jump(restored, first)
            .is_some()
    );
    let restored_id = restored.identity();
    has_text(&runtime, "score=1");
    assert!(screen.present(&mut runtime));
    drain(&mut runtime);
    advance(&mut runtime);
    assert_eq!(dialogue(&runtime).0, "Second dialogue");
    has_text(&runtime, "score=5");
    assert!(screen.present(&mut runtime));
    screen.click(&mut runtime, 140.);
    drain(&mut runtime);
    assert_eq!(runtime.driver().ui().session().identity(), restored_id);
    has_text(&runtime, "cleared");
    assert!(storage.list().unwrap().is_empty());
    close(&mut runtime);
}

#[test]
fn restored_root_can_catch_frame_errors_and_keep_independent_requests() {
    let folder = tempfile::tempdir().unwrap();
    let storage = Arc::new(DirectorySaves::new(folder.path(), 64 << 20));
    let before = save_old_page(&source(false), &storage, 1);
    let code = source(true)
        .replace("use std::resume", "use std::core; use std::resume")
        .replace(
            "stage.replace(page);run_flow",
            r#"
            let target=button("Target",focusable:true);
            page.add(target);
            let status=model({value:"waiting for frame"});
            page.add(text(value:derive(||status.value),y:200));
            stage.replace(page);

            let expect_error=|request| {
                try { await request; }
                catch error {
                    if core.error_info().code!="Thrown" {throw error;}
                    return;
                }
                throw "frame was accepted during restore";
            };
            let frame=stage.presented();
            let _=spawn(|| {await frame;status.value="frame accepted";});
            expect_error(frame);

            let other=stage.capture(width:7);
            let capture=stage.capture(width:9);
            expect_error(capture);
            expect_error(capture);
            if capture.cancel() {throw "capture still pending";}

            let focus=stage.focus(target);
            expect_error(focus);
            if focus.cancel() {throw "focus still pending";}
            let clear=stage.focus(null);
            expect_error(clear);
            if clear.cancel() {throw "clear still pending";}

            let cancelled=stage.presented();
            cancelled.cancel();
            try {await cancelled;throw "cancelled frame accepted";}
            catch error {if core.error_info().code!="Cancelled" {throw error;}}
            let ready=completion();
            let _=spawn(|| {ready.resolve(17);});
            if await ready != 17 {throw "lost ready completion";}
            run_flow
        "#,
        );
    let mut current = runtime(&code, 27, storage.clone());
    current.set_frame_capture_enabled(true);
    current.set_window_control_enabled(true);
    drain(&mut current);
    let identity = current.driver().ui().session().identity();
    let mut screen = Screen::new(&current);
    assert!(screen.present(&mut current));
    screen.click(&mut current, 140.);
    drain(&mut current);
    assert_ne!(current.driver().ui().session().identity(), identity);
    assert_eq!(dialogue(&current), before);
    has_text(&current, "waiting for frame");

    let adapter = current.driver_mut().unwrap().adapter_mut();
    let other = adapter.take_capture_request().unwrap().unwrap();
    assert_eq!(other.width, Some(7));
    assert!(adapter.take_capture_request().unwrap().is_none());
    assert!(
        adapter
            .complete_capture_request(other.id, Err("test capture".into()))
            .unwrap()
    );

    assert!(screen.present(&mut current));
    drain(&mut current);
    has_text(&current, "frame accepted");
    assert!(!current.driver().adapter().has_window_requests());
    close(&mut current);
}

#[test]
fn incompatible_saved_point_keeps_live_session_and_committed_slot() {
    let folder = tempfile::tempdir().unwrap();
    let storage = Arc::new(DirectorySaves::new(folder.path(), 64 << 20));
    save_old_page(&source(false), &storage, 1);
    let mut stored = Vec::new();
    storage.read("slot").unwrap().write_to(&mut stored).unwrap();
    for code in [
        source(true).replace(
            "stage.replace(page);run_flow",
            "stage.replace(page);await stage.capture();run_flow",
        ),
        source(true).replace("point(\"line\")", "point(\"changed-line\")"),
        source(true)
            .replace("let mut points:int=7", "let mut points:string=\"changed\"")
            .replace("world.primary.points+=1000;", "")
            .replace("world.primary.points+=100;", ""),
        source(true)
            .replace(
                "point(\"line\");",
                "let new_reward=world.primary.points;point(\"line\");",
            )
            .replace(
                "world.primary.points+=100;",
                "world.primary.points+=new_reward;",
            ),
    ] {
        let mut current = runtime(&code, 27, storage.clone());
        drain(&mut current);
        let identity = current.driver().ui().session().identity();
        let mut screen = Screen::new(&current);
        assert!(screen.present(&mut current));
        screen.click(&mut current, 140.);
        drain(&mut current);
        assert_eq!(current.driver().ui().session().identity(), identity);
        has_text(&current, "B title");
        has_text(&current, "load failed");
        assert!(current.driver().ui().session().view().history.is_empty());
        let mut after = Vec::new();
        storage.read("slot").unwrap().write_to(&mut after).unwrap();
        assert_eq!(after, stored);
        close(&mut current);
    }
    storage.delete("slot").unwrap();
    assert!(folder.path().read_dir().unwrap().next().is_none());
}

fn begin_slot_save(story: &mut StoryRuntime) {
    let mut screen = Screen::new(story);
    assert!(screen.present(story));
    drain(story);
    screen.click(story, 40.);
    for _ in 0..1000 {
        if story.capturing() {
            return;
        }
        story.tick(SliceBudget::default(), || 0).unwrap();
    }
    panic!("the save request did not begin capturing the story");
}

#[test]
fn input_cancels_frozen_capture_and_keeps_the_live_reading() {
    let folder = tempfile::tempdir().unwrap();
    let storage = Arc::new(DirectorySaves::new(folder.path(), 64 << 20));
    let mut story = runtime(&source(false), 1, storage.clone());
    drain(&mut story);
    let identity = story.driver().ui().session().identity();
    begin_slot_save(&mut story);
    assert!(story.driver_mut().is_none());
    assert!(story.capturing());

    reveal_some(&mut story, 8);
    assert!(!story.capturing());
    // A frame may be accepted before the next tick supplies a host timestamp.
    assert_eq!(story.clock.at(100_000_000), 0);
    drain(&mut story);
    assert_eq!(story.driver().ui().session().identity(), identity);
    assert_eq!(dialogue(&story).0, OLD_LINE);
    assert_eq!(dialogue(&story).1, 8);
    assert_eq!(story.driver().ui().session().view().history.len(), 1);
    has_text(&story, "save failed");
    assert!(storage.list().unwrap().is_empty());
    close(&mut story);
    assert!(folder.path().read_dir().unwrap().next().is_none());
}

#[test]
fn a_failed_capture_excludes_frozen_time_before_the_story_resumes() {
    let folder = tempfile::tempdir().unwrap();
    let storage = Arc::new(DirectorySaves::new(folder.path(), 64 << 20));
    // Admit the save, then reject its first slice on the checkpoint byte limit.
    let mut story = runtime_with_limit(&source(false), 1, storage, 1);
    drain(&mut story);
    begin_slot_save(&mut story);

    story.tick(SliceBudget::default(), || 100_000_000).unwrap();
    assert!(!story.capturing());
    assert_eq!(story.clock.at(100_000_000), 0);
    assert_eq!(
        story.clock.deadline(Duration::from_millis(250)).0,
        350_000_000
    );
    assert_eq!(story.clock.at(400_000_000), 300_000_000);
    drain(&mut story);
    has_text(&story, "save failed");
    close(&mut story);
}

#[test]
fn suspension_in_the_middle_of_a_save_freezes_story_time_only_once() {
    let folder = tempfile::tempdir().unwrap();
    let storage = Arc::new(DirectorySaves::new(folder.path(), 64 << 20));
    let mut story = runtime(&source(false), 1, storage);
    drain(&mut story);
    begin_slot_save(&mut story);

    // The first 100 ms belong to capture. The next second belongs to suspension.
    story.suspend(100_000_000).unwrap();
    assert!(!story.capturing());
    story.resume(1_100_000_000);
    story
        .tick(SliceBudget::default(), || 1_100_000_000)
        .unwrap();
    assert_eq!(story.clock.at(1_400_000_000), 300_000_000);
    close(&mut story);
}
