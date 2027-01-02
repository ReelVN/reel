use super::*;
use super::models::{advance_dialogue, drive, prepared};
use super::super::story::CheckpointConfig;

fn dialogue_text(vm: &Session) -> String {
    match vm.reading.view().interaction {
        Some(crate::InteractionView::Dialogue(d)) => d.text().to_owned(),
        other => panic!("expected dialogue interaction, got {other:?}"),
    }
}

#[test]
fn hot_ring_short_rollback_replays_zero_delta_events() {
    let mut vm = prepared(
        r#"
        fn opening() { story.play("linear", { count: 0 }); }
        fn linear(s) {
            saves.track_history(true);
            for i in 0 .. 12 {
                s.count = i;
                narrator(f"line-{i}:{s.count}");
            }
        }"#,
    );
    vm.set_checkpoint_config(CheckpointConfig {
        hot_capacity: 6,
        coarse_interval: 128,
        coarse_capacity: 8,
        max_bytes: 64 * 1024 * 1024,
    });

    drive(&mut vm, false);
    assert_eq!(dialogue_text(&vm), "line-0:0");
    for expected in 1..10 {
        advance_dialogue(&mut vm);
        assert_eq!(dialogue_text(&vm), format!("line-{expected}:{expected}"));
    }

    // Target 2 lines back (line-7), which is inside the 6-entry hot ring.
    let history = vm.reading.view().history;
    let target_group = history[7].interaction_id().generation();
    assert_eq!(history[7].text(), "line-7:7");

    vm.history_jump(&mut None, target_group).unwrap();
    assert!(
        vm.advance_jump(&mut None, "en", SliceBudget::default(), || 0)
            .unwrap()
    );
    assert_eq!(
        vm.last_jump_replayed_events(),
        0,
        "exact hot-ring checkpoint hit should replay 0 delta events"
    );
    vm.commit_jump(&mut None).unwrap();
    assert_eq!(dialogue_text(&vm), "line-7:7");

    // Advancing forward from the restored checkpoint should continue cleanly.
    advance_dialogue(&mut vm);
    assert_eq!(dialogue_text(&vm), "line-8:8");
}

#[test]
fn coarse_ring_long_jump_replays_only_delta_from_nearest_checkpoint() {
    let mut vm = prepared(
        r#"
        fn opening() { story.play("long_run", { total: 0 }); }
        fn long_run(s) {
            saves.track_history(true);
            for i in 0 .. 85 {
                s.total += i;
                narrator(f"step-{i}:{s.total}");
            }
        }"#,
    );
    vm.set_checkpoint_config(CheckpointConfig {
        hot_capacity: 4,
        coarse_interval: 32,
        coarse_capacity: 8,
        max_bytes: 64 * 1024 * 1024,
    });

    drive(&mut vm, false);
    for _ in 1..80 {
        advance_dialogue(&mut vm);
    }
    assert_eq!(dialogue_text(&vm), "step-79:3160");

    // Coarse checkpoints should exist at 0, 32, 64; hot ring holds 76..=79.
    let stats = vm.checkpoint_stats();
    assert_eq!(stats.hot_len, 4);
    assert_eq!(stats.coarse_len, 3);

    // Jump to step 40: outside the hot ring, nearest coarse checkpoint is 32,
    // so only 40 - 32 = 8 delta events should be replayed.
    let target_group = vm.reading.view().history[40].interaction_id().generation();
    vm.history_jump(&mut None, target_group).unwrap();
    assert!(
        vm.advance_jump(&mut None, "en", SliceBudget::default(), || 0)
            .unwrap()
    );
    assert_eq!(
        vm.last_jump_replayed_events(),
        8,
        "coarse-ring jump to step 40 should restore from step 32 and replay 8 events"
    );
    vm.commit_jump(&mut None).unwrap();
    assert_eq!(dialogue_text(&vm), "step-40:820");

    // Continue forward after coarse checkpoint restore.
    advance_dialogue(&mut vm);
    assert_eq!(dialogue_text(&vm), "step-41:861");
}

#[test]
fn checkpoint_rings_enforce_capacity_and_memory_bounds() {
    let mut vm = prepared(
        r#"
        fn opening() { story.play("bounded", {}); }
        fn bounded(s) {
            for i in 0 .. 25 {
                narrator(f"item-{i}");
            }
        }"#,
    );
    vm.set_checkpoint_config(CheckpointConfig {
        hot_capacity: 3,
        coarse_interval: 4,
        coarse_capacity: 2,
        max_bytes: 64 * 1024 * 1024,
    });

    drive(&mut vm, false);
    for _ in 1..20 {
        advance_dialogue(&mut vm);
        let stats = vm.checkpoint_stats();
        assert!(stats.hot_len <= 3, "hot_len exceeded cap: {}", stats.hot_len);
        assert!(
            stats.coarse_len <= 2,
            "coarse_len exceeded cap: {}",
            stats.coarse_len
        );
    }

    // Tighten max_bytes to roughly a single checkpoint and verify immediate eviction.
    let before = vm.checkpoint_stats();
    assert!(before.unique_len >= 2);
    let single_budget = (before.retained_bytes / before.unique_len as u64).max(1);
    vm.set_checkpoint_config(CheckpointConfig {
        hot_capacity: 3,
        coarse_interval: 4,
        coarse_capacity: 2,
        max_bytes: single_budget,
    });
    let after = vm.checkpoint_stats();
    assert!(
        after.retained_bytes <= single_budget,
        "retained_bytes {} exceeded max_bytes {}",
        after.retained_bytes,
        single_budget
    );
    assert!(after.unique_len <= 1);
}

#[test]
fn abort_jump_restores_previous_foreground_on_both_checkpoint_hit_and_miss() {
    let mut vm = prepared(
        r#"
        fn opening() { story.play("chapter", { counter: 0 }); }
        fn chapter(s) {
            saves.track_history(true);
            for i in 0 .. 10 {
                s.counter = i * 10;
                narrator(f"line-{i}:{s.counter}");
            }
        }"#,
    );
    drive(&mut vm, false);
    for _ in 1..6 {
        advance_dialogue(&mut vm);
    }
    assert_eq!(dialogue_text(&vm), "line-5:50");
    let original_id = vm.reading.view().interaction.unwrap().id();
    let usage = vm.vm.heap().budget_usage();
    let charged_before = usage.charged_bytes();

    // 1. Abort a checkpoint-hit jump (hot ring hit to line-3).
    let target_hit = vm.reading.view().history[3].interaction_id().generation();
    vm.history_jump(&mut None, target_hit).unwrap();
    assert!(
        vm.advance_jump(&mut None, "en", SliceBudget::default(), || 0)
            .unwrap()
    );
    vm.abort_jump(&mut None).unwrap();
    assert!(!vm.jumping());
    assert_eq!(dialogue_text(&vm), "line-5:50");
    assert_eq!(vm.reading.view().interaction.unwrap().id(), original_id);
    let stats_hit = vm.vm.heap().stats();
    assert_eq!(
        stats_hit.charged_bytes,
        stats_hit.reserved_bytes + stats_hit.payload_bytes + stats_hit.external_bytes
    );
    assert!(stats_hit.charged_bytes <= charged_before);

    // 2. Abort a checkpoint-miss jump (clear checkpoints, jump to line-2, then abort).
    vm.set_checkpoint_config(CheckpointConfig {
        hot_capacity: 0,
        coarse_interval: 0,
        coarse_capacity: 0,
        max_bytes: 0,
    });
    let target_miss = vm.reading.view().history[2].interaction_id().generation();
    vm.history_jump(&mut None, target_miss).unwrap();
    assert!(
        vm.advance_jump(&mut None, "en", SliceBudget::default(), || 0)
            .unwrap()
    );
    vm.abort_jump(&mut None).unwrap();
    assert!(!vm.jumping());
    assert_eq!(dialogue_text(&vm), "line-5:50");
    assert_eq!(vm.reading.view().interaction.unwrap().id(), original_id);
    let stats_miss = vm.vm.heap().stats();
    assert_eq!(
        stats_miss.charged_bytes,
        stats_miss.reserved_bytes + stats_miss.payload_bytes + stats_miss.external_bytes
    );
    assert!(stats_miss.charged_bytes <= charged_before);

    // Live execution continues cleanly after both aborts.
    advance_dialogue(&mut vm);
    assert_eq!(dialogue_text(&vm), "line-6:60");
}
