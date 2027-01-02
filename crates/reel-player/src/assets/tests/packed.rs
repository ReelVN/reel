use super::*;
use reel_core::{identity::Priority, io::IoErrorCode, result::RejectCode};
use reel_package::archive::{ArchiveKind, ArchiveWriter};
use std::{
    fs::File,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

pub(super) struct Fixture(tempfile::TempDir);
impl Fixture {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }
    fn pack(&self, name: &str, kind: ArchiveKind, entries: &[(&str, &[u8])]) -> PathBuf {
        let path = self.0.path().join(name);
        let mut writer = ArchiveWriter::new(File::create(&path).unwrap(), kind).unwrap();
        for &(key, mut bytes) in entries {
            writer.add_raw(key, &mut bytes).unwrap();
        }
        writer.finish().unwrap();
        path
    }
}
pub(super) fn packaged_assets(input_bytes: u64) -> (Assets, Fixture) {
    let fixture = Fixture::new();
    let path = fixture.pack(
        "assets.rpk",
        ArchiveKind::Resources,
        &[("assets/panels.png", &PANELS), ("assets/sun.jpg", &SUN)],
    );
    let assets = Assets::packaged(
        AssetOptions {
            input_bytes,
            ..Default::default()
        },
        Archives::open(&[path], 32 << 20).unwrap(),
        None,
    )
    .unwrap();
    (assets, fixture)
}

const LIMITS: QueueLimits = QueueLimits {
    max_requests: 16,
    max_bytes: 64 << 10,
};

fn source(key: &str, version: Option<ContentVersion>) -> AssetSource {
    AssetSource {
        key: AssetKey(key.into()),
        version,
    }
}
struct Requests {
    output: BudgetPool,
    temporary: BudgetPool,
    metadata: BudgetPool,
}
impl Requests {
    fn new() -> Self {
        Self {
            output: BudgetPool::new(LIMITS.max_bytes),
            temporary: BudgetPool::new(1 << 20),
            metadata: BudgetPool::new(32 << 20),
        }
    }
    fn read(
        &self,
        key: &str,
        offset: u64,
        len: u32,
        version: Option<ContentVersion>,
        priority: Priority,
    ) -> ReadRequest {
        ReadRequest {
            deadline: None,
            resource: source(key, version),
            offset,
            len,
            priority,
            scope: Scope::Process,
            output: reel_core::budget::OwnedBytes::with_capacity(
                len as usize,
                &self.output,
                reel_core::budget::Domain::Archive,
            )
            .unwrap(),
        }
    }
    fn describe(&self, key: &str) -> DescribeRequest {
        DescribeRequest {
            resource: source(key, None),
            scope: Scope::Process,
            priority: Priority::Normal,
        }
    }
    fn settled(&self) {
        assert_eq!(self.output.usage().bytes, 0);
    }
}
fn events(
    io: &mut dyn AssetIo,
    wake: &WakeSignal,
    receiver: &mpsc::Receiver<()>,
    count: usize,
) -> Vec<IoEvent> {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut out = Vec::new();
    while out.len() < count {
        wake.acknowledge();
        io.poll(&mut out, count);
        if out.len() < count {
            receiver
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .unwrap();
        }
    }
    out
}
// Concurrent reads can complete in any order. Match each result to the
// submitted request, keeping the priority test's raw event order intact.
fn read_batch<const N: usize>(
    io: &mut dyn AssetIo,
    wake: &WakeSignal,
    receiver: &mpsc::Receiver<()>,
    requests: [ReadRequest; N],
) -> [IoEvent; N] {
    let ids = requests.map(|request| io.read(request).unwrap());
    let mut replies = events(io, wake, receiver, N);
    ids.map(|id| {
        let index = replies
            .iter()
            .position(|event| event.id == id)
            .expect("missing read result");
        replies.swap_remove(index)
    })
}

fn bytes(event: &IoEvent) -> &[u8] {
    let Terminal::Completed(IoPayload::Read(read)) = &event.result else {
        panic!("{:?}", event.result)
    };
    read.bytes.as_slice()
}

#[test]
#[cfg(any(unix, windows))]
fn apk_entries_seek_independently_on_shared_descriptors() {
    use crate::assets::io::android_file::File as GameFile;
    use reel_package::archive::ArchiveIndex;
    use std::io::{Read, Seek, SeekFrom};

    let fixture = Fixture::new();
    let pack = fixture.pack(
        "resources.rpk",
        ArchiveKind::Resources,
        &[("map", b"0123456789")],
    );
    let mut document = GameFile::open(&pack).unwrap();
    let size = document.metadata().unwrap().len();
    let mut apk = b"before".to_vec();
    document.read_to_end(&mut apk).unwrap();
    apk.extend_from_slice(b"after");
    let path = fixture.0.path().join("game.apk");
    std::fs::write(&path, apk).unwrap();

    let fd = File::open(path).unwrap();
    let mut resources = GameFile::region(fd.try_clone().unwrap(), 6, size).unwrap();
    let mut neighbor = GameFile::region(fd, 0, 6).unwrap();
    let index = ArchiveIndex::read(&mut resources).unwrap();
    let mut data = [0; 12];
    assert_eq!(neighbor.read(&mut data).unwrap(), 6);
    assert_eq!(&data[..6], b"before");
    assert_eq!(neighbor.read(&mut data).unwrap(), 0);
    index
        .get("map")
        .unwrap()
        .read_range(&mut resources, 7, &mut data[..3], &mut [])
        .unwrap();
    assert_eq!(&data[..3], b"789");
    assert_eq!(neighbor.seek(SeekFrom::End(-2)).unwrap(), 4);
    assert_eq!(neighbor.seek(SeekFrom::Current(-1)).unwrap(), 3);
    assert!(neighbor.seek(SeekFrom::Current(-4)).is_err());
    assert!(neighbor.seek(SeekFrom::End(1)).is_err());
    assert!(neighbor.seek(SeekFrom::Start(u64::MAX)).is_err());
    assert_eq!(neighbor.read(&mut data).unwrap(), 3);
    assert_eq!(&data[..3], b"ore");
}

#[test]
fn pack_mount_order_explicit_overlay_and_range_versions_use_one_io_contract() {
    let fixture = Fixture::new();
    let base = fixture.pack(
        "base.rpk",
        ArchiveKind::Resources,
        &[("asset", b"original"), ("base-only", b"base")],
    );
    let patch = fixture.pack(
        "patch.rtp",
        ArchiveKind::Text,
        &[
            ("asset", b"patched"),
            ("locale/chapter.txt", b"chapter = translation"),
        ],
    );
    std::fs::write(fixture.0.path().join("asset"), b"loose-file").unwrap();
    for overlay in [None, Some(fixture.0.path())] {
        let (sender, receiver) = mpsc::channel();
        let wake = WakeSignal::new(move || {
            let _ = sender.send(());
        });
        let requests = Requests::new();
        let mut io = PackIo::open(
            Archives::open(&[base.clone(), patch.clone()], 32 << 20).unwrap(),
            overlay.map(|root| ResourceTarget::default().directory(root.to_owned())),
            &requests.temporary,
            &requests.metadata,
            LIMITS,
            wake.clone(),
        )
        .unwrap();
        let expected: &[u8] = if overlay.is_some() {
            b"loose-file"
        } else {
            b"patched"
        };
        let indexed = io.indexed_info(&source("asset", None));
        assert!(io.indexed_info(&source("missing", None)).is_none());
        let original = ContentVersion(*blake3::hash(b"original").as_bytes());
        assert!(io.indexed_info(&source("asset", Some(original))).is_none());
        io.describe(requests.describe("asset")).unwrap();
        let described = events(&mut io, &wake, &receiver, 1);
        let Terminal::Completed(IoPayload::Described(info)) = &described[0].result else {
            panic!()
        };
        let version = info.version.expect("selected fixed source has an identity");
        if overlay.is_none() {
            assert_eq!(version, ContentVersion(*blake3::hash(expected).as_bytes()));
            assert_eq!(indexed.as_ref(), Some(info));
        } else {
            assert!(indexed.is_none());
        }
        assert_eq!(info.length, Some(expected.len() as u64));
        assert!(info.range_read && info.seekable);
        drop(described);
        let reads = read_batch(
            &mut io,
            &wake,
            &receiver,
            [
                requests.read("asset", 2, 3, Some(version), Priority::Normal),
                requests.read("base-only", 0, 100, None, Priority::Normal),
                requests.read("locale/chapter.txt", 0, 100, None, Priority::Normal),
            ],
        );
        assert_eq!(bytes(&reads[0]), &expected[2..5]);
        assert_eq!(bytes(&reads[1]), b"base");
        assert_eq!(bytes(&reads[2]), b"chapter = translation");
        drop(reads);
        // A pinned version never selects an older pack or bypasses an overriding loose file.
        let failures = read_batch(
            &mut io,
            &wake,
            &receiver,
            [
                requests.read("asset", 0, 1, Some(original), Priority::Normal),
                requests.read("../asset", 0, 1, None, Priority::Normal),
                requests.read(
                    "asset",
                    expected.len() as u64 + 1,
                    1,
                    None,
                    Priority::Normal,
                ),
                requests.read(
                    "asset",
                    expected.len() as u64,
                    1,
                    Some(version),
                    Priority::Normal,
                ),
            ],
        );
        assert!(
            matches!(&failures[0].result, Terminal::Failed(e) if e.code == IoErrorCode::VersionUnavailable)
        );
        assert!(matches!(&failures[1].result, Terminal::Failed(_)));
        assert!(matches!(&failures[2].result, Terminal::Failed(_)));
        assert!(
            matches!(&failures[3].result, Terminal::Completed(IoPayload::Read(r)) if r.eof && r.bytes.as_slice().is_empty())
        );
        drop(failures);
        requests.settled();
        assert_eq!(
            requests.temporary.usage().bytes,
            0,
            "raw archives allocate no workspace"
        );
    }
}

#[test]
fn packed_reads_preserve_priority_cancel_queue_backpressure_and_budget_ownership() {
    let fixture = Fixture::new();
    let path = fixture.pack("assets.rpk", ArchiveKind::Resources, &[("asset", b"data")]);
    let (sender, receiver) = mpsc::channel();
    let (resume, gate) = mpsc::channel();
    let gate = Mutex::new(gate);
    let first = AtomicBool::new(true);
    let wake = WakeSignal::new(move || {
        let _ = sender.send(());
        // Gate the actual IO worker after its first completion, so all subsequent
        // priorities/cancellation are queued before it chooses the next request.
        if first.swap(false, Ordering::AcqRel) {
            gate.lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(10))
                .unwrap();
        }
    });
    let requests = Requests::new();
    let mut io = PackIo::open(
        Archives::open(&[path], 32 << 20).unwrap(),
        None,
        &requests.temporary,
        &requests.metadata,
        QueueLimits {
            max_requests: 5, // Three ordinary owners plus two reserved media slots.
            ..LIMITS
        },
        wake.clone(),
    )
    .unwrap()
    .single_worker();
    io.describe(requests.describe("asset")).unwrap();
    receiver.recv_timeout(Duration::from_secs(10)).unwrap();
    drop(events(&mut io, &wake, &receiver, 1));
    let first_normal = io
        .read(requests.read("asset", 0, 4, None, Priority::Normal))
        .unwrap();
    let normal = io
        .read(requests.read("asset", 0, 4, None, Priority::Normal))
        .unwrap();
    let visible = io
        .read(requests.read("asset", 0, 4, None, Priority::Visible))
        .unwrap();
    let rejected = io
        .read(requests.read("asset", 0, 4, None, Priority::Normal))
        .unwrap_err();
    assert_eq!(rejected.reason.code, RejectCode::Busy);
    drop(rejected);
    let media_a = io
        .read(requests.read("asset", 0, 4, None, Priority::Realtime))
        .unwrap();
    let media_b = io
        .read(requests.read("asset", 0, 4, None, Priority::Realtime))
        .unwrap();
    let rejected = io
        .read(requests.read("asset", 0, 4, None, Priority::Realtime))
        .unwrap_err();
    assert_eq!(rejected.reason.code, RejectCode::Busy);
    drop(rejected);
    io.cancel(normal);
    resume.send(()).unwrap();
    let completed = events(&mut io, &wake, &receiver, 5);
    assert_eq!(
        completed.iter().map(|e| e.id).collect::<Vec<_>>(),
        [media_a, media_b, visible, first_normal, normal]
    );
    assert_eq!(bytes(&completed[0]), b"data");
    assert_eq!(bytes(&completed[1]), b"data");
    assert_eq!(bytes(&completed[2]), b"data");
    assert_eq!(bytes(&completed[3]), b"data");
    assert!(matches!(completed[4].result, Terminal::Cancelled));
    assert_eq!(
        requests.output.usage().bytes,
        16,
        "completed reads retain all four output buffers"
    );
    drop(completed);
    requests.settled();
}

#[test]
fn compressed_ranges_charge_only_the_active_read() {
    let fixture = Fixture::new();
    let path = fixture.0.path().join("data.rpk");
    let content = b"abcdef".repeat(40_000);
    let mut writer =
        ArchiveWriter::new(File::create(&path).unwrap(), ArchiveKind::Resources).unwrap();
    let needed = writer
        .add_data("data", &content)
        .unwrap()
        .scratch_len(1024)
        .unwrap() as u64;
    drop(writer.finish().unwrap());
    let requests = Requests::new();
    let (sender, receiver) = mpsc::channel();
    let wake = WakeSignal::new(move || {
        let _ = sender.send(());
    });
    for limit in [needed - 1, needed] {
        let temporary = BudgetPool::new(limit);
        let mut io = PackIo::open(
            Archives::open(std::slice::from_ref(&path), 32 << 20).unwrap(),
            None,
            &temporary,
            &requests.metadata,
            LIMITS,
            wake.clone(),
        )
        .unwrap();
        assert_eq!(temporary.usage().bytes, 0);
        io.read(requests.read("data", 65_535, 1024, None, Priority::Normal))
            .unwrap();
        let result = events(&mut io, &wake, &receiver, 1);
        if limit == needed {
            assert_eq!(bytes(&result[0]), &content[65_535..65_535 + 1024]);
            assert_eq!(temporary.usage().peak_bytes, needed);
        } else {
            assert!(matches!(result[0].result, Terminal::Failed(_)));
        }
        assert_eq!(temporary.usage().bytes, 0);
    }
    requests.settled();
}
