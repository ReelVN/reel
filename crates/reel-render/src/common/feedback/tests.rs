use super::*;
use reel_core::budget::{BudgetCategory, QueueLimits};
use reel_ui::{
    core::Widget,
    kurbo::{Affine, Rect},
    widgets::Label,
};
use std::sync::Arc;

fn immutable_sample() -> (reel_ui::frame::RenderFrame, Arc<FeedbackSnapshot>) {
    use crate::test_support::r01_fixture as fixture;
    use reel_core::identity::FrameId;
    let lifetime = Arc::new(());
    let mut widget = fixture::RecordWidget::new(reel_ui::imaging::record::Scene::new());
    widget.feedback = Some(sample(&lifetime, 0));
    let mut bridge = fixture::widget_bridge(widget, Affine::IDENTITY);
    let pool = fixture::pool();
    let frame = fixture::build(
        bridge.record(FrameId(1)).unwrap(),
        fixture::empty_snapshot(&pool),
        &pool,
    );
    let owner = frame
        .commands()
        .iter()
        .find_map(|command| match &command.op {
            reel_ui::frame::FrameOp::PushGroup(group) if group.feedback.is_some() => {
                Some(group.owner)
            }
            _ => None,
        })
        .unwrap();
    let snapshot = frame.drawing().feedback_snapshot(owner).unwrap().clone();
    (frame, snapshot)
}

fn pool(bytes: u64) -> BudgetPool {
    BudgetPool::new(
        BudgetCategory::Temporary,
        QueueLimits {
            max_requests: 128,
            max_bytes: bytes,
        },
    )
}
fn sample(lifetime: &Arc<()>, tick: u64) -> FrameFeedback {
    FrameFeedback {
        lifetime: Arc::downgrade(lifetime),
        generation: 1,
        tick,
        alpha: 0.5,
        bounds: Rect::new(0., 0., 100., 80.),
    }
}
fn grid(sample: &FrameFeedback) -> Grid {
    Grid::new(sample, [100, 80], [100, 80], [0, 1], Affine::IDENTITY)
}

#[test]
fn repeated_tick_reuses_baseline_and_advances_only_on_publish() {
    let cache = Cache::<u32>::default();
    let pool = pool(1 << 20);
    let lifetime = Arc::new(());
    let owner = Label::new("").prepare().id();
    let first = sample(&lifetime, 0);
    let r = cache.begin(owner, &first, grid(&first), &pool).unwrap();
    assert_eq!(r.baseline, None);
    cache.publish(r.finish(10, false));
    assert_eq!(cache.resident_bytes(|_, _| Ok(100)).unwrap(), 100);
    let second = sample(&lifetime, 1);
    let r = cache.begin(owner, &second, grid(&second), &pool).unwrap();
    assert_eq!(r.baseline, Some(10));
    cache.publish(r.finish(20, false));
    let repeat = cache.begin(owner, &second, grid(&second), &pool).unwrap();
    assert_eq!(repeat.baseline, Some(10));
    cache.publish(repeat.finish(21, false));
    assert_eq!(cache.resident_bytes(|_, _| Ok(100)).unwrap(), 200);
    let next = sample(&lifetime, 8); // Late sampling coalesces; no missing-frame loop.
    let discarded = cache.begin(owner, &next, grid(&next), &pool).unwrap();
    assert_eq!(discarded.baseline, Some(21));
    drop(discarded); // Captures, abandoned attempts and warm-only work do not publish.
    let repeat = cache.begin(owner, &second, grid(&second), &pool).unwrap();
    assert_eq!(repeat.baseline, Some(10));
}

#[test]
fn invalidated_preparation_is_rejected_before_submission() {
    let cache = Cache::<u32>::default();
    let pool = pool(1 << 20);
    let lifetime = Arc::new(());
    let owner = Label::new("").prepare().id();
    let f = sample(&lifetime, 0);
    let a = cache
        .begin(owner, &f, grid(&f), &pool)
        .unwrap()
        .finish(1, false);
    let b = cache
        .begin(owner, &f, grid(&f), &pool)
        .unwrap()
        .finish(2, false);
    cache.validate(std::slice::from_ref(&a)).unwrap();
    cache.publish(a);
    assert!(matches!(cache.validate(&[b]), Err(GpuError::Preparing)));
}

#[test]
fn resize_reactivation_and_parent_grid_start_fresh_but_prepare_is_read_only() {
    let cache = Cache::<u32>::default();
    let pool = pool(1 << 20);
    let lifetime = Arc::new(());
    let owner = Label::new("").prepare().id();
    let first = sample(&lifetime, 0);
    cache.publish(
        cache
            .begin(owner, &first, grid(&first), &pool)
            .unwrap()
            .finish(10, false),
    );
    let next = sample(&lifetime, 1);
    let mut resized = grid(&next);
    resized.size[0] = 200;
    assert!(
        cache
            .begin(owner, &next, resized, &pool)
            .unwrap()
            .baseline
            .is_none()
    );
    let mut moved_parent = grid(&next);
    moved_parent.parent = Affine::translate((3., 0.)).as_coeffs().map(f64::to_bits);
    assert!(
        cache
            .begin(owner, &next, moved_parent, &pool)
            .unwrap()
            .baseline
            .is_none()
    );
    let mut quality = grid(&next);
    quality.quality[1] = 4;
    assert!(
        cache
            .begin(owner, &next, quality, &pool)
            .unwrap()
            .baseline
            .is_none()
    );
    assert_eq!(
        cache
            .begin(owner, &next, grid(&next), &pool)
            .unwrap()
            .baseline,
        Some(10)
    );
    let reactivated = sample(&Arc::new(()), 1);
    assert!(
        cache
            .begin(owner, &reactivated, grid(&reactivated), &pool)
            .unwrap()
            .baseline
            .is_none()
    );
}

#[test]
fn retired_owner_releases_history_and_metadata_without_a_frame_cycle() {
    let cache = Cache::<Arc<()>>::default();
    let pool = pool(1 << 20);
    let lifetime = Arc::new(());
    let owner = Label::new("").prepare().id();
    let first = sample(&lifetime, 0);
    let pixels = Arc::new(());
    let weak_pixels = Arc::downgrade(&pixels);
    cache.publish(
        cache
            .begin(owner, &first, grid(&first), &pool)
            .unwrap()
            .finish(pixels, false),
    );
    assert!(weak_pixels.upgrade().is_some());
    drop(lifetime);
    cache.prune();
    assert!(weak_pixels.upgrade().is_none());
    assert_eq!(pool.usage().bytes, 0);
}

#[test]
fn metadata_is_admitted_before_growing_history() {
    let cache = Cache::<u32>::default();
    let lifetime = Arc::new(());
    let owner = Label::new("").prepare().id();
    let first = sample(&lifetime, 0);
    assert!(matches!(
        cache.begin(owner, &first, grid(&first), &pool(1)),
        Err(GpuError::Pressure {
            domain: "feedback metadata",
            ..
        })
    ));
    assert_eq!(cache.entries.lock().unwrap().values.capacity(), 0);
}

#[test]
fn a_whole_prepared_batch_has_capacity_before_any_publish() {
    let cache = Cache::<u32>::default();
    let pool = pool(1 << 20);
    let lifetime = Arc::new(());
    let first = sample(&lifetime, 0);
    let batch = (0..20)
        .map(|n| {
            cache
                .begin(Label::new("").prepare().id(), &first, grid(&first), &pool)
                .unwrap()
                .finish(n, false)
        })
        .collect::<Vec<_>>();
    let capacity = cache.entries.lock().unwrap().values.capacity();
    assert!(capacity >= batch.len());
    cache.validate(&batch).unwrap();
    for output in batch {
        cache.publish(output);
    }
    assert_eq!(cache.entries.lock().unwrap().values.capacity(), capacity);
    cache.clear();
    assert_eq!(pool.usage().bytes, 0);
}

#[test]
fn session_reset_invalidates_an_unsubmitted_cold_request() {
    let cache = Cache::<u32>::default();
    let pool = pool(1 << 20);
    let lifetime = Arc::new(());
    let first = sample(&lifetime, 0);
    let output = cache
        .begin(Label::new("").prepare().id(), &first, grid(&first), &pool)
        .unwrap()
        .finish(1, false);
    cache.clear();
    assert!(matches!(
        cache.validate(&[output]),
        Err(GpuError::Preparing)
    ));
    cache.prune();
    assert_eq!(pool.usage().bytes, 0);
}

#[test]
fn frozen_read_only_sample_survives_newer_ticks_resize_and_owner_retirement() {
    let cache = Cache::<u32>::default();
    let pool = pool(1 << 20);
    let lifetime = Arc::new(());
    let owner = Label::new("").prepare().id();
    let (old_frame, old_snapshot) = immutable_sample();
    let (_new_frame, new_snapshot) = immutable_sample();
    let old = sample(&lifetime, 1);
    cache.publish(
        cache
            .begin_sample(
                owner,
                &old,
                grid(&old),
                Some(&old_snapshot),
                Mode::Live,
                &pool,
            )
            .unwrap()
            .finish(11, false),
    );
    let capture = old_frame.drawing().capture_feedback().unwrap();
    let next = sample(&lifetime, 2);
    cache.publish(
        cache
            .begin_sample(
                owner,
                &next,
                grid(&next),
                Some(&new_snapshot),
                Mode::Live,
                &pool,
            )
            .unwrap()
            .finish(22, false),
    );
    let mut thumbnail = grid(&old);
    thumbnail.size = [20, 16];
    let read = cache
        .begin_sample(
            owner,
            &old,
            thumbnail,
            Some(&old_snapshot),
            Mode::Capture,
            &pool,
        )
        .unwrap();
    assert_eq!(read.completed.map(|(value, _)| value), Some(11));
    drop(read);
    // The frozen result and active baseline share one real allocation.
    assert_eq!(
        cache
            .resident_bytes_unique(&pool, |value| *value as usize, |_, _| Ok(100))
            .unwrap(),
        200
    );
    drop(lifetime);
    cache.prune();
    assert_eq!(
        cache
            .begin_sample(
                owner,
                &old,
                thumbnail,
                Some(&old_snapshot),
                Mode::Capture,
                &pool
            )
            .unwrap()
            .completed
            .map(|(value, _)| value),
        Some(11)
    );
    assert_eq!(cache.entries.lock().unwrap().values.len(), 1);
    drop(capture);
    cache.prune();
    assert_eq!(pool.usage().bytes, 0);
}

#[test]
fn expired_output_is_rejected_and_unretained_drawings_do_not_grow_history() {
    let cache = Cache::<u32>::default();
    let pool = pool(1 << 20);
    let lifetime = Arc::new(());
    let owner = Label::new("").prepare().id();
    let (_old_frame, old_snapshot) = immutable_sample();
    let old = sample(&lifetime, 0);
    cache.publish(
        cache
            .begin_sample(
                owner,
                &old,
                grid(&old),
                Some(&old_snapshot),
                Mode::Live,
                &pool,
            )
            .unwrap()
            .finish(0, false),
    );
    for tick in 1..30 {
        let (_frame, snapshot) = immutable_sample();
        let current = sample(&lifetime, tick);
        cache.publish(
            cache
                .begin_sample(
                    owner,
                    &current,
                    grid(&current),
                    Some(&snapshot),
                    Mode::Live,
                    &pool,
                )
                .unwrap()
                .finish(tick as u32, false),
        );
        assert_eq!(cache.entries.lock().unwrap().values.len(), 1);
    }
    assert!(matches!(
        cache.begin_sample(
            owner,
            &old,
            grid(&old),
            Some(&old_snapshot),
            Mode::Capture,
            &pool
        ),
        Err(GpuError::Readback(_))
    ));
}

#[test]
fn completed_pixels_rebase_for_a_retained_parent_and_thumbnail() {
    let lifetime = Arc::new(());
    let first = sample(&lifetime, 1);
    let mut source = grid(&first);
    let mut target = grid(&first);
    let source_parent = Affine::scale(2.) * Affine::translate((10., 3.));
    let target_parent = Affine::scale(0.25) * Affine::translate((-6., 5.));
    source.parent = source_parent.as_coeffs().map(f64::to_bits);
    target.parent = target_parent.as_coeffs().map(f64::to_bits);
    target.size = [20, 16];
    let point = reel_ui::kurbo::Point::new(17., 23.);
    let actual = target.parent_to_source(source) * (target_parent * point);
    assert!(actual.distance(source_parent * point) < 1e-10);
}

#[test]
fn excluded_pixels_make_later_samples_uncapturable_until_live_history_resets() {
    let cache = Cache::<u32>::default();
    let pool = pool(1 << 20);
    let lifetime = Arc::new(());
    let (_, first_snapshot) = immutable_sample();
    let owner = first_snapshot.owner();
    let first = sample(&lifetime, 1);
    cache.publish(
        cache
            .begin_sample(
                owner,
                &first,
                grid(&first),
                Some(&first_snapshot),
                Mode::Live,
                &pool,
            )
            .unwrap()
            .finish(11, true),
    );

    let (_, next_snapshot) = immutable_sample();
    let next = sample(&lifetime, 2);
    let pending = cache
        .begin_sample(
            owner,
            &next,
            grid(&next),
            Some(&next_snapshot),
            Mode::Live,
            &pool,
        )
        .unwrap();
    assert!(pending.capture_excluded);
    cache.publish(pending.finish(22, false));
    assert!(matches!(
        cache.begin_sample(
            owner,
            &next,
            grid(&next),
            Some(&next_snapshot),
            Mode::Capture,
            &pool,
        ),
        Err(GpuError::Readback(_))
    ));

    cache.reset_live();
    let pending = cache
        .begin_sample(
            owner,
            &next,
            grid(&next),
            Some(&next_snapshot),
            Mode::Live,
            &pool,
        )
        .unwrap();
    assert!(!pending.capture_excluded);
    cache.publish(pending.finish(33, false));
    assert!(
        cache
            .begin_sample(
                owner,
                &next,
                grid(&next),
                Some(&next_snapshot),
                Mode::Capture,
                &pool,
            )
            .is_ok()
    );
}

#[test]
fn a_retired_device_can_replay_an_old_side_but_cannot_capture_its_missing_history() {
    let original = Cache::<u32>::default();
    let replacement = Cache::<u32>::default();
    let pool = pool(1 << 20);
    let lifetime = Arc::new(());
    let (_, snapshot) = immutable_sample();
    let owner = snapshot.owner();
    let first = sample(&lifetime, 1);
    assert!(matches!(
        original.begin_sample(
            owner,
            &first,
            grid(&first),
            Some(&snapshot),
            Mode::Retained,
            &pool,
        ),
        Err(GpuError::Preparing)
    ));
    original.publish(
        original
            .begin_sample(
                owner,
                &first,
                grid(&first),
                Some(&snapshot),
                Mode::Live,
                &pool,
            )
            .unwrap()
            .finish(11, false),
    );
    let replay = replacement
        .begin_sample(
            owner,
            &first,
            grid(&first),
            Some(&snapshot),
            Mode::Retained,
            &pool,
        )
        .unwrap();
    assert!(replay.completed.is_none() && replay.baseline.is_none());
    assert!(matches!(
        replacement.begin_sample(
            owner,
            &first,
            grid(&first),
            Some(&snapshot),
            Mode::Capture,
            &pool,
        ),
        Err(GpuError::Readback(_))
    ));
}

#[test]
fn submitted_candidate_keeps_its_sample_after_the_activation_retires() {
    let cache = Cache::<u32>::default();
    let pool = pool(1 << 20);
    let lifetime = Arc::new(());
    let (mut frame, snapshot) = immutable_sample();
    let owner = snapshot.owner();
    let feedback = sample(&lifetime, 1);
    frame.retain_feedback();
    let pending = cache
        .begin_sample(
            owner,
            &feedback,
            grid(&feedback),
            Some(&snapshot),
            Mode::Live,
            &pool,
        )
        .unwrap()
        .finish(11, false);
    drop(lifetime);
    cache.validate(std::slice::from_ref(&pending)).unwrap();
    cache.publish(pending);
    assert!(snapshot.was_submitted());
    let exact = cache
        .begin_sample(
            owner,
            &feedback,
            grid(&feedback),
            Some(&snapshot),
            Mode::Capture,
            &pool,
        )
        .unwrap();
    assert_eq!(exact.completed.map(|(value, _)| value), Some(11));
    drop(frame);
    cache.prune();
    assert!(cache.entries.lock().unwrap().values.is_empty());
}

#[test]
fn queued_and_presented_frame_leases_cover_submit_before_host_acceptance() {
    let cache = Cache::<u32>::default();
    let pool = pool(1 << 20);
    let lifetime = Arc::new(());
    let owner = Label::new("").prepare().id();
    let (mut presented, old_snapshot) = immutable_sample();
    let (_new_frame, new_snapshot) = immutable_sample();
    presented.retain_feedback();
    presented.retain_feedback(); // Retrying preparation is idempotent.
    let queued = presented.clone();
    let old = sample(&lifetime, 1);
    cache.publish(
        cache
            .begin_sample(
                owner,
                &old,
                grid(&old),
                Some(&old_snapshot),
                Mode::Live,
                &pool,
            )
            .unwrap()
            .finish(11, false),
    );
    let next = sample(&lifetime, 2);
    cache.publish(
        cache
            .begin_sample(
                owner,
                &next,
                grid(&next),
                Some(&new_snapshot),
                Mode::Live,
                &pool,
            )
            .unwrap()
            .finish(22, false),
    );
    // A replacement has been submitted, but the host still selects the old frame.
    assert_eq!(
        cache
            .begin_sample(
                owner,
                &old,
                grid(&old),
                Some(&old_snapshot),
                Mode::Capture,
                &pool
            )
            .unwrap()
            .completed
            .map(|(pixels, _)| pixels),
        Some(11)
    );
    drop(presented);
    assert!(old_snapshot.is_retained()); // The native in-flight clone still owns it.
    cache.reset_live();
    assert_eq!(
        cache
            .begin_sample(
                owner,
                &old,
                grid(&old),
                Some(&old_snapshot),
                Mode::Capture,
                &pool
            )
            .unwrap()
            .completed
            .map(|(pixels, _)| pixels),
        Some(11)
    );
    drop(queued);
    cache.prune();
    assert!(!old_snapshot.is_retained());
    assert_eq!(pool.usage().bytes, 0);
}
