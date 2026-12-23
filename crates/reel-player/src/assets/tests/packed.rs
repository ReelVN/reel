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
            writer.add(key, &mut bytes).unwrap();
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
        &[("assets/panels.png", PNG), ("assets/sun.jpg", JPEG)],
    );
    let assets = Assets::packaged(
        AssetOptions {
            input_bytes,
            ..Default::default()
        },
        [path],
        ArchiveOverlay::None,
    )
    .unwrap();
    (assets, fixture)
}

const LIMITS: QueueLimits = QueueLimits {
    max_requests: 16,
    max_bytes: 64 << 10,
};

#[test]
fn indexed_tile_admission_matches_the_stored_blocks_and_header() {
    use reel_core::texture::{
        TextureDescriptor, TextureFormat, TextureLayout, TextureStorageLayout,
    };
    let descriptor = TextureDescriptor {
        storage_layout: TextureStorageLayout::Linear,
        mip_count: 1,
        format: TextureFormat::Bc1Rgb,
        source_encoding: ColorEncoding::Srgb,
        layout: TextureLayout::identity([128, 128]),
    };
    let size = descriptor.byte_len().unwrap();
    let mut data = TextureHeader::new(descriptor, size)
        .unwrap()
        .encode()
        .to_vec();
    data.resize(data.len() + size as usize, 0);
    let source = "assets/sky.reel-image.tiles/0/0-0.reel-texture";
    let fixture = Fixture::new();
    let path = fixture.pack("sky.rpk", ArchiveKind::Resources, &[(source, &data)]);
    let assets = Assets::packaged(AssetOptions::default(), [path], ArchiveOverlay::None).unwrap();
    let plan = assets.plan_tile(source, TileEncoding::ReelTexture, [128, 128]);
    assert_eq!(plan.resident_bytes, data.len() as u64);
    let id = assets.request_tile(source.into(), &plan).unwrap();
    let lease = load_until_done(&assets, id).unwrap();
    assert_eq!(lease.texture_descriptor(), Some(descriptor));
    assert_eq!(assets.output_pool().usage().bytes, plan.resident_bytes);
}

fn source(key: &str, version: Option<ContentVersion>) -> AssetSource {
    AssetSource {
        key: AssetKey(key.into()),
        version,
    }
}
struct Requests {
    completion: BudgetPool,
    output: BudgetPool,
    temporary: BudgetPool,
    metadata: BudgetPool,
}
impl Requests {
    fn new() -> Self {
        Self {
            completion: BudgetPool::new(BudgetCategory::Completion, LIMITS),
            output: BudgetPool::new(BudgetCategory::CpuInput, LIMITS),
            temporary: BudgetPool::new(
                BudgetCategory::Temporary,
                QueueLimits {
                    max_requests: 1,
                    max_bytes: reel_package::archive::SCRATCH_BYTES as u64,
                },
            ),
            metadata: BudgetPool::new(
                BudgetCategory::Metadata,
                QueueLimits {
                    max_requests: 64,
                    max_bytes: 32 << 20,
                },
            ),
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
            completion: self.completion.reserve(COMPLETION_BYTES).unwrap(),
            output: self.output.reserve(u64::from(len)).unwrap(),
        }
    }
    fn describe(&self, key: &str) -> DescribeRequest {
        DescribeRequest {
            resource: source(key, None),
            scope: Scope::Process,
            priority: Priority::Normal,
            completion: self.completion.reserve(COMPLETION_BYTES).unwrap(),
        }
    }
    fn settled(&self) {
        assert_eq!(self.completion.usage().bytes, 0);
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
fn bytes(event: &IoEvent) -> &[u8] {
    let Terminal::Completed(IoPayload::Read(read)) = &event.result else {
        panic!("{:?}", event.result)
    };
    read.bytes.as_slice()
}

fn wait_for_pool_release(pool: &BudgetPool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while pool.usage().bytes != 0 {
        assert!(
            Instant::now() < deadline,
            "closed IO worker retained its physical storage"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
#[cfg(any(unix, windows))]
fn apk_entries_seek_independently_on_shared_descriptors() {
    use crate::assets::io::android_file::File as GameFile;
    use reel_package::archive::{ArchiveIndex, ReadScratch};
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
        .read_range(
            &mut resources,
            7,
            &mut data[..3],
            &mut ReadScratch::new(),
            || false,
        )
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
fn malformed_paths_complete_with_a_storage_error() {
    let requests = Requests::new();
    let (send, receive) = mpsc::channel();
    let wake = WakeSignal::new(move || {
        let _ = send.send(());
    });
    let mut loose = DirectoryIo::selected(BTreeMap::new(), LIMITS, wake.clone());
    let mut packed = PackIo::open(
        [],
        ArchiveOverlay::None,
        &requests.temporary,
        &requests.metadata,
        LIMITS,
        wake.clone(),
    )
    .unwrap();
    for io in [&mut loose as &mut dyn AssetIo, &mut packed] {
        let path = "../image.png";
        let described = io.describe(requests.describe(path)).unwrap();
        let read = io
            .read(requests.read(path, 0, 16, None, Priority::Normal))
            .unwrap();
        for event in events(io, &wake, &receive, 2) {
            assert!(event.id == described || event.id == read);
            assert!(matches!(
                event.result,
                Terminal::Failed(error) if error.code == IoErrorCode::StorageFailure
                    && error.message.contains("invalid archive logical path")
            ));
        }
        requests.settled();
    }
}

#[test]
fn raw_archive_metadata_is_admitted_and_retained_until_the_io_worker_exits() {
    let fixture = Fixture::new();
    let path = fixture.pack("raw.rpk", ArchiveKind::Resources, &[("bytes", b"raw")]);
    let requests = Requests::new();
    assert_eq!(requests.metadata.usage().bytes, 0);
    let io = PackIo::open(
        [path],
        ArchiveOverlay::None,
        &requests.temporary,
        &requests.metadata,
        LIMITS,
        WakeSignal::new(|| {}),
    )
    .unwrap();
    let usage = requests.metadata.usage();
    assert!(usage.bytes > 0);
    assert_eq!(usage.tickets, 2, "one index and one mount collection");
    assert!(
        usage.peak_bytes > usage.bytes,
        "the parser releases its bounded input buffer"
    );
    assert_eq!(
        requests.temporary.usage().bytes,
        0,
        "raw mounts need no decoder workspace"
    );
    drop(io);
    wait_for_pool_release(&requests.metadata);
    assert_eq!(requests.metadata.usage().tickets, 0);
}

#[test]
fn rejected_metadata_and_later_invalid_mounts_release_every_prior_reservation() {
    use reel_package::archive::ArchiveIndex;
    let fixture = Fixture::new();
    let path = fixture.pack("valid.rpk", ArchiveKind::Resources, &[("bytes", b"raw")]);
    let index_bytes = ArchiveIndex::read(&mut File::open(&path).unwrap())
        .unwrap()
        .capacity_bytes();
    let requests = Requests::new();
    let insufficient = BudgetPool::new(
        BudgetCategory::Metadata,
        QueueLimits {
            max_requests: 8,
            max_bytes: index_bytes - 1,
        },
    );
    assert!(
        PackIo::open(
            [path.clone()],
            ArchiveOverlay::None,
            &requests.temporary,
            &insufficient,
            LIMITS,
            WakeSignal::new(|| {})
        )
        .is_err()
    );
    assert_eq!(insufficient.usage().bytes, 0);
    assert_eq!(insufficient.usage().tickets, 0);
    let invalid = fixture.0.path().join("invalid.rpk");
    std::fs::write(&invalid, b"not an archive").unwrap();
    assert!(
        PackIo::open(
            [path, invalid],
            ArchiveOverlay::None,
            &requests.temporary,
            &requests.metadata,
            LIMITS,
            WakeSignal::new(|| {})
        )
        .is_err()
    );
    assert_eq!(requests.metadata.usage().bytes, 0);
    assert_eq!(requests.metadata.usage().tickets, 0);
    assert_eq!(requests.temporary.usage().bytes, 0);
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
            ("locale/chapter.ftl", b"chapter = translation"),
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
            [base.clone(), patch.clone()],
            overlay.map_or(ArchiveOverlay::None, |root| {
                ArchiveOverlay::Loose(ResourceTarget::default().directory(root.to_owned()))
            }),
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
        io.read(requests.read("asset", 2, 3, Some(version), Priority::Normal))
            .unwrap();
        io.read(requests.read("base-only", 0, 100, None, Priority::Normal))
            .unwrap();
        io.read(requests.read("locale/chapter.ftl", 0, 100, None, Priority::Normal))
            .unwrap();
        let reads = events(&mut io, &wake, &receiver, 3);
        assert_eq!(bytes(&reads[0]), &expected[2..5]);
        assert_eq!(bytes(&reads[1]), b"base");
        assert_eq!(bytes(&reads[2]), b"chapter = translation");
        drop(reads);
        // A pinned version never selects an older pack or bypasses an overriding loose file.
        io.read(requests.read("asset", 0, 1, Some(original), Priority::Normal))
            .unwrap();
        io.read(requests.read("../asset", 0, 1, None, Priority::Normal))
            .unwrap();
        io.read(requests.read(
            "asset",
            expected.len() as u64 + 1,
            1,
            None,
            Priority::Normal,
        ))
        .unwrap();
        io.read(requests.read(
            "asset",
            expected.len() as u64,
            1,
            Some(version),
            Priority::Normal,
        ))
        .unwrap();
        let failures = events(&mut io, &wake, &receiver, 4);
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
        [path],
        ArchiveOverlay::None,
        &requests.temporary,
        &requests.metadata,
        QueueLimits {
            max_requests: 5, // Three ordinary owners plus two reserved media slots.
            ..LIMITS
        },
        wake.clone(),
    )
    .unwrap();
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
        "completed consumers own all four read tickets"
    );
    drop(completed);
    requests.settled();
}

#[test]
fn media_preempts_large_packed_reads_between_quanta_without_reallocating_output() {
    let fixture = Fixture::new();
    let payload: Vec<u8> = (0..3 * reel_package::archive::BLOCK_BYTES + 17)
        .map(|i| (i / 51) as u8)
        .collect();
    let path = fixture.pack(
        "fair.rpk",
        ArchiveKind::Resources,
        &[("large", &payload), ("media", b"music")],
    );
    verify_preemption(path, "large", "media");
}

fn verify_preemption(path: PathBuf, large_key: &str, media_key: &str) {
    let index = reel_package::archive::ArchiveIndex::read(&mut File::open(&path).unwrap()).unwrap();
    let large_entry = index.get(large_key).unwrap();
    let media_entry = index.get(media_key).unwrap();
    let large_length = usize::try_from(large_entry.length).unwrap();
    let media_length = media_entry.length.min(64 << 10) as usize;
    let mut expected_media = vec![0; media_length];
    media_entry
        .read_range(
            &mut File::open(&path).unwrap(),
            0,
            &mut expected_media,
            &mut reel_package::archive::ReadScratch::new(),
            || false,
        )
        .unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let (resume_tx, resume_rx) = mpsc::channel();
    let gate = Mutex::new(resume_rx);
    let observations = Arc::new(Mutex::new(Vec::new()));
    let seen = observations.clone();
    let first = AtomicBool::new(true);
    let (sender, receiver) = mpsc::channel();
    let wake = WakeSignal::new(move || {
        let _ = sender.send(());
    });
    let limits = QueueLimits {
        max_requests: 4,
        max_bytes: 24 << 20,
    };
    let output = BudgetPool::new(BudgetCategory::CpuInput, limits);
    let completion = BudgetPool::new(BudgetCategory::Completion, limits);
    let temporary = BudgetPool::new(BudgetCategory::Temporary, limits);
    let metadata = BudgetPool::new(BudgetCategory::Metadata, limits);
    let mut io = PackIo::observed(
        [path],
        &temporary,
        &metadata,
        limits,
        wake.clone(),
        Arc::new(move |id, length, pointer, seeks| {
            seen.lock().unwrap().push((id, length, pointer, seeks));
            if first.swap(false, Ordering::AcqRel) {
                started_tx.send(()).unwrap();
                gate.lock()
                    .unwrap()
                    .recv_timeout(Duration::from_secs(3))
                    .unwrap();
            }
        }),
    )
    .unwrap();
    let read = |key: &str, length: usize, priority| ReadRequest {
        deadline: None,
        resource: source(key, None),
        offset: 0,
        len: length as u32,
        priority,
        scope: Scope::Process,
        output: output.reserve(length as u64).unwrap(),
        completion: completion.reserve(COMPLETION_BYTES).unwrap(),
    };
    let large = io
        .read(read(large_key, large_length, Priority::Visible))
        .unwrap();
    started_rx.recv_timeout(Duration::from_secs(3)).unwrap();
    let indexed_media = io.indexed_info(&source(media_key, None));
    // Fill all ordinary slots while the first large quantum owns its one buffer.
    let other = io
        .read(read(media_key, media_length, Priority::Normal))
        .unwrap();
    let rejected = io
        .read(read(media_key, media_length, Priority::Visible))
        .unwrap_err();
    assert_eq!(rejected.reason.code, RejectCode::Busy);
    drop(rejected);
    let media = io
        .read(read(media_key, media_length, Priority::Realtime))
        .unwrap();
    resume_tx.send(()).unwrap();
    let indexed_media = indexed_media.expect("archive metadata available during a read");
    assert_eq!(indexed_media.length, Some(media_entry.length));
    assert_eq!(
        indexed_media.version,
        Some(ContentVersion(media_entry.version))
    );
    let result = events(&mut io, &wake, &receiver, 3);
    assert_eq!(
        result.iter().map(|event| event.id).collect::<Vec<_>>(),
        [media, large, other]
    );
    assert_eq!(bytes(&result[0]), expected_media);
    assert_eq!(
        blake3::hash(bytes(&result[1])).as_bytes(),
        &large_entry.version
    );
    let observations = observations.lock().unwrap();
    let media_at = observations
        .iter()
        .position(|(id, ..)| *id == media)
        .unwrap();
    let second_large = observations
        .iter()
        .position(|(id, length, ..)| *id == large && *length > 65536)
        .unwrap();
    assert!(media_at < second_large);
    let large_steps: Vec<_> = observations
        .iter()
        .filter(|(id, ..)| *id == large)
        .collect();
    assert_eq!(
        large_steps.iter().map(|(_, n, ..)| *n).collect::<Vec<_>>(),
        (1..=large_length.div_ceil(65536))
            .map(|step| (step * 65536).min(large_length))
            .collect::<Vec<_>>()
    );
    assert!(
        large_steps
            .iter()
            .all(|(_, _, pointer, _)| *pointer == large_steps[0].2)
    );
    assert_eq!(
        large_steps.last().unwrap().3 - large_steps[1].3,
        0,
        "after returning from media, contiguous image quanta issue no extra native seeks"
    );
    drop(result);
    assert_eq!(output.usage().bytes, 0);
    assert_eq!(completion.usage().bytes, 0);
    eprintln!(
        "packed read {large_key}: media finishes between large blocks1/2; ordinary full preserves reserved admission; {} quanta share one output allocation; input peak={} cursor={} scratch={} native_seeks first={},resumed={},last={}",
        large_steps.len(),
        output.usage().peak_bytes,
        size_of::<reel_package::archive::ReadCursor>(),
        reel_package::archive::SCRATCH_BYTES,
        large_steps[0].3,
        large_steps[1].3,
        large_steps.last().unwrap().3
    );
    drop(io);
    wait_for_pool_release(&temporary);
}

#[test]
fn compressed_ranges_share_one_workspace_and_release_it_with_the_worker() {
    use reel_package::archive::{BLOCK_BYTES, SCRATCH_BYTES};
    let fixture = Fixture::new();
    let content: Vec<u8> = (0..3 * BLOCK_BYTES).map(|n| (n / 47) as u8).collect();
    let path = fixture.pack("assets.rpk", ArchiveKind::Resources, &[("data", &content)]);
    let requests = Requests::new();
    let (sender, receiver) = mpsc::channel();
    let wake = WakeSignal::new(move || {
        let _ = sender.send(());
    });
    let insufficient = BudgetPool::new(
        BudgetCategory::Temporary,
        QueueLimits {
            max_requests: 1,
            max_bytes: SCRATCH_BYTES as u64 - 1,
        },
    );
    assert!(
        PackIo::open(
            [path.clone()],
            ArchiveOverlay::None,
            &insufficient,
            &requests.metadata,
            LIMITS,
            wake.clone()
        )
        .is_err()
    );
    assert_eq!(insufficient.usage().bytes, 0);
    let mut io = PackIo::open(
        [path],
        ArchiveOverlay::None,
        &requests.temporary,
        &requests.metadata,
        LIMITS,
        wake.clone(),
    )
    .unwrap();
    assert_eq!(requests.temporary.usage().bytes, SCRATCH_BYTES as u64);
    let version = ContentVersion(*blake3::hash(&content).as_bytes());
    for offset in [BLOCK_BYTES - 31, 2 * BLOCK_BYTES + 7, 17] {
        io.read(requests.read("data", offset as u64, 1024, Some(version), Priority::Normal))
            .unwrap();
        let read = events(&mut io, &wake, &receiver, 1);
        assert_eq!(bytes(&read[0]), &content[offset..offset + 1024]);
    }
    requests.settled();
    assert_eq!(requests.temporary.usage().peak_bytes, SCRATCH_BYTES as u64);
    drop(io);
    wait_for_pool_release(&requests.temporary);
}

#[test]
fn compressed_image_decoding_stays_within_the_shared_temporary_allowance() {
    use image::ImageEncoder;
    use reel_package::archive::SCRATCH_BYTES;
    let fixture = Fixture::new();
    let pixels = vec![128; 19 * 5 * 4];
    let mut encoded = Vec::new();
    image::codecs::png::PngEncoder::new(&mut encoded)
        .write_image(&pixels, 19, 5, image::ExtendedColorType::Rgba8)
        .unwrap();
    let mut comment = b"tEXtComment\0".to_vec();
    comment.resize(16 << 10, b'x');
    let mut crc = flate2::Crc::new();
    crc.update(&comment);
    let mut chunk = ((comment.len() - 4) as u32).to_be_bytes().to_vec();
    chunk.extend(comment);
    chunk.extend(crc.sum().to_be_bytes());
    encoded.splice(33..33, chunk);
    let path = fixture.pack(
        "assets.rpk",
        ArchiveKind::Resources,
        &[("image.png", &encoded)],
    );
    for (decoder_bytes, succeeds) in [(64 << 10, true), (1024, false)] {
        let limit = SCRATCH_BYTES as u64 + decoder_bytes;
        let assets = Assets::packaged(
            AssetOptions {
                decode_bytes: limit,
                ..Default::default()
            },
            [path.clone()],
            ArchiveOverlay::None,
        )
        .unwrap();
        let pool = assets.temporary_pool();
        let id = assets.request("image.png", AssetKind::Image).unwrap();
        let result = load_until_done(&assets, id);
        if succeeds {
            let lease = result.unwrap();
            let image = crate::test_image::data(&lease);
            assert_eq!(image.data.as_ref(), pixels);
        } else {
            assert!(
                result.is_err(),
                "archive and decoder must share the configured allowance"
            );
        }
        assets.cancel(id);
        assert!(pool.usage().peak_bytes <= limit);
        assert_eq!(pool.usage().bytes, SCRATCH_BYTES as u64);
        drop(assets);
        wait_for_pool_release(&pool);
    }
}
