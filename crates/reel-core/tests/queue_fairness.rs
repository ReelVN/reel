use reel_core::{
    budget::QueueLimits,
    identity::Priority::{Normal, Realtime, Visible},
    io::ReadDeadline,
    queue::{Queue, Step},
    result::RejectCode,
};
use std::time::{Duration, Instant};

#[test]
fn continuations_and_unclaimed_results_keep_capacity_until_delivery_or_close() {
    let mut queue = Queue::new(
        QueueLimits {
            max_requests: 4,
            max_bytes: 10,
        },
        1,
    );
    for id in 1..=3 {
        queue
            .accept(id, id, 2, Visible, None, std::convert::identity)
            .unwrap();
    }
    let (id, first) = queue.pop(None).unwrap();
    assert_eq!(id, 1);
    assert_eq!(
        queue
            .accept(4, 4, 1, Normal, None, std::convert::identity)
            .unwrap_err()
            .reason
            .code,
        RejectCode::Busy
    );
    queue
        .accept(4, 4, 4, Realtime, None, std::convert::identity)
        .unwrap();
    queue.settle(id, Some(Step::Continue(first)));
    let (urgent, _) = queue.pop(None).unwrap();
    assert_eq!(urgent, 4);
    queue.settle(urgent, Some(Step::Complete(4)));
    assert_eq!(queue.usage().bytes, 10);
    assert!(
        queue
            .accept(5, 5, 1, Realtime, None, std::convert::identity)
            .is_err()
    );
    let (second, _) = queue.pop(None).unwrap();
    assert_eq!(second, 2);
    queue.settle(second, Some(Step::Complete(2)));
    assert_eq!(queue.take_finished(|e| *e == 2), Some(2));
    assert_eq!(queue.take_finished(|_| true), Some(4));
    let (cancelled, _) = queue.pop(Some(1)).unwrap();
    queue.settle(cancelled, None);
    assert_eq!(queue.usage().bytes, 2);
    assert_eq!(queue.pop(None), Some((3, 3)));
}

#[test]
fn streaming_deadlines_refresh_after_pause_and_keep_equal_requests_fifo() {
    let now = Instant::now();
    let first = ReadDeadline::at(now);
    let next = ReadDeadline::at(now + Duration::from_secs(5));
    let mut queue = Queue::<_, ()>::new(
        QueueLimits {
            max_requests: 4,
            max_bytes: 4,
        },
        1,
    );
    for (id, due) in [
        (1, None),
        (2, Some(first.clone())),
        (3, Some(next.clone())),
        (4, Some(next)),
    ] {
        queue
            .accept(id, id, 1, Realtime, due, std::convert::identity)
            .unwrap();
    }
    first.pause(true);
    assert_eq!(queue.pop(None), Some((3, 3)));
    first.pause(false);
    first.buffered(Duration::ZERO);
    assert_eq!(queue.pop(None), Some((2, 2)));
    assert_eq!(queue.pop(None), Some((4, 4)));
    assert_eq!(queue.pop(None), Some((1, 1)));
}

#[test]
fn shared_deadline_tracks_buffer_time_rate_and_pause() {
    use reel_core::io::ReadDeadline;
    use std::time::{Duration, Instant};
    let hint = ReadDeadline::default();
    let reader = hint.clone();
    hint.rate(4.);
    let before = Instant::now();
    hint.buffered(Duration::from_secs(4));
    let after = Instant::now();
    assert!(hint.get().unwrap() >= before + Duration::from_secs(1));
    assert!(hint.get().unwrap() <= after + Duration::from_secs(1));
    hint.pause(true);
    reader.buffered(Duration::from_secs(1));
    assert!(reader.get().is_none());
    hint.pause(false);
    assert!(reader.get().unwrap() <= Instant::now());
}
