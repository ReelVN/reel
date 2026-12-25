#![cfg(feature = "test-support")]
#![allow(clippy::result_large_err)]

use reel_core::{
    budget::*, identity::*, io::*, request_ids::RequestIds, result::*, test_support::*,
    wake::WakeSignal,
};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

fn limits(requests: u32, bytes: u64) -> QueueLimits {
    QueueLimits {
        max_requests: requests,
        max_bytes: bytes,
    }
}
fn scope(epoch: u64) -> Scope {
    Scope::Session {
        session_id: SessionId(11),
        epoch: Epoch(epoch),
        owner_id: OwnerId(7),
    }
}
fn version(n: u8) -> ResourceVersion {
    ResourceVersion {
        key: AssetKey("image/window".into()),
        version: ContentVersion([n; 32]),
    }
}
fn wake() -> (WakeSignal, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let c = calls.clone();
    (
        WakeSignal::new(move || {
            c.fetch_add(1, Ordering::SeqCst);
        }),
        calls,
    )
}

struct Pools {
    input: BudgetPool,
    output: BudgetPool,
}
impl Pools {
    fn new() -> Self {
        Self {
            input: BudgetPool::new(1 << 20),
            output: BudgetPool::new(1 << 20),
        }
    }
    fn bytes(&self, bytes: &[u8]) -> OwnedBytes {
        OwnedBytes::new(bytes.to_vec(), &self.input, Domain::Archive).unwrap()
    }
    fn read(&self, resource: ResourceVersion, offset: u64, len: u32, scope: Scope) -> ReadRequest {
        ReadRequest {
            deadline: None,
            resource: resource.into(),
            offset,
            len,
            scope,
            priority: Priority::Visible,
            output: OwnedBytes::with_capacity(len as usize, &self.output, Domain::Archive).unwrap(),
        }
    }
    fn describe(&self, resource: ResourceVersion, scope: Scope) -> DescribeRequest {
        DescribeRequest {
            resource: resource.into(),
            scope,
            priority: Priority::Normal,
        }
    }
    fn empty(&self) {
        for pool in [&self.input, &self.output] {
            assert_eq!(pool.usage().bytes, 0);
        }
    }
}

#[test]
fn combined_peak_tracks_overlapping_allocations_and_rejects_atomically() {
    let pool = BudgetPool::with_limits(100, &[(Domain::Image, 70)]);
    let a = OwnedBytes::with_capacity(60, &pool, Domain::Image).unwrap();
    assert!(pool.try_reserve(Domain::Image, 11).is_err());
    assert!(pool.try_reserve(Domain::Media, 41).is_err());
    let b = OwnedBytes::with_capacity(40, &pool, Domain::Media).unwrap();
    std::thread::spawn(move || drop(a)).join().unwrap();
    assert_eq!(
        pool.usage(),
        BudgetUsage {
            bytes: 40,
            peak_bytes: 100
        }
    );
    drop(b);
    assert_eq!(pool.usage().bytes, 0);
}

#[test]
fn read_pending_cancel_is_unique_and_rejection_keeps_original_under_backpressure() {
    let p = Pools::new();
    let (signal, calls) = wake();
    let mut io = MemoryAssetIo::new(limits(1, 4096), signal.clone());
    let first = io.read(p.read(version(1), 0, 8, scope(1))).unwrap();
    let r = p.read(version(1), 0, 8, scope(2));
    let key_ptr = r.resource.key.0.as_ptr();
    let rejected = io.read(r).unwrap_err();
    assert_eq!(rejected.reason.code, RejectCode::Busy);
    assert_eq!(rejected.request.resource.key.0.as_ptr(), key_ptr);
    assert_eq!(rejected.request.scope, scope(2));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    io.cancel(first);
    io.cancel(first);
    assert!(!io.complete_next_read());
    assert_eq!(io.read_usage().completed, 1);
    assert_eq!(p.output.usage().bytes, 8); // only rejected request remains
    let rejected = io.read(rejected.request).unwrap_err();
    assert_eq!(rejected.reason.code, RejectCode::Busy);
    let mut events = Vec::with_capacity(2);
    io.poll(&mut events, 0);
    assert!(events.is_empty());
    io.poll(&mut events, 1);
    assert_eq!(events[0].id, first);
    assert_eq!(events[0].scope, scope(1));
    assert!(matches!(events[0].result, Terminal::Cancelled));
    assert_eq!(io.read_usage().requests, 0);
    let retry = io.read(rejected.request).unwrap();
    assert_eq!(retry.0, first.0 + 1); // rejected calls did not consume accepted IDs
    io.cancel(retry);
    io.poll(&mut events, 1);
    io.poll(&mut events, 8);
    assert_eq!(events.len(), 2);
    assert_eq!(calls.load(Ordering::SeqCst), 1); // coalesced, not one callback per event
    drop(events);
    drop(io);
    p.empty();
}

#[test]
fn fixed_versions_ranges_failures_and_stale_scope_keep_owned_output() {
    let p = Pools::new();
    let (signal, _) = wake();
    let mut io = MemoryAssetIo::new(limits(8, 16384), signal);
    io.insert_asset(
        version(1),
        MemoryAsset {
            bytes: p.bytes(b"old-image"),
            media_type: Some("image/fixture".into()),
        },
    )
    .unwrap();
    io.insert_asset(
        version(2),
        MemoryAsset {
            bytes: p.bytes(b"new-image"),
            media_type: None,
        },
    )
    .unwrap();
    let duplicate = io
        .insert_asset(
            version(1),
            MemoryAsset {
                bytes: p.bytes(b"overwrite"),
                media_type: None,
            },
        )
        .unwrap_err();
    drop(duplicate);
    let described = io.describe(p.describe(version(1), scope(1))).unwrap();
    io.complete_next_read();
    let old = io.read(p.read(version(1), 4, 99, scope(1))).unwrap();
    io.complete_next_read();
    let missing = io.read(p.read(version(3), 0, 4, scope(2))).unwrap();
    io.complete_next_read();
    io.read(p.read(version(2), u64::MAX, 0, scope(2))).unwrap();
    io.complete_next_read();
    let invalid = io
        .read(p.read(version(2), u64::MAX, 1, scope(2)))
        .unwrap_err();
    assert_eq!(invalid.reason.code, RejectCode::InvalidRequest);
    drop(invalid);
    let mut events = Vec::with_capacity(4);
    io.poll(&mut events, 2);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].id, described);
    let Terminal::Completed(IoPayload::Described(info)) = &events[0].result else {
        panic!("describe did not succeed")
    };
    assert_eq!(
        (info.length, info.version, info.range_read, info.seekable),
        (Some(9), Some(version(1).version), true, true)
    );
    assert_eq!(info.media_type.as_deref(), Some("image/fixture"));
    assert_eq!(events[1].id, old);
    let Terminal::Completed(IoPayload::Read(result)) = &events[1].result else {
        panic!("read did not succeed")
    };
    assert_eq!(result.bytes.as_slice(), b"image");
    assert!(result.eof);
    assert_eq!(result.version, version(1).version);
    // A load advanced epoch, so the runtime releases this event instead of delivering it.
    assert_ne!(events[1].scope, scope(2));
    assert_eq!(p.output.usage().bytes, 99); // output remains charged after delivery
    events.clear();
    assert_eq!(p.output.usage().bytes, 0); // missing/empty outputs own no data
    io.poll(&mut events, 8);
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].id, missing);
    assert!(
        matches!(&events[0].result, Terminal::Failed(e) if e.code == IoErrorCode::VersionUnavailable)
    );
    let Terminal::Completed(IoPayload::Read(empty)) = &events[1].result else {
        panic!("expected EOF")
    };
    assert!(empty.bytes.as_slice().is_empty() && empty.eof);
    drop(events);
    drop(io);
    p.empty();
}

#[test]
fn queue_byte_limits_apply_even_when_request_slots_remain() {
    let p = Pools::new();
    let (signal, _) = wake();
    let mut io = MemoryAssetIo::new(limits(8, 700), signal);
    let rejected = io.read(p.read(version(1), 0, 1024, scope(1))).unwrap_err();
    assert_eq!(rejected.reason.code, RejectCode::InvalidRequest);
    assert_eq!(io.read_usage().requests, 0);
    assert_eq!(p.output.usage().bytes, 1024);
    drop(rejected);
    p.empty();
}

#[test]
fn wake_clones_coalesce_and_acknowledge_before_drain_preserves_racing_wake() {
    let (signal, calls) = wake();
    let worker = signal.clone();
    std::thread::spawn(move || {
        for _ in 0..100 {
            worker.wake();
        }
    })
    .join()
    .unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(signal.acknowledge());
    let worker = signal.clone();
    std::thread::spawn(move || worker.wake()).join().unwrap();
    assert!(signal.is_pending());
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    assert!(signal.acknowledge());
    assert!(!signal.acknowledge());
}

#[test]
fn service_ids_survive_adapter_replacement_and_exhaust_without_accepting() {
    let p = Pools::new();
    let ids = RequestIds::<IoId>::starting_at(u64::MAX - 1);
    let (signal, _) = wake();
    let mut old = MemoryAssetIo::with_ids(limits(1, 4096), signal.clone(), ids.clone());
    let first = old.read(p.read(version(1), 0, 1, scope(1))).unwrap();
    let rejected = old.read(p.read(version(1), 0, 1, scope(1))).unwrap_err();
    assert_eq!(rejected.reason.code, RejectCode::Busy);
    let mut replacement = MemoryAssetIo::with_ids(limits(1, 4096), signal, ids);
    let last = replacement
        .read(p.read(version(1), 0, 1, scope(1)))
        .unwrap();
    assert_eq!((first.0, last.0), (u64::MAX - 1, u64::MAX));
    // Different adapter still uses the one service counter; it cannot wrap.
    let ptr = rejected.request.resource.key.0.as_ptr();
    let exhausted = replacement.read(rejected.request).unwrap_err();
    assert_eq!(exhausted.reason.code, RejectCode::ServiceFault);
    assert_eq!(exhausted.request.resource.key.0.as_ptr(), ptr);
    assert_eq!(replacement.read_usage().requests, 1);
    drop(exhausted);
    old.cancel(first);
    replacement.cancel(last);
    let mut events = Vec::with_capacity(2);
    old.poll(&mut events, 1);
    replacement.poll(&mut events, 1);
    assert_eq!((events[0].id, events[1].id), (first, last));
    assert!(
        events
            .iter()
            .all(|e| matches!(e.result, Terminal::Cancelled))
    );
    drop(events);
    drop(old);
    drop(replacement);
    p.empty();
}
