pub(super) mod driver;

use super::*;
use driver::{compiled_driver, reveal_and_advance, send_input};
use reel_engine::{
    Epoch, InputAction, InteractionView, OwnerLifecycle, Session, SessionId, aside::VmLimits,
};

fn runtime(text: &str) -> StoryRuntime {
    StoryRuntime::new(story_driver(text), None)
}

fn story_driver(text: &str) -> AsideSessionUi {
    AsideSessionUi::from_source(
        Session::new(SessionId(73), Epoch(1)).unwrap(),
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
    use reel_core::{budget::QueueLimits, clock::MonoTime, wake::WakeSignal};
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
        let mut story = StoryRuntime::new(driver, Some(service));
        let budget = SliceBudget::default();
        for _ in 0..1000 {
            story.tick(budget, || 0).unwrap();
            if story.pending_save().is_some() && !story.needs_work() {
                break;
            }
        }
        assert!(matches!(
            story.pending_save(),
            Some(saves::PendingSave::Storage)
        ));
        assert_eq!(story.wake_deadline(MonoTime(0)), None);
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
            assert_eq!(story.driver().state(), StoryState::Finished);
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
    let session = driver.ui().session().identity();
    let mut story = StoryRuntime::new(driver, Some(service));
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
    assert_eq!(story.wake_deadline(MonoTime(0)), None);
    story.tick(SliceBudget::default(), || 0).unwrap();
    assert_eq!(story.driver().ui().session().identity(), session);
    wakes.recv_timeout(Duration::from_secs(5)).unwrap();
    story.tick(SliceBudget::default(), || 0).unwrap();
    assert_eq!(story.driver().ui().session().identity().epoch, Epoch(2));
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
        let (mut bridge, root) = crate::session::tests::mount(story.driver().ui());
        let mut accepted = None;
        let mut lines = Vec::new();
        let mut between_lines = 0;
        let mut incomplete = 0;
        for turn in 0..10_000 {
            story
                .tick(SliceBudget::default(), || turn * 1_000_000)
                .unwrap();
            let driver = story.driver_mut().unwrap();
            driver.sync(&mut bridge, root).unwrap();
            let stamp = driver.projection_stamp();
            if accepted != Some(stamp)
                && let Some((source, receipt)) =
                    driver.record(&mut bridge, root, FrameId(turn)).unwrap()
            {
                match driver.ui().session().view().interaction {
                    Some(InteractionView::Dialogue(dialogue)) => {
                        if dialogue.lines()[0].playback_complete() {
                            assert_eq!(dialogue.lines()[0].reveal().visible_bytes, 0..6);
                            lines.push(dialogue.id());
                        } else {
                            incomplete += 1;
                        }
                    }
                    None if !lines.is_empty() && driver.state() == StoryState::Running => {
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
                driver.presented(&bridge, &receipt).unwrap();
                accepted = Some(stamp);
            }
            story.wake_input();
            if story.driver().state() == StoryState::Finished && !story.needs_tick() {
                break;
            }
        }
        assert_eq!(story.driver().state(), StoryState::Finished);
        assert_eq!(story.driver().ui().session().view().history.len(), 3);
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
    let driver = AsideSessionUi::from_source(
        Session::new(SessionId(74), Epoch(1)).unwrap(),
        code,
        "pressure",
        1,
        "main",
        "en",
        limits,
    )
    .unwrap();
    let mut story = StoryRuntime::new(driver, None);
    let collections = story.driver().adapter().vm().heap().stats().collections;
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
            let slices = story.driver().adapter().vm().last_slice_usage().0;
            story.suspend(0).unwrap();
            story.tick(SliceBudget::default(), || 0).unwrap();
            story.resume(0);
            assert_eq!(story.driver().adapter().vm().last_slice_usage().0, slices);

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
            let (after, usage) = story.driver().adapter().vm().last_slice_usage();
            assert_eq!(after, slices + 1);
            assert!(!usage.consumed_budget());
        }
    }
    assert!(interrupted);
    let error = error.expect("persistent hard-capacity pressure must reach the host");
    assert!(error.contains("pressure:1:"), "{error}");
    assert!(error.contains("CatchRecords"), "{error}");
    assert!(error.contains("after garbage collection"), "{error}");
    assert!(story.driver().adapter().vm().heap().stats().collections > collections);
}

fn drain(runtime: &mut StoryRuntime) {
    for _ in 0..1_000_000 {
        if !runtime.needs_tick() {
            return;
        }
        runtime.tick(SliceBudget::default(), || 0).unwrap();
    }
    panic!("fixture did not reach a wait or retirement");
}

fn window_tick(runtime: &mut StoryRuntime) -> u64 {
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
fn external_asset_wake_polls_the_next_host_turn_after_the_vm_sleeps() {
    use reel_core::{
        budget::{BudgetCategory, BudgetPool, OwnedBytes, QueueLimits},
        identity::ContentVersion,
    };
    use reel_engine::assets::{AssetData, AssetLoader};
    use std::{cell::Cell, rc::Rc, sync::Arc};
    struct Loader {
        ready: Rc<Cell<bool>>,
        bytes: Arc<OwnedBytes>,
    }
    impl AssetLoader for Loader {
        fn admission_revision(&self) -> u64 {
            0
        }
        fn read(&mut self, _: &str, _: Option<ContentVersion>) -> Result<Option<u64>, String> {
            Ok(Some(1))
        }
        fn poll(&mut self, _: u64) -> Option<Result<AssetData, String>> {
            self.ready.get().then(|| {
                Ok(AssetData {
                    version: ContentVersion([1; 32]),
                    bytes: self.bytes.clone(),
                })
            })
        }
        fn cancel(&mut self, _: u64) {}
    }
    let ready = Rc::new(Cell::new(false));
    let pool = BudgetPool::new(
        BudgetCategory::CpuInput,
        QueueLimits {
            max_requests: 1,
            max_bytes: 16,
        },
    );
    let bytes = Arc::new(OwnedBytes::new(vec![1, 2, 3], pool.reserve(3).unwrap()).unwrap());
    let mut story = runtime(
        r#"use reel::*; fn main(){
        if (await assets.read("sample")).len()!=3 {throw "asset completion";}
    }"#,
    );
    story
        .driver_mut()
        .unwrap()
        .adapter_mut()
        .set_asset_loader(Box::new(Loader {
            ready: ready.clone(),
            bytes,
        }))
        .unwrap();
    drain(&mut story);
    assert!(
        !story.needs_tick(),
        "submitted IO waits for its real completion wake"
    );
    story
        .tick(SliceBudget::default(), || {
            panic!("sleeping VM read the clock")
        })
        .unwrap();
    ready.set(true);
    story.wake_input();
    assert!(story.needs_tick());
    for _ in 0..1000 {
        story
            .tick_for_frame(
                SliceBudget::default(),
                FrameProduction::CandidateRetained,
                || 0,
            )
            .unwrap();
        if story.driver().state() == StoryState::Finished {
            break;
        }
    }
    assert_eq!(story.driver().state(), StoryState::Finished);
}

#[test]
fn native_derived_batches_publish_before_the_next_synchronous_transaction() {
    use reel_ui::stage::NodeKind;
    let mut story = runtime(
        r#"use reel::*;use std::math::sin;
        fn sample(value) {let mut result=0.0;for i in 0..32 {result+=sin(i);} value+result*0.0}
        fn main() {
            let data=model({x:0,y:0});
            stage.replace(text("progress",x:derive(||sample(data.x)),y:derive(||sample(data.y))));
            let gate=completion();
            let worker=spawn(|| {for i in 1..=12 {data.x=i;data.y=i;await gate;}});
            gate.resolve();
            await worker;
        }"#,
    );
    let mut clock = 0_u64;
    let mut seen = Vec::new();
    for _ in 0..10_000 {
        let deadline = clock + 1_000_000;
        story
            .tick(
                SliceBudget {
                    instructions: 64,
                    deadline_ns: Some(deadline),
                    ..Default::default()
                },
                || {
                    clock += 10_000;
                    clock
                },
            )
            .unwrap();
        if story.driver().adapter().stage_ready()
            && let Some(node) =
                story.driver().adapter().stage().nodes().find(
                    |node| matches!(&node.kind,NodeKind::Text(text) if text.as_ref()=="progress"),
                )
        {
            assert_eq!(
                node.props.x, node.props.y,
                "one synchronous assignment segment stays coherent"
            );
            let value = node.props.x as u32;
            if value != 0 && seen.last() != Some(&value) {
                seen.push(value);
            }
        }
        if story.driver().state() == StoryState::Finished && !story.needs_tick() {
            break;
        }
    }
    assert_eq!(
        seen,
        (1..=12).collect::<Vec<_>>(),
        "each settled batch must reach its host before more script work"
    );
    assert_eq!(story.driver().state(), StoryState::Finished);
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
        assert_eq!(story.driver().state(), StoryState::Running);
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
        assert_eq!(story.driver().state(), StoryState::Finished);
    }
}

#[test]
fn repeated_same_time_ticks_finish_activity_maintenance_and_run_callbacks() {
    let mut story = runtime(
        r#"
        fn main() {
            let node = stack();
            stage.replace(node);
            for index in 0 .. 40 { delay(10).run(owner: node); }
            let gate = completion();
            spawn(|| gate.resolve("done"), owner: node);
            if await gate != "done" { throw "callback result"; }
            narrator("callback resumed");
        }
        "#,
    );
    for _ in 0..10_000 {
        story.tick(SliceBudget::default(), || 0).unwrap();
        if story.driver().ui().session().view().interaction.is_some() {
            break;
        }
    }
    assert_eq!(story.clock.sampled_ns(), 0);
    assert!(matches!(
        story.driver().ui().session().view().interaction,
        Some(InteractionView::Dialogue(_))
    ));
}

#[test]
fn fractional_activity_deadlines_round_up_to_the_host_clock() {
    use reel_core::clock::MonoTime;
    let mut story = runtime(
        "fn main() { await delay(0.1).run(); await delay(0.2).run(); narrator(\"ready\"); }",
    );
    let settle = |story: &mut StoryRuntime, time| {
        for _ in 0..10_000 {
            if !story.needs_work() {
                return;
            }
            story.tick(SliceBudget::default(), || time).unwrap();
        }
        panic!("fractional delay did not reach a timed wait");
    };
    settle(&mut story, 0);
    assert_eq!(
        story.wake_deadline(MonoTime(0)),
        Some(MonoTime(100_000_000))
    );
    story.tick(SliceBudget::default(), || 100_000_000).unwrap();
    settle(&mut story, 100_000_000);
    let deadline = story.wake_deadline(MonoTime(100_000_000)).unwrap();
    assert_eq!(deadline, MonoTime(300_000_001));
    story.tick(SliceBudget::default(), || deadline.0).unwrap();
    settle(&mut story, deadline.0);
    assert!(matches!(
        story.driver().ui().session().view().interaction,
        Some(InteractionView::Dialogue(_))
    ));
}

#[test]
fn pure_delays_sleep_at_deadlines_and_suspension_preserves_remaining_time() {
    use reel_core::clock::MonoTime;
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
        story.wake_deadline(MonoTime(0)),
        Some(MonoTime(2_000_000_000))
    );
    // Time spent executing or recording after a tick consumes the same wait.
    assert_eq!(
        story.wake_deadline(MonoTime(500_000_000)),
        Some(MonoTime(2_000_000_000))
    );
    story.tick(SliceBudget::default(), || 500_000_000).unwrap();
    assert_eq!(
        story.tick_interval(),
        std::time::Duration::from_millis(1500)
    );
    assert_eq!(
        story.wake_deadline(MonoTime(750_000_000)),
        Some(MonoTime(2_000_000_000))
    );
    story.suspend(500_000_000).unwrap();
    assert!(!story.needs_tick());
    assert_eq!(story.wake_deadline(MonoTime(20_000_000_000)), None);
    story
        .tick(SliceBudget::default(), || panic!("suspended timer polled"))
        .unwrap();
    story.resume(20_500_000_000);
    assert_eq!(
        story.wake_deadline(MonoTime(20_500_000_000)),
        Some(MonoTime(22_000_000_000))
    );
    story
        .tick(SliceBudget::default(), || 21_000_000_000)
        .unwrap();
    assert_eq!(story.tick_interval(), std::time::Duration::from_secs(1));
    assert_eq!(
        story.wake_deadline(MonoTime(21_900_000_000)),
        Some(MonoTime(22_000_000_000))
    );
    assert_eq!(
        story.wake_deadline(MonoTime(22_100_000_000)),
        Some(MonoTime(22_100_000_000))
    );
    for _ in 0..10_000 {
        if !story.needs_tick() {
            break;
        }
        story
            .tick(SliceBudget::default(), || 22_000_000_000)
            .unwrap();
    }
    assert_eq!(story.driver().state(), StoryState::Finished);
    assert!(!story.needs_tick());
    assert_eq!(story.wake_deadline(MonoTime(22_000_000_000)), None);
}

#[test]
fn completed_speech_reveal_wakes_the_waiting_story_without_polling_incomplete_playback() {
    use reel_core::identity::{FrameId, SurfaceEpoch};
    use reel_ui::{
        app::{RenderRoot, RenderRootOptions},
        bridge::{
            BridgeLimits, NoticeResult, PresentationBridge, PresentationNotice, PresentationOutcome,
        },
        core::Widget,
    };

    let code = r#"fn main() {
        stage.replace(stack(width:100,height:100));
        let speech=narrator("AB",wait:false);
        speech.revealed().wait();
        narrator("next");
    }"#;
    for encoded in [false, true] {
        for manual in [false, true] {
            let driver = compiled_driver(code, "reveal_wake", SessionId(73), encoded);
            let widget = driver.widget().prepare();
            let root = widget.id();
            let tree = RenderRoot::new(
                widget,
                |_| {},
                RenderRootOptions {
                    default_properties: std::sync::Arc::new(Default::default()),
                    use_system_fonts: false,
                    size_policy: reel_ui::app::WindowSizePolicy::User,
                    size: reel_ui::dpi::PhysicalSize::new(640, 420),
                    scale_factor: 1.,
                    default_font: None,
                },
            );
            let mut bridge = PresentationBridge::new(
                tree,
                SurfaceEpoch(1),
                BridgeLimits {
                    geometry: reel_ui::app::GeometryLimits { max_bytes: 1 << 20 },
                    max_candidates: 1,
                    max_bridge_bytes: 64 << 10,
                    max_snapshot_bytes: 8 << 20,
                },
            )
            .unwrap();
            let mut story = StoryRuntime::new(driver, None);
            let settle = |story: &mut StoryRuntime, time| {
                for _ in 0..10_000 {
                    if !story.needs_work() {
                        return;
                    }
                    story.tick(SliceBudget::default(), || time).unwrap();
                }
                panic!("speech playback did not settle");
            };
            settle(&mut story, 0);
            let driver = story.driver_mut().unwrap();
            driver.sync(&mut bridge, root).unwrap();
            let (source, receipt) = driver
                .record(&mut bridge, root, FrameId(1))
                .unwrap()
                .expect("initial speech frame");
            assert_eq!(
                bridge.resolve(PresentationNotice::new(
                    source.key(),
                    SurfaceEpoch(1),
                    PresentationOutcome::Accepted(FrameId(1)),
                )),
                NoticeResult::Accepted
            );
            driver.presented(&bridge, &receipt).unwrap();
            story.wake_input();
            assert!(
                !story.needs_work(),
                "incomplete reveal must leave the VM asleep"
            );
            assert!(story.needs_tick(), "accepted text needs playback time");
            let session = story.driver().ui().session();
            let owner = session.root_owner();
            let id = session.view().interaction.unwrap().id();
            if manual {
                assert_eq!(
                    send_input(&mut story, owner, InputAction::Advance(id)),
                    reel_engine::InputOutcome::Revealed
                );
                story.wake_input();
            } else {
                story.tick(SliceBudget::default(), || 0).unwrap();
                story.tick(SliceBudget::default(), || 40_000_000).unwrap();
                assert!(matches!(story.driver().ui().session().view().interaction,
                    Some(InteractionView::Dialogue(d)) if d.lines()[0].visible_text()=="A"
                        && !d.lines()[0].playback_complete() && !d.awaiting_advance()));
                assert!(
                    !story.needs_work(),
                    "partial reveal must leave the VM asleep"
                );
                story.tick(SliceBudget::default(), || 100_000_000).unwrap();
            }
            settle(&mut story, 100_000_000);
            assert!(matches!(story.driver().ui().session().view().interaction,
                Some(InteractionView::Dialogue(d)) if d.id()==id && d.text()=="AB"
                    && d.lines()[0].playback_complete() && d.awaiting_advance()));
            assert!(
                story
                    .driver()
                    .ui()
                    .session()
                    .read_progress()
                    .ids()
                    .next()
                    .is_none()
            );
            assert!(
                !story.needs_tick(),
                "a completed reveal must sleep while awaiting input"
            );
            story
                .tick(SliceBudget::default(), || panic!("advance wait must sleep"))
                .unwrap();
            assert_eq!(
                send_input(&mut story, owner, InputAction::Advance(id)),
                reel_engine::InputOutcome::Completed
            );
            story.wake_input();
            settle(&mut story, 100_000_000);
            assert!(matches!(story.driver().ui().session().view().interaction,
                Some(InteractionView::Dialogue(d)) if d.text()=="next"));
            story.close().unwrap();
            drain(&mut story);
        }
    }
}

#[test]
fn animations_progress_with_dialogue_and_paused_windows_sleep() {
    let mut story = runtime(
        r#"fn main() {
        let node = text("moving");
        stage.replace(node);
        let activity = tween(node, x: 100, duration: 1).run();
        narrator("moving dialogue");
        if node.x != 50 { throw "dialogue blocked animation"; }
        activity.pause();
        narrator("paused dialogue");
        if node.x != 50 { throw "pause advanced"; }
        activity.resume();
        if await activity != "Completed" || node.x != 100 { throw "await not resumed"; }
    }"#,
    );
    let work = |story: &mut StoryRuntime, ns| {
        for _ in 0..10_000 {
            if !story.needs_work() {
                return;
            }
            story.tick(SliceBudget::default(), || ns).unwrap();
        }
        panic!("window work did not settle");
    };
    work(&mut story, 0);
    assert!(story.needs_tick());
    assert_eq!(
        story.tick_interval(),
        std::time::Duration::from_nanos(16_666_667)
    );
    story.tick(SliceBudget::default(), || 500_000_000).unwrap();
    assert!(
        !story.needs_work(),
        "animation must not busy-run the waiting VM"
    );
    reveal_and_advance(&mut story);
    story.wake_input();
    work(&mut story, 500_000_000);
    assert!(!story.needs_tick());
    story
        .tick(SliceBudget::default(), || {
            panic!("paused window should sleep")
        })
        .unwrap();
    reveal_and_advance(&mut story);
    story.wake_input();
    work(&mut story, 10_000_000_000);
    assert!(story.needs_tick());
    story
        .tick(SliceBudget::default(), || 10_500_000_000)
        .unwrap();
    work(&mut story, 10_500_000_000);
    assert_eq!(story.driver().state(), StoryState::Finished);
    assert!(!story.needs_tick());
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
    assert_eq!(story.driver().ui().session().view().history.len(), 1);
    drain(&mut story);
    assert_eq!(story.driver().ui().session().view().history.len(), 1);
    assert!(matches!(
        story.driver().ui().session().view().interaction,
        Some(InteractionView::Dialogue(_))
    ));
    story
        .tick(SliceBudget::default(), || panic!("waiting must not run VM"))
        .unwrap();
    let owner = reveal_and_advance(&mut story);
    story.wake_input();
    drain(&mut story);
    let Some(InteractionView::Choice(choice)) = story.driver().ui().session().view().interaction
    else {
        panic!("choice")
    };
    let option = choice.options()[0].id().clone();
    send_input(&mut story, owner, InputAction::Select(option));
    story.wake_input();
    let clock = window_tick(&mut story);
    // The synthetic clock measures yielding, not scene construction time.
    // A constructor's parameter defaults may span several bounded ticks.
    for _ in 0..8 {
        if story.driver().adapter().stage().revision() > 0 {
            break;
        }
        window_tick(&mut story);
    }
    assert!(story.driver().adapter().stage().revision() > 0);
    assert_eq!(story.driver().state(), StoryState::Running);
    assert!(clock >= 2_000_000);
    drain(&mut story);
    assert_eq!(story.driver().state(), StoryState::Finished);
    let heap = story.driver().adapter().vm().heap().stats();
    eprintln!(
        "1200 scene replacements: peak_charged_bytes={}, peak_pending_bytes={}",
        heap.peak_charged_bytes, heap.peak_pending_bytes
    );
    assert_eq!(
        story.driver().ui().session().owner_lifecycle(owner),
        Some(OwnerLifecycle::Retired)
    );
    story.close().unwrap();
    assert!(story.close_complete());

    let mut waiting = runtime(text);
    drain(&mut waiting);
    let owner = waiting.driver().ui().session().root_owner();
    waiting.close().unwrap();
    drain(&mut waiting);
    assert!(waiting.close_complete());
    assert_eq!(
        waiting.driver().ui().session().owner_lifecycle(owner),
        Some(OwnerLifecycle::Retired)
    );
    assert!(waiting.driver().adapter().task().is_none());

    let mut faulted = runtime("fn main() {\n    throw \"boom\";\n}");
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
    assert!(matches!(faulted.driver().state(), StoryState::Faulted(_)));
    faulted.close().unwrap();
    drain(&mut faulted);
    assert!(faulted.close_complete());
}
