use super::*;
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
    Grid::new(
        sample,
        SurfaceEpoch(1),
        [100, 80],
        [100, 80],
        [0, 1],
        Affine::IDENTITY,
    )
}

#[test]
fn only_accepted_surfaces_replace_history() {
    let cache = Cache::default();
    let lifetime = Arc::new(());
    let owner = Label::new("").prepare().id();
    let prepare = |tick, surface| {
        let f = sample(&lifetime, tick);
        let raster = Grid {
            surface: SurfaceEpoch(surface),
            ..grid(&f)
        };
        cache
            .begin_sample(owner, &f, raster, None, Mode::Live)
            .unwrap()
    };
    let stale = prepare(1, 1).finish(9, false);
    cache.accept(SurfaceEpoch(1), vec![prepare(1, 1).finish(10, false)]);
    assert!(matches!(cache.validate(&[stale]), Err(GpuError::Preparing)));
    let next = prepare(2, 1);
    assert_eq!(next.baseline, Some(10));
    cache.accept(SurfaceEpoch(1), vec![next.finish(20, false)]);
    assert_eq!(prepare(2, 1).baseline, Some(10));
    let rejected = prepare(3, 2);
    assert_eq!(rejected.baseline, None);
    drop(rejected.finish(30, true));
    let original = prepare(8, 1);
    assert_eq!(original.baseline, Some(20));
    assert!(!original.capture_excluded);
    cache.accept(SurfaceEpoch(2), vec![]);
    assert_eq!(prepare(8, 1).baseline, None);
    assert!(matches!(
        cache.validate(&[original.finish(40, false)]),
        Err(GpuError::Preparing)
    ));
}

#[test]
fn accepted_sample_outlives_its_owner_until_the_last_capture() {
    let cache = Cache::default();
    let lifetime = Arc::new(());
    let (mut frame, old) = immutable_sample();
    frame.retain_feedback();
    let queued = frame.clone();
    let sample_at = |tick, snapshot: &Arc<_>, mode| {
        let f = sample(&lifetime, tick);
        cache.begin_sample(old.owner(), &f, grid(&f), Some(snapshot), mode)
    };
    let baseline = sample_at(1, &old, Mode::Live).unwrap();
    cache.accept(SurfaceEpoch(1), vec![baseline.finish(11, false)]);
    let (_, next) = immutable_sample();
    let new = sample_at(2, &next, Mode::Live).unwrap();
    cache.accept(SurfaceEpoch(1), vec![new.finish(22, false)]);
    // The first output and second baseline share one physical target.
    let bytes = || {
        cache
            .resident_bytes_unique(|v| *v as usize, |_, _| Ok(100))
            .unwrap()
    };
    assert_eq!(bytes(), 200);
    drop(frame);
    cache.accept(SurfaceEpoch(2), vec![]);
    let frozen = sample_at(1, &old, Mode::Capture).unwrap();
    assert_eq!(frozen.completed.map(|(value, _)| value), Some(11));
    drop(lifetime);
    assert_eq!(bytes(), 100);
    drop(queued);
    assert_eq!(bytes(), 0);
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
fn retained_replay_can_rebuild_missing_pixels_but_capture_requires_the_submitted_sample() {
    let cache = Cache::default();
    let lifetime = Arc::new(());
    let (_, snapshot) = immutable_sample();
    let first = sample(&lifetime, 1);
    let begin = |cache: &Cache<u32>, mode| {
        cache.begin_sample(
            snapshot.owner(),
            &first,
            grid(&first),
            Some(&snapshot),
            mode,
        )
    };
    assert!(matches!(
        begin(&cache, Mode::Retained),
        Err(GpuError::Preparing)
    ));
    cache.accept(
        SurfaceEpoch(1),
        vec![begin(&cache, Mode::Live).unwrap().finish(1, false)],
    );
    let replacement = Cache::default();
    assert!(
        begin(&replacement, Mode::Retained)
            .unwrap()
            .completed
            .is_none()
    );
    assert!(matches!(
        begin(&replacement, Mode::Capture),
        Err(GpuError::Readback(_))
    ));
}
