//! Host scheduling, memory and reclamation regressions.
use reel_engine::{
    Epoch, Reading, SessionId,
    aside::{SliceBudget, VmLimits},
};
use reel_player::session::Game;
fn runtime(source: &str) -> Game {
    Game::from_compiled(
        Reading::new(SessionId(91), Epoch(1)).unwrap(),
        reel_engine::aside::source::compile_story(source, "runtime_cost", 1, "main").unwrap(),
        "en",
        VmLimits::default(),
        reel_player::assets::Assets::selected(Default::default(), Default::default()),
        Default::default(),
    )
    .unwrap()
}

fn settle(runtime: &mut Game, now: u64) {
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
            Ok::<_, std::convert::Infallible>(Box::new(MemoryAssetIo::new(limits, wake)))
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
        if runtime.session.game_settings().title == "finished" {
            return;
        }
    }
    let adapter = &runtime.session;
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
    let before = runtime.session.vm().heap().stats();
    for i in 1..=101 {
        settle(&mut runtime, (i + 1) * 2_000_000_000);
    }
    let after = runtime.session.vm().heap().stats();
    assert!(runtime.session.reader().view().interaction.is_some());
    assert!(
        after.collections - before.collections < 20,
        "low-allocation wakeups repeatedly scanned the retained graph"
    );
}
