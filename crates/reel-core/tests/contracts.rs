#![cfg(feature = "test-support")]
#![allow(clippy::result_large_err)]

use reel_core::{
    budget::*,
    identity::*,
    io::*,
    request_ids::RequestIds,
    result::*,
    test_support::*,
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
    completion: BudgetPool,
}
impl Pools {
    fn new() -> Self {
        let pool = |c| BudgetPool::new(c, limits(64, 1 << 20));
        Self {
            input: pool(BudgetCategory::CpuInput),
            output: pool(BudgetCategory::CpuOutput),
            completion: pool(BudgetCategory::Completion),
        }
    }
    fn bytes(&self, bytes: &[u8]) -> OwnedBytes {
        let v = bytes.to_vec();
        let t = self.input.reserve(v.capacity() as u64).unwrap();
        OwnedBytes::new(v, t).unwrap()
    }
    fn read(&self, resource: ResourceVersion, offset: u64, len: u32, scope: Scope) -> ReadRequest {
        ReadRequest {
            deadline: None,
            resource: resource.into(),
            offset,
            len,
            scope,
            priority: Priority::Visible,
            output: self.output.reserve(len.into()).unwrap(),
            completion: self.completion.reserve(COMPLETION_BYTES).unwrap(),
        }
    }
    fn describe(&self, resource: ResourceVersion, scope: Scope) -> DescribeRequest {
        DescribeRequest {
            resource: resource.into(),
            scope,
            priority: Priority::Normal,
            completion: self.completion.reserve(COMPLETION_BYTES).unwrap(),
        }
    }
    fn empty(&self) {
        for pool in [&self.input, &self.output, &self.completion] {
            assert_eq!((pool.usage().tickets, pool.usage().bytes), (0, 0));
        }
    }
}

#[test]
fn moving_tickets_charge_capacity_and_return_once_across_a_thread() {
    let p = BudgetPool::new(BudgetCategory::CpuInput, limits(1, 128));
    let mut data = Vec::with_capacity(128);
    data.extend_from_slice(b"small logical length");
    let ptr = data.as_ptr();
    let rejected = OwnedBytes::new(data, p.reserve(16).unwrap()).unwrap_err();
    assert_eq!(rejected.request.0.as_ptr(), ptr);
    assert_eq!(p.usage().bytes, 16);
    drop(rejected.request.1);
    let b = OwnedBytes::new(rejected.request.0, p.reserve(128).unwrap()).unwrap();
    assert_eq!(p.reserve(1).unwrap_err().code, RejectCode::Busy);
    std::thread::spawn(move || {
        assert_eq!(b.as_slice(), b"small logical length");
        drop(b);
    })
    .join()
    .unwrap();
    assert_eq!(p.usage().bytes, 0);
    let mut t = p.reserve(32).unwrap();
    t.resize(128).unwrap();
    assert_eq!(t.resize(129).unwrap_err().code, RejectCode::Busy);
    assert_eq!(t.bytes(), 128);
    assert_eq!(p.usage().bytes, 128);
    t.resize(16).unwrap();
    assert_eq!(p.usage().bytes, 16);
    assert_eq!(p.usage().tickets, 1);
    assert_eq!(p.usage().peak_bytes, 128);
    drop(t);
    assert_eq!(p.usage().tickets, 0);

    let big = BudgetPool::new(BudgetCategory::Temporary, limits(2, u64::MAX));
    let t = big.reserve(u64::MAX).unwrap();
    assert_eq!(big.reserve(1).unwrap_err().code, RejectCode::Busy);
    drop(t);
    assert_eq!(big.usage().bytes, 0);
}

#[test]
fn grouped_capacity_rejections_and_resize_are_atomic() {
    let group = BudgetGroup::new(100);
    let input = group.pool(BudgetCategory::CpuInput, limits(2, 70));
    let gpu = group.pool(BudgetCategory::GpuResource, limits(1, 90));
    let mut a = input.reserve(60).unwrap();
    assert_eq!(input.available_bytes(), 10);
    assert_eq!(gpu.available_bytes(), 40);
    assert_eq!(gpu.reserve(50).unwrap_err().code, RejectCode::Busy);
    assert_eq!(gpu.usage(), BudgetUsage::default());
    assert_eq!(input.reserve(11).unwrap_err().code, RejectCode::Busy);
    let zero = input.clone().reserve(0).unwrap();
    assert_eq!(input.available_bytes(), 0);
    assert_eq!(input.reserve(0).unwrap_err().code, RejectCode::Busy);
    let mut b = gpu.reserve(40).unwrap();
    assert_eq!(a.category(), BudgetCategory::CpuInput);
    assert_eq!(b.category(), BudgetCategory::GpuResource);
    assert_eq!(
        group.clone().usage(),
        BudgetUsage {
            tickets: 3,
            bytes: 100,
            peak_bytes: 100
        }
    );
    let before = (input.usage(), gpu.usage(), group.usage());
    assert_eq!(a.resize(61).unwrap_err().code, RejectCode::Busy); // Group exhausted.
    assert_eq!(a.resize(71).unwrap_err().code, RejectCode::Busy); // Domain exhausted.
    assert_eq!(a.bytes(), 60);
    assert_eq!((input.usage(), gpu.usage(), group.usage()), before);
    b.resize(20).unwrap();
    assert_eq!(gpu.available_bytes(), 0);
    assert_eq!(group.usage().bytes, 80);
    a.resize(70).unwrap();
    assert_eq!(
        group.usage(),
        BudgetUsage {
            tickets: 3,
            bytes: 90,
            peak_bytes: 100
        }
    );
    assert_eq!(input.usage().peak_bytes, 70);
    assert_eq!(gpu.usage().peak_bytes, 40);
    drop((input, gpu)); // Tickets retain their domain and group accounts.
    drop((a, b, zero));
    assert_eq!(
        group.usage(),
        BudgetUsage {
            tickets: 0,
            bytes: 0,
            peak_bytes: 100
        }
    );
}

#[test]
fn grouped_peak_follows_overlap_and_shared_bytes_release_once() {
    let group = BudgetGroup::new(128);
    let input = group.pool(BudgetCategory::CpuInput, limits(2, 128));
    let output = group.pool(BudgetCategory::CpuOutput, limits(2, 128));
    drop(input.reserve(80).unwrap());
    drop(output.reserve(80).unwrap());
    assert_eq!(input.usage().peak_bytes + output.usage().peak_bytes, 160);
    assert_eq!(group.usage().peak_bytes, 80);
    let data = vec![9; 64];
    let address = data.as_ptr() as usize;
    let bytes = Arc::new(OwnedBytes::new(data, input.reserve(64).unwrap()).unwrap());
    let shared = bytes.clone();
    drop(bytes);
    let other = output.reserve(40).unwrap();
    assert_eq!(
        group.usage(),
        BudgetUsage {
            tickets: 2,
            bytes: 104,
            peak_bytes: 104
        }
    );
    let transferred = std::thread::spawn(move || {
        assert_eq!(shared.as_slice().as_ptr() as usize, address);
        let (data, ticket) = Arc::try_unwrap(shared).unwrap().into_parts();
        assert_eq!(data.as_ptr() as usize, address);
        OwnedBytes::new(data, ticket).unwrap()
    })
    .join()
    .unwrap();
    assert_eq!(group.usage().bytes, 104);
    assert_eq!(input.usage().tickets, 1);
    drop(transferred);
    assert_eq!(group.usage().bytes, 40);
    assert_eq!(input.usage().bytes, 0);
    drop(other);
    assert_eq!(
        group.usage(),
        BudgetUsage {
            tickets: 0,
            bytes: 0,
            peak_bytes: 104
        }
    );
}

#[test]
fn transfer_within_full_group_moves_one_allocation_and_rolls_back_rejection() {
    let group = BudgetGroup::new(64);
    let input = group.pool(BudgetCategory::CpuInput, limits(2, 64));
    let blocked = group.pool(BudgetCategory::CpuOutput, limits(1, 63));
    let output = group.pool(BudgetCategory::CpuOutput, limits(2, 64));
    let data = vec![7; 64];
    let address = data.as_ptr();
    let mut bytes = OwnedBytes::new(data, input.reserve(64).unwrap()).unwrap();
    let before = (input.usage(), blocked.usage(), group.usage());
    assert_eq!(
        bytes.transfer_to(&blocked).unwrap_err().code,
        RejectCode::Busy
    );
    assert_eq!((input.usage(), blocked.usage(), group.usage()), before);
    assert_eq!(bytes.as_slice().as_ptr(), address);
    bytes.transfer_to(&output).unwrap();
    assert_eq!(bytes.as_slice().as_ptr(), address);
    assert_eq!(bytes.ticket().category(), BudgetCategory::CpuOutput);
    assert_eq!(input.usage().bytes, 0);
    assert_eq!(output.usage().bytes, 64);
    assert_eq!(
        group.usage(),
        BudgetUsage {
            tickets: 1,
            bytes: 64,
            peak_bytes: 64
        }
    );
    let shared = Arc::new(bytes);
    let other = shared.clone();
    drop(shared);
    assert_eq!(group.usage().bytes, 64);
    drop(other);
    assert_eq!(group.usage().bytes, 0);
}

#[test]
fn opposing_transfers_are_atomic_and_use_a_consistent_lock_order() {
    let group = BudgetGroup::new(64);
    let left = group.pool(BudgetCategory::CpuInput, limits(2, 64));
    let right = group.pool(BudgetCategory::CpuOutput, limits(2, 64));
    let mut a = left.reserve(32).unwrap();
    let mut b = right.reserve(32).unwrap();
    let gate = Arc::new(std::sync::Barrier::new(2));
    let worker_gate = gate.clone();
    let worker_target = right.clone();
    let main_target = left.clone();
    let worker = std::thread::spawn(move || {
        worker_gate.wait();
        for _ in 0..1000 {
            a.transfer_to(&worker_target).unwrap();
            a.transfer_to(&left).unwrap();
        }
        a
    });
    gate.wait();
    for _ in 0..1000 {
        b.transfer_to(&main_target).unwrap();
        b.transfer_to(&right).unwrap();
    }
    let a = worker.join().unwrap();
    assert_eq!(
        group.usage(),
        BudgetUsage {
            tickets: 2,
            bytes: 64,
            peak_bytes: 64
        }
    );
    drop((a, b));
    assert_eq!(group.usage().bytes, 0);
}

#[test]
fn transfer_between_unrelated_groups_preserves_old_ticket_on_failure() {
    let a = BudgetGroup::new(40);
    let b = BudgetGroup::new(16);
    let source = a.pool(BudgetCategory::CpuInput, limits(1, 40));
    let target = b.pool(BudgetCategory::CpuOutput, limits(1, 40));
    let mut ticket = source.reserve(32).unwrap();
    assert_eq!(
        ticket.transfer_to(&target).unwrap_err().code,
        RejectCode::Busy
    );
    assert_eq!(a.usage().bytes, 32);
    assert_eq!(b.usage().bytes, 0);
    assert_eq!(ticket.category(), BudgetCategory::CpuInput);
    drop(ticket);
    assert_eq!(a.usage().bytes, 0);
}

#[test]
fn grouped_zero_byte_tickets_and_byte_overflow_preserve_accounting() {
    let group = BudgetGroup::new(u64::MAX);
    let a = group.pool(BudgetCategory::CpuInput, limits(1, u64::MAX));
    let b = group.pool(BudgetCategory::GpuResource, limits(1, u64::MAX));
    let mut large = a.reserve(u64::MAX).unwrap();
    assert_eq!(b.reserve(1).unwrap_err().code, RejectCode::Busy);
    let mut zero = b.reserve(0).unwrap();
    assert_eq!(group.usage().tickets, 2);
    assert_eq!(zero.resize(1).unwrap_err().code, RejectCode::Busy);
    assert_eq!(zero.bytes(), 0);
    large.resize(0).unwrap();
    zero.resize(u64::MAX).unwrap();
    drop((large, zero));
    assert_eq!(
        group.usage(),
        BudgetUsage {
            tickets: 0,
            bytes: 0,
            peak_bytes: u64::MAX
        }
    );
    let empty = BudgetGroup::new(0);
    let pool = empty.pool(BudgetCategory::Completion, limits(2, 1));
    let ticket = pool.reserve(0).unwrap();
    assert_eq!(pool.reserve(1).unwrap_err().code, RejectCode::Busy);
    assert_eq!(
        empty.usage(),
        BudgetUsage {
            tickets: 1,
            bytes: 0,
            peak_bytes: 0
        }
    );
    drop(ticket);
    assert_eq!(empty.usage(), BudgetUsage::default());
}

#[test]
fn grouped_domains_compete_atomically_across_threads() {
    let group = BudgetGroup::new(100);
    let enter = std::sync::Barrier::new(3);
    let reserved = std::sync::Barrier::new(3);
    let release = std::sync::Barrier::new(3);
    let (usage, successes) = std::thread::scope(|scope| {
        let workers: Vec<_> = [BudgetCategory::CpuOutput, BudgetCategory::GpuResource]
            .into_iter()
            .map(|category| {
                let pool = group.pool(category, limits(1, 100));
                let (enter, reserved, release) = (&enter, &reserved, &release);
                scope.spawn(move || {
                    enter.wait();
                    let result = pool.reserve(80);
                    reserved.wait();
                    release.wait();
                    result.is_ok()
                })
            })
            .collect();
        enter.wait();
        reserved.wait();
        let usage = group.usage();
        release.wait();
        (
            usage,
            workers
                .into_iter()
                .map(|worker| worker.join().unwrap())
                .filter(|success| *success)
                .count(),
        )
    });
    assert_eq!(successes, 1);
    assert_eq!(
        usage,
        BudgetUsage {
            tickets: 1,
            bytes: 80,
            peak_bytes: 80
        }
    );
    assert_eq!(
        group.usage(),
        BudgetUsage {
            tickets: 0,
            bytes: 0,
            peak_bytes: 80
        }
    );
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
