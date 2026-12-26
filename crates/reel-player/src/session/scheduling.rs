pub(super) mod driver;

use super::*;
use driver::{reveal_and_advance, send_input};
use reel_engine::{Epoch, InputAction, InteractionView, Reading, SessionId, aside::VmLimits};

fn runtime(text: &str) -> Game {
    story_driver(text)
}

fn story_driver(text: &str) -> Game {
    Game::from_source(
        Reading::new(SessionId(73), Epoch(1)).unwrap(),
        text,
        "window_story",
        1,
        "main",
        "en",
        VmLimits::default(),
    )
    .unwrap()
}

#[test]
fn background_save_wakes_a_parked_story_and_persists_through_close() {
    use crate::saves::{DirectorySaves, SaveService, SaveStorage};
    use reel_core::{budget::QueueLimits, wake::WakeSignal};
    use std::{sync::Arc, sync::mpsc, time::Duration};

    for closing in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let storage = Arc::new(DirectorySaves::new(root.path(), 1 << 20));
        let (wake, wakes) = mpsc::channel();
        let service = SaveService::new(
            storage.clone(),
            QueueLimits {
                max_requests: 1,
                max_bytes: 1 << 20,
            },
            WakeSignal::new(move || {
                let _ = wake.send(());
            }),
        );
        let driver =
            story_driver(r#"fn main() { await persistent.write("test", { answer: 42 }); }"#);
        let mut story = driver.with_storage(Some(service));
        let budget = SliceBudget::default();
        for _ in 0..1000 {
            story.tick(budget, || 0).unwrap();
            if story.storage_busy() && !story.needs_work() {
                break;
            }
        }
        assert!(story.storage_busy());
        assert_eq!(story.wake_deadline(reel_core::clock::MonoTime(0)), None);
        if closing {
            story.close().unwrap();
            assert!(!story.close_complete());
        }
        wakes.recv_timeout(Duration::from_secs(5)).unwrap();
        for _ in 0..1000 {
            story.tick(budget, || 0).unwrap();
            if !story.needs_tick() {
                break;
            }
        }
        assert!(storage.read_data("test").unwrap().is_some());
        if closing {
            assert!(story.close_complete());
        } else {
            assert_eq!(story.session.state(), StoryState::Finished);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn new_game_waits_for_committed_writes_and_drains_one_batch_per_wake() {
    use crate::saves::{DirectorySaves, SaveService, SaveStorage, StorageJob};
    use reel_core::{budget::QueueLimits, wake::WakeSignal};
    use reel_engine::aside::{data::DataDocument, saves::SaveRequestId};
    use std::sync::{Arc, mpsc};

    let root = tempfile::tempdir().unwrap();
    let storage = Arc::new(DirectorySaves::new(root.path(), 1 << 20));
    let (sender, wakes) = mpsc::channel();
    let wake = WakeSignal::new(move || sender.send(()).unwrap());
    let service = SaveService::new(
        storage.clone(),
        QueueLimits {
            max_requests: 9,
            max_bytes: 1 << 20,
        },
        wake.clone(),
    );
    let driver = story_driver("fn main() { game.start(next); } fn next() { 42 }");
    let session = driver.session.reader().identity();
    let mut story = driver.with_storage(Some(service));
    for _ in 0..1000 {
        story.tick(SliceBudget::default(), || 0).unwrap();
        if matches!(story.script, Script::Starting(_)) {
            break;
        }
    }
    assert!(matches!(story.script, Script::Starting(_)));

    // Stage nine completed writes before the host drains its first eight.
    // Acknowledge each producer wake separately so none can race the drain.
    let service = story.storage.as_mut().unwrap();
    for serial in 1..=9 {
        wake.acknowledge();
        let id = SaveRequestId { session, serial };
        let data = Arc::new(DataDocument::from_bytes(vec![serial as u8]));
        let job = StorageJob::WriteData(format!("key{serial}"), data);
        assert!(service.submit(id, job).is_ok());
        wakes.recv_timeout(Duration::from_secs(5)).unwrap();
    }
    story.wake_input();
    assert!(!story.wake_ready());
    assert!(story.needs_tick());
    assert_eq!(story.wake_deadline(reel_core::clock::MonoTime(0)), None);
    story.tick(SliceBudget::default(), || 0).unwrap();
    assert_eq!(story.session.reader().identity(), session);
    wakes.recv_timeout(Duration::from_secs(5)).unwrap();
    story.tick(SliceBudget::default(), || 0).unwrap();
    assert_eq!(story.session.reader().identity().epoch, Epoch(2));
    assert!(storage.read_data("key9").unwrap().is_some());
}

#[test]
fn skip_presents_complete_lines_once_and_honors_protected_reveal_and_barriers() {
    use reel_core::identity::FrameId;
    use reel_ui::bridge::{NoticeResult, PresentationNotice, PresentationOutcome};
    for (protected, barrier) in [(false, false), (true, false), (false, true)] {
        let source = r#"fn main() {
            game.configure(text_speed: 100);
            let dialogue = game.dialogue();
            let label = text(value: derive(|| dialogue.text), reveal: derive(|| dialogue.reveal));
            stage.replace(label);
            game.reading().set_skip(true, unread: true);
            for i in 0..3 {
                narrator(f"Line {i}", reveal_skippable: !PROTECTED);
                if BARRIER {
                    label.x = i + 1;
                    await stage.presented(owner: label);
                }
            }
        }"#
        .replace("PROTECTED", &protected.to_string())
        .replace("BARRIER", &barrier.to_string());
        let mut story = runtime(&source);
        let (mut bridge, root) = crate::session::tests::mount(&story);
        let mut accepted = None;
        let mut lines = Vec::new();
        let mut between_lines = 0;
        let mut incomplete = 0;
        for turn in 0..10_000 {
            story
                .tick(SliceBudget::default(), || turn * 1_000_000)
                .unwrap();
            let driver = &mut story;
            driver.sync(&mut bridge, root).unwrap();
            let stamp = driver.projection_stamp();
            if accepted != Some(stamp)
                && let Some((source, receipt)) =
                    driver.record(&mut bridge, root, FrameId(turn)).unwrap()
            {
                match driver.session.reader().view().interaction {
                    Some(InteractionView::Dialogue(dialogue)) => {
                        if dialogue.lines()[0].playback_complete() {
                            assert_eq!(dialogue.lines()[0].reveal().visible_bytes, 0..6);
                            lines.push(dialogue.id());
                        } else {
                            incomplete += 1;
                        }
                    }
                    None if !lines.is_empty() && driver.session.state() == StoryState::Running => {
                        between_lines += 1;
                    }
                    _ => {}
                }
                let key = source.key();
                assert_eq!(
                    bridge.resolve(PresentationNotice::new(
                        key.clone(),
                        key.surface_epoch(),
                        PresentationOutcome::Accepted(FrameId(turn))
                    )),
                    NoticeResult::Accepted
                );
                driver.presented_frame(&bridge, &receipt, None, 0).unwrap();
                accepted = Some(stamp);
            }
            story.wake_input();
            if story.session.state() == StoryState::Finished && !story.needs_tick() {
                break;
            }
        }
        assert_eq!(story.session.state(), StoryState::Finished);
        assert_eq!(story.session.reader().view().history.len(), 3);
        assert_eq!(lines.len(), 3, "protected={protected} barrier={barrier}");
        assert!(lines.windows(2).all(|pair| pair[0] != pair[1]));
        assert_eq!(incomplete > 0, protected);
        assert_eq!(between_lines, if barrier { 3 } else { 0 });
    }
}

#[test]
fn hard_capacity_finishes_collection_and_reports_the_blocked_source() {
    let code = "fn main() { try { throw 1; } catch a { try { throw 2; } catch b { throw 3; } } }";
    let limits = VmLimits {
        max_unwinds: 1,
        ..Default::default()
    };
    let driver = Game::from_source(
        Reading::new(SessionId(74), Epoch(1)).unwrap(),
        code,
        "pressure",
        1,
        "main",
        "en",
        limits,
    )
    .unwrap();
    let mut story = driver;
    let collections = story.session.vm().heap().stats().collections;
    let mut interrupted = false;
    let mut error = None;
    for _ in 0..10_000 {
        // UI synchronization can wake work while the forced collection runs.
        story.wake_input();
        let collecting = story.gc_turn == Some(CollectionTurn::BeforeRetry);
        if let Err(failure) = story.tick(SliceBudget::default(), || 0) {
            error = Some(failure.to_string());
            break;
        }
        if collecting && story.gc_turn != Some(CollectionTurn::BeforeRetry) {
            assert!(!interrupted, "a yield must not grant another collection");
            interrupted = true;
            let slices = story.session.vm().last_slice_usage().0;
            story.suspend(0).unwrap();
            story.tick(SliceBudget::default(), || 0).unwrap();
            story.resume(0);
            assert_eq!(story.session.vm().last_slice_usage().0, slices);

            // The host deadline expires just as the VM enters its next slice.
            story
                .step(
                    SliceBudget {
                        deadline_ns: Some(0),
                        ..Default::default()
                    },
                    || 0,
                )
                .unwrap();
            let (after, usage) = story.session.vm().last_slice_usage();
            assert_eq!(after, slices + 1);
            assert!(!usage.consumed_budget());
        }
    }
    assert!(interrupted);
    let error = error.expect("persistent hard-capacity pressure must reach the host");
    assert!(error.contains("pressure:1:"), "{error}");
    assert!(error.contains("CatchRecords"), "{error}");
    assert!(error.contains("after garbage collection"), "{error}");
    assert!(story.session.vm().heap().stats().collections > collections);
}

fn drain(runtime: &mut Game) {
    for _ in 0..1_000_000 {
        if !runtime.needs_tick() {
            return;
        }
        runtime.tick(SliceBudget::default(), || 0).unwrap();
    }
    panic!("fixture did not reach a wait or retirement");
}

fn window_tick(runtime: &mut Game) -> u64 {
    let mut clock = 0;
    runtime
        .tick(
            SliceBudget {
                deadline_ns: Some(2_000_000),
                ..Default::default()
            },
            || {
                clock += 1_000;
                clock
            },
        )
        .unwrap();
    clock
}

#[test]
fn particles_keep_producers_live_and_wake_awaiters_after_window_suspension() {
    for wait in [false, true] {
        let ending = if wait {
            "if await active != \"Completed\" { throw \"terminal\"; }"
        } else {
            ""
        };
        let mut story = runtime(&format!(
            "fn main() {{ let snow = particles(\"snow.png\"); stage.replace(snow); let active = emit(snow, burst:0, rate:10, lifetime:1, duration: 1); {ending} }}"
        ));
        for _ in 0..10000 {
            if !story.needs_work() {
                break;
            }
            story.tick(SliceBudget::default(), || 0).unwrap();
        }
        assert_eq!(story.session.state(), StoryState::Running);
        assert!(story.needs_tick());
        story.tick(SliceBudget::default(), || 500_000_000).unwrap();
        story.suspend(500_000_000).unwrap();
        assert!(!story.needs_tick());
        story.resume(20_500_000_000);
        for _ in 0..10000 {
            if !story.needs_tick() {
                break;
            }
            story
                .tick(SliceBudget::default(), || 22_000_000_000)
                .unwrap();
        }
        assert_eq!(story.session.state(), StoryState::Finished);
    }
}

#[test]
fn pure_delays_sleep_at_deadlines_and_suspension_preserves_remaining_time() {
    let mut story = runtime("fn main() { await delay(2).run(); }");
    for _ in 0..10_000 {
        if !story.needs_work() {
            break;
        }
        story.tick(SliceBudget::default(), || 0).unwrap();
    }
    assert!(!story.needs_work());
    assert_eq!(story.tick_interval(), std::time::Duration::from_secs(2));
    assert_eq!(
        story.wake_deadline(reel_core::clock::MonoTime(0)),
        Some(reel_core::clock::MonoTime(2_000_000_000))
    );
    // Time spent executing or recording after a tick consumes the same wait.
    assert_eq!(
        story.wake_deadline(reel_core::clock::MonoTime(500_000_000)),
        Some(reel_core::clock::MonoTime(2_000_000_000))
    );
    story.tick(SliceBudget::default(), || 500_000_000).unwrap();
    assert_eq!(
        story.tick_interval(),
        std::time::Duration::from_millis(1500)
    );
    assert_eq!(
        story.wake_deadline(reel_core::clock::MonoTime(750_000_000)),
        Some(reel_core::clock::MonoTime(2_000_000_000))
    );
    story.suspend(500_000_000).unwrap();
    assert!(!story.needs_tick());
    assert_eq!(
        story.wake_deadline(reel_core::clock::MonoTime(20_000_000_000)),
        None
    );
    story
        .tick(SliceBudget::default(), || panic!("suspended timer polled"))
        .unwrap();
    story.resume(20_500_000_000);
    assert_eq!(
        story.wake_deadline(reel_core::clock::MonoTime(20_500_000_000)),
        Some(reel_core::clock::MonoTime(22_000_000_000))
    );
    story
        .tick(SliceBudget::default(), || 21_000_000_000)
        .unwrap();
    assert_eq!(story.tick_interval(), std::time::Duration::from_secs(1));
    assert_eq!(
        story.wake_deadline(reel_core::clock::MonoTime(21_900_000_000)),
        Some(reel_core::clock::MonoTime(22_000_000_000))
    );
    assert_eq!(
        story.wake_deadline(reel_core::clock::MonoTime(22_100_000_000)),
        Some(reel_core::clock::MonoTime(22_100_000_000))
    );
    for _ in 0..10_000 {
        if !story.needs_tick() {
            break;
        }
        story
            .tick(SliceBudget::default(), || 22_000_000_000)
            .unwrap();
    }
    assert_eq!(story.session.state(), StoryState::Finished);
    assert!(!story.needs_tick());
    assert_eq!(
        story.wake_deadline(reel_core::clock::MonoTime(22_000_000_000)),
        None
    );
}

#[test]
fn story_scheduling_wait_resume_finish_and_close_retire_real_vm() {
    let text = r#"
        use reel::*;
        fn main() {
            let mut n = 0;
            while n < 40 { n += 1; }
            narrator("Read this");
            let answer = choose([{key: "right", label: "Continue"}]);
            if answer != "right" { throw "wrong result"; }
            let mut scene = 0;
            while scene < 1200 {
                stage.replace(text("Temporary scene"));
                scene += 1;
            }
        }
    "#;
    let mut story = runtime(text);
    window_tick(&mut story);
    assert_eq!(story.session.reader().view().history.len(), 1);
    drain(&mut story);
    assert_eq!(story.session.reader().view().history.len(), 1);
    assert!(matches!(
        story.session.reader().view().interaction,
        Some(InteractionView::Dialogue(_))
    ));
    story
        .tick(SliceBudget::default(), || panic!("waiting must not run VM"))
        .unwrap();
    let owner = reveal_and_advance(&mut story);
    story.wake_input();
    drain(&mut story);
    let Some(InteractionView::Choice(choice)) = story.session.reader().view().interaction else {
        panic!("choice")
    };
    let option = choice.options()[0].id().clone();
    send_input(&mut story, owner, InputAction::Select(option));
    story.wake_input();
    let clock = window_tick(&mut story);
    // The synthetic clock measures yielding, not scene construction time.
    // A constructor's parameter defaults may span several bounded ticks.
    for _ in 0..8 {
        if story.session.stage().revision() > 0 {
            break;
        }
        window_tick(&mut story);
    }
    assert!(story.session.stage().revision() > 0);
    assert_eq!(story.session.state(), StoryState::Running);
    assert!(clock >= 2_000_000);
    drain(&mut story);
    assert_eq!(story.session.state(), StoryState::Finished);
    let heap = story.session.vm().heap().stats();
    eprintln!(
        "1200 scene replacements: peak_charged_bytes={}, peak_pending_bytes={}",
        heap.peak_charged_bytes, heap.peak_pending_bytes
    );
    assert!(!story.session.reader().is_owner_live(owner));
    story.close().unwrap();
    assert!(story.close_complete());

    let mut waiting = runtime(text);
    drain(&mut waiting);
    let owner = waiting.session.reader().root_owner();
    waiting.close().unwrap();
    drain(&mut waiting);
    assert!(waiting.close_complete());
    assert!(!waiting.session.reader().is_owner_live(owner));
    assert!(waiting.session.task().is_none());

    let mut faulted = runtime(
        r#"fn main() {
    story.play("chapter", 0);
}
fn chapter(state) {
    throw "boom";
}"#,
    );
    let mut failure = None;
    for _ in 0..100 {
        if let Err(error) = faulted.tick(SliceBudget::default(), || 0) {
            failure = Some(error.to_string());
            break;
        }
    }
    let failure = failure.unwrap();
    assert!(failure.contains("window_story:2:5:"), "{failure}");
    assert!(failure.contains("Thrown: boom"), "{failure}");
    assert!(failure.contains("window_story:5:5"), "{failure}");
    assert!(matches!(faulted.session.state(), StoryState::Faulted(_)));
    faulted.close().unwrap();
    drain(&mut faulted);
    assert!(faulted.close_complete());
}
