use super::*;
use crate::HeapBudgetUsage;

fn hotspots() -> Hotspots {
    Hotspots::new(&HeapBudgetUsage::new(u64::MAX)).unwrap()
}

#[test]
fn exact_denominators_and_queries_distinguish_unmeasured_and_completed_samples() {
    let stages = Stages::default();
    let hotspots = hotspots();
    stages.begin_slice();
    for _ in 0..255 {
        let start = stages.start(0);
        stages.finish(0, start, None, &hotspots);
    }
    stages.end_slice();
    assert!(stages.start(0).is_none());
    let row = stages.snapshot()[0];
    assert_eq!(row.calls, 256);
    assert_eq!(row.eligible_slices, 1);
    assert_eq!(row.eligible_calls, 255);
    assert_eq!((row.selected_calls, row.samples), (3, 3));
    assert_eq!(row.calls - row.selected_calls, 253);
    assert_eq!(row.clock_queries, 8); // Three pairs and one publication pair.
    assert_eq!(row.overhead_samples, 1);
    assert_eq!(row.location_missing_samples, 3);
    assert_eq!(row.location_dropped_samples, 0);
}

#[test]
fn slices_rotate_one_eligible_stage_and_other_nested_stages_only_count_calls() {
    let stages = Stages::default();
    let hotspots = hotspots();
    for _ in 0..12 {
        stages.begin_slice();
        for phase in 0..PHASES {
            let start = stages.start(phase);
            stages.finish(phase, start, None, &hotspots);
        }
        stages.end_slice();
    }
    for row in stages.snapshot() {
        assert_eq!(
            (row.calls, row.eligible_slices, row.eligible_calls),
            (12, 2, 2)
        );
        assert_eq!(
            (row.selected_calls, row.samples, row.clock_queries),
            (1, 1, 4)
        );
    }
}

#[test]
fn unfinished_samples_and_disabling_selection_are_not_reported_as_zero_duration() {
    let stages = Stages::default();
    stages.begin_slice();
    assert!(stages.start(0).is_some());
    stages.end_slice();
    let row = stages.snapshot()[0];
    assert_eq!(
        (row.selected_calls, row.samples, row.clock_queries),
        (1, 0, 1)
    );
    assert_eq!(row.selected_calls - row.samples, 1);
    stages.force(Some(None));
    stages.begin_slice();
    assert!(stages.start(1).is_none());
    stages.end_slice();
    let row = stages.snapshot()[1];
    assert_eq!(
        (row.calls, row.eligible_slices, row.clock_queries),
        (1, 0, 0)
    );
}

#[test]
fn bounded_location_losses_keep_the_completed_stage_duration_and_exact_loss_count() {
    let stages = Stages::default();
    let hotspots = hotspots();
    let rejected = (0..100_000)
        .find_map(|pc| {
            let point = StepPoint {
                pc,
                ..Default::default()
            };
            (!hotspots.record(point, 0, 1)).then_some(point)
        })
        .unwrap();
    stages.begin_slice();
    let start = stages.start(0);
    stages.finish(0, start, Some(rejected), &hotspots);
    stages.end_slice();
    let row = stages.snapshot()[0];
    assert_eq!(
        (
            row.samples,
            row.location_dropped_samples,
            row.location_missing_samples
        ),
        (1, 1, 0)
    );
}

#[test]
fn field_order_and_checked_deltas_cover_every_new_metric() {
    let before = StepCost::default();
    let after = StepCost {
        calls: 1,
        samples: 2,
        sample_wall_ns: 3,
        eligible_slices: 4,
        eligible_calls: 5,
        selected_calls: 6,
        clock_queries: 7,
        location_dropped_samples: 8,
        location_missing_samples: 9,
        overhead_samples: 10,
        overhead_wall_ns: 11,
    };
    assert_eq!(after.metrics(), std::array::from_fn(|i| i as u64 + 1));
    assert_eq!(StepCost::METRIC_NAMES[6], "clock_queries");
    assert_eq!(after.checked_delta(&before), Some(after));
    assert!(before.checked_delta(&after).is_none());
}
