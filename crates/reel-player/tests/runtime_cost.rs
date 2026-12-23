//! Host scheduling, memory and reclamation regressions.
use aside_vm::GcPhase;
use reel_engine::{
    Epoch, Session, SessionId,
    aside::{SliceBudget, VmLimits},
};
use reel_player::{aside_session::AsideSessionUi, story_runtime::StoryRuntime};
fn runtime(source: &str) -> StoryRuntime {
    StoryRuntime::new(
        AsideSessionUi::from_compiled(
            Session::new(SessionId(91), Epoch(1)).unwrap(),
            reel_engine::aside::source::compile_story(source, "runtime_cost", 1, "main").unwrap(),
            "en",
            VmLimits::default(),
            reel_player::assets::Assets::selected(Default::default(), Default::default()),
            Default::default(),
        )
        .unwrap(),
        None,
    )
}

fn settle(runtime: &mut StoryRuntime, now: u64) {
    for _ in 0..30_000 {
        runtime.tick(SliceBudget::default(), || now).unwrap();
        if !runtime.needs_tick() || runtime.tick_interval() > std::time::Duration::from_millis(1) {
            return;
        }
    }
    panic!("runtime did not settle");
}

#[test]
fn pending_asset_maintenance_reuses_request_storage() {
    use reel_core::{budget::QueueLimits, test_support::MemoryAssetIo};
    use reel_player::assets::{AssetKind, AssetOptions, Assets};

    for count in [1, 16, 64] {
        let limits = QueueLimits {
            max_requests: 64,
            max_bytes: 1 << 20,
        };
        let assets = Assets::with_io(AssetOptions::default(), |_, wake, _, _| {
            Ok::<_, std::convert::Infallible>(Box::new(MemoryAssetIo::new(limits, limits, wake)))
        })
        .unwrap();
        let requests = (0..count)
            .map(|index| {
                assets
                    .request(format!("pending/{index}"), AssetKind::Image)
                    .unwrap()
            })
            .collect::<Vec<_>>();
        // The existing memory adapter holds admitted descriptions until an
        // explicit completion, keeping IO and decode work out of this measure.
        assets.maintain();
        assert!(assets.pending_io());
        let stats = allocation_counter::measure(|| {
            for _ in 0..3 {
                assets.maintain();
            }
        });
        assert_eq!(
            stats.count_total, 0,
            "waiting IO must reuse its request map"
        );
        for request in requests {
            assert!(assets.take_ready(request).unwrap().is_none());
        }
        assets.close();
        assert!(!assets.pending_io());
    }
}

#[test]
fn history_and_script_collection_clear_reclaim_before_sleeping() {
    for clear in ["game.reading().clear_history();", "history.clear();"] {
        let source = if clear.starts_with("game") {
            format!(
                r#"
                fn main() {{
                    let history = game.history();
                    for i in 0..1000 {{ game.record(f"line {{i}}"); }}
                    await delay(1).run();
                    {clear}
                    if history.len() != 0 {{ throw "history not cleared"; }}
                    await delay(1).run();
                }}
            "#
            )
        } else {
            r#"
                fn main() {
                    let history = [];
                    for i in 0..1000 { history.append([i]); }
                    await delay(1).run();
                    history.clear();
                    if history.len() != 0 { throw "array not cleared"; }
                    await delay(1).run();
                }
            "#
            .into()
        };
        let mut runtime = runtime(&source);
        settle(&mut runtime, 0);
        let before = runtime.driver().adapter().vm().heap().stats();
        settle(&mut runtime, 2_000_000_000);
        let after = runtime.driver().adapter().vm().heap().stats();
        assert!(after.collections > before.collections, "{clear}");
        assert!(
            after.live_objects < before.live_objects / 2,
            "{clear}: {before:?} -> {after:?}"
        );
        assert_eq!(after.pending_bytes, 0);
        assert!(!runtime.driver().adapter().vm().heap().collection_due());
    }
}

#[test]
fn one_dict_removal_uses_allocation_pressure_while_clear_requests_reclamation() {
    let mut runtime = runtime(
        r#"
        fn main() {
            let retained = [];
            for i in 0..1000 { retained.append([i]); }
            let records = model({gone: [1], kept: [2]});
            let alias = records.kept;
            stage.replace(text(value: derive(|| f"left={records.len()}")));
            await delay(1).run();
            let removed = records.remove("gone");
            if removed[0] != 1 || records.len() != 1 || alias[0] != 2 || retained.len() != 1000 {
                throw "remove changed retained aliases";
            }
            await delay(1).run();
            records.clear();
            retained.clear();
            if records.len() != 0 || alias[0] != 2 || removed[0] != 1 { throw "clear changed retained aliases"; }
            await delay(1).run();
        }
    "#,
    );
    settle(&mut runtime, 0);
    runtime.driver_mut().unwrap().begin_collection().unwrap();
    while runtime.driver().adapter().vm().heap().phase() != GcPhase::Idle {
        runtime
            .driver_mut()
            .unwrap()
            .gc_step(Default::default())
            .unwrap();
    }
    let before = runtime.driver().adapter().vm().heap().stats();
    settle(&mut runtime, 2_000_000_000);
    let removed = runtime.driver().adapter().vm().heap().stats();
    assert_eq!(
        removed.collections, before.collections,
        "one removal must not rescan the retained heap"
    );
    assert!(!runtime.driver().adapter().vm().heap().collection_due());
    assert!(runtime.driver().adapter().stage().nodes().any(|node| matches!(&node.kind, reel_ui::stage::NodeKind::Text(text) if text.as_ref() == "left=1")));
    settle(&mut runtime, 4_000_000_000);
    let cleared = runtime.driver().adapter().vm().heap().stats();
    assert!(cleared.collections > removed.collections);
    assert!(cleared.live_objects < before.live_objects / 2);
    assert_eq!(cleared.pending_bytes, 0);
    assert!(!runtime.driver().adapter().vm().heap().collection_due());
    assert!(runtime.driver().adapter().stage().nodes().any(|node| matches!(&node.kind, reel_ui::stage::NodeKind::Text(text) if text.as_ref() == "left=0")));
}

#[test]
fn finite_object_quota_can_reclaim_short_lived_values() {
    let driver = AsideSessionUi::from_compiled(Session::new(SessionId(91), Epoch(1)).unwrap(), reel_engine::aside::source::compile_story("fn main() { for i in 0..1000 { let garbage = [i]; } narrator(\"done\", history: false); }", "finite_cost", 1, "main").unwrap(), "en", VmLimits {
            heap: aside_vm::HeapLimits {
                max_objects: 256,
                ..Default::default()
            },
            ..Default::default()
        }, reel_player::assets::Assets::selected(Default::default(), Default::default()), Default::default())
    .unwrap();
    let mut runtime = StoryRuntime::new(driver, None);
    for _ in 0..100_000 {
        runtime
            .tick(
                SliceBudget {
                    instructions: 1,
                    ..Default::default()
                },
                || 0,
            )
            .unwrap();
        if !runtime.needs_tick() {
            assert!(matches!(runtime.driver().ui().session().view().interaction,
                Some(reel_engine::InteractionView::Dialogue(dialogue)) if dialogue.text() == "done"));
            return;
        }
    }
    panic!("finite quota failed to settle");
}

#[test]
fn constructing_animated_layers_makes_progress_with_short_slices() {
    let source = r#"
        fn main() {
            stage.replace(stack(width: 960, height: 544));
            let world = stack(width: 1200, height: 720);
            for i in 0..24 {
                let x = 40 + (i % 8) * 140;
                let layer = image("layer.png", x: x, width: 190, height: 254, opacity: 0.65);
                world.add(layer);
                repeat(sequence(
                    tween(layer, x: x + 80, rotation: 12, opacity: 0.9,
                        duration: 1.5, easing: "sine_in_out"),
                    tween(layer, x: x, rotation: -8, opacity: 0.65,
                        duration: 1.5, easing: "sine_in_out")
                )).run(owner: world);
            }
            let sparks = particles("spark.png", x: 600, y: 300, seed: 17, blend: "add");
            world.add(sparks);
            let view = camera(width: 960, height: 544, camera_x: 600, camera_y: 360, clip: true) {
                world;
            };
            game.configure(title: "constructed");
            stage.replace(view);
            await delay(0.01).run();
            game.configure(title: "finished");
        }
    "#;
    let mut runtime = runtime(source);
    for step in 0..20_000 {
        // Sampling time and entering the VM consume the whole first slice.
        // A resumed turn must reach the VM before sampling another clock batch.
        let mut now = step * 1_000_000;
        runtime
            .tick(
                SliceBudget {
                    deadline_ns: Some(now + 4),
                    ..Default::default()
                },
                || {
                    now += 1;
                    now
                },
            )
            .unwrap();
        if runtime.driver().adapter().game_settings().title == "finished" {
            return;
        }
    }
    let adapter = runtime.driver().adapter();
    panic!(
        "construction stalled: nodes={} location={:?} stats={:?}",
        adapter.stage().nodes().count(),
        adapter
            .task()
            .and_then(|task| adapter.vm().task_location(task).unwrap()),
        adapter.vm().stats()
    );
}

#[test]
fn low_allocation_wakeups_do_not_rescan_retained_values() {
    let rows = 10_000;
    let source = format!(
        r#"
        let items = [];
        fn main() {{
            for i in 0..{rows} {{ items.append([i, i]); }}
            let label = text("stable");
            stage.replace(label);
            await delay(1).run();
            for i in 0..10000 {{ label.x = i; }}
            if items.len() != {rows} || items[{last}][1] != {last} || label.x != 9999 {{ throw "lost retained data"; }}
            for i in 0..100 {{ await delay(1).run(); label.y = i; }}
            if label.y != 99 {{ throw "lost interaction update"; }}
            await delay(1).run();
            narrator("done", history: false);
        }}
    "#,
        last = rows - 1
    );
    let mut runtime = runtime(&source);
    settle(&mut runtime, 0);
    settle(&mut runtime, 2_000_000_000);
    let before = runtime.driver().adapter().vm().heap().stats();
    for i in 1..=101 {
        settle(&mut runtime, (i + 1) * 2_000_000_000);
    }
    let after = runtime.driver().adapter().vm().heap().stats();
    assert!(runtime.driver().ui().session().view().interaction.is_some());
    assert!(
        after.collections - before.collections < 20,
        "low-allocation wakeups repeatedly scanned the retained graph"
    );
}
