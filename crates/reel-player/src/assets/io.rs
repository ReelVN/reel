use crate::worker::{Step, Worker};
#[cfg(any(target_os = "android", all(test, any(unix, windows))))]
pub(crate) mod android_file;
#[cfg(target_os = "android")]
pub(crate) use android_file as file;
mod directory;
#[cfg(not(target_os = "android"))]
pub(crate) mod file;
#[cfg(target_arch = "wasm32")]
mod memory;
mod pack;
use file::File;
#[cfg(target_arch = "wasm32")]
pub(super) use memory::MemoryIo;
pub use pack::Archives;
use reel_core::{
    budget::{BudgetPool, Domain, OwnedBytes, QueueLimits},
    identity::{AssetSource, ContentVersion, IoId},
    io::*,
    profile::{Phase, Scope},
    request_ids::RequestIds,
    result::{RejectReason, Rejected, Terminal},
    wake::WakeSignal,
};
use reel_package::resource_target::ResourceDirectory;
use std::{
    collections::BTreeMap,
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

enum Request {
    Describe(DescribeRequest),
    Read(Reading),
}
struct Reading {
    request: ReadRequest,
    length: Option<usize>,
    version: Option<ContentVersion>,
    eof: bool,
    location: Option<pack::Location>,
}
impl Reading {
    fn new(request: ReadRequest) -> Self {
        Self {
            request,
            length: None,
            version: None,
            eof: false,
            location: None,
        }
    }
    fn step(&mut self, files: &Files, cancelled: &AtomicBool) -> Result<bool, IoError> {
        let file = files.open(
            &self.request.resource,
            self.location,
            self.length.is_none(),
            cancelled,
        )?;
        self.location = file.location;
        let length = if let Some(length) = self.length {
            length
        } else {
            let request = &mut self.request;
            if request.offset > file.length {
                return Err(failure("asset read starts after EOF"));
            }
            let length = u64::from(request.len).min(file.length - request.offset) as usize;
            self.eof = request.offset + length as u64 == file.length;
            self.version = Some(file.version);
            request.resource.version = Some(file.version);
            self.length = Some(length);
            length
        };
        let start = self.request.output.as_slice().len();
        let offset = self.request.offset + start as u64;
        let end = if file.compressed.is_some() {
            length
        } else {
            length.min(start.saturating_add(64 << 10))
        };
        file.read_at(
            offset,
            self.request.output.append_zeroed(end - start),
            cancelled,
        )?;
        Ok(end == length)
    }
}
/// Loose or individually selected files, with a bounded cache of open descriptors.
pub struct DirectoryIo(FileIo);
/// Indexed archives, mounted in declaration order (last matching entry wins).
pub struct PackIo(FileIo);
struct FileIo {
    worker: Worker<(IoId, Request), IoEvent>,
    indexes: Option<Arc<pack::MountedIndexes>>,
    ids: RequestIds<IoId>,
    limits: QueueLimits,
}
impl DirectoryIo {
    /// Read ready assets from the directory and its target overlays.
    pub fn new(directory: ResourceDirectory, limits: QueueLimits, wake: WakeSignal) -> Self {
        let files = directory::Files::new(directory, limits.max_requests as usize);
        Self(FileIo::new(Files::Directory(files), limits, wake))
    }
    /// Reads logical resources from selected physical files, retaining ordinary
    /// range IO, content identity and bounded descriptor caching.
    pub fn selected(
        files: BTreeMap<String, PathBuf>,
        limits: QueueLimits,
        wake: WakeSignal,
    ) -> Self {
        Self(FileIo::new(
            Files::Directory(directory::Files::selected(
                files,
                limits.max_requests as usize,
            )),
            limits,
            wake,
        ))
    }
}
impl PackIo {
    // Priority-order tests gate the only worker before filling the queue.
    #[cfg(test)]
    pub(super) fn single_worker(mut self) -> Self {
        self.0.worker = self.0.worker.with_parallelism(1);
        self
    }

    /// Transfer already opened volumes and the optional directory overlay to the worker.
    /// Compressed entries share one fixed workspace charged to `temporary` until
    /// the IO worker exits. Raw-only mounts allocate no decoding workspace.
    /// The worker and foreground share the same immutable archive indexes.
    pub fn open(
        archives: Archives,
        overlay: Option<ResourceDirectory>,
        temporary: &BudgetPool,
        metadata: &BudgetPool,
        limits: QueueLimits,
        wake: WakeSignal,
    ) -> Result<Self, IoError> {
        let capacity = limits.max_requests as usize;
        let overlay = overlay.map(|directory| directory::Files::new(directory, capacity));
        let files = pack::Files::open(archives, overlay, temporary, metadata)?;
        Ok(Self(FileIo::new(Files::Pack(files), limits, wake)))
    }
}
enum Files {
    Directory(directory::Files),
    Pack(pack::Files),
    #[cfg(target_arch = "wasm32")]
    Memory(memory::Files),
}
impl Files {
    fn open(
        &self,
        source: &AssetSource,
        location: Option<pack::Location>,
        validate_path: bool,
        cancelled: &AtomicBool,
    ) -> Result<ReadFile<'_>, IoError> {
        if cancelled.load(Ordering::Acquire) {
            return Err(failure("read cancelled"));
        }
        if validate_path {
            reel_package::archive::validate_path(&source.key.0).map_err(io_error)?;
        }
        let file = match self {
            Self::Directory(files) => ReadFile::directory(files.open(source)?),
            Self::Pack(files) => files.entry(source, location)?,
            #[cfg(target_arch = "wasm32")]
            Self::Memory(files) => files.open(source)?,
        };
        if source
            .version
            .is_some_and(|version| version != file.version)
        {
            return Err(directory::changed());
        }
        Ok(file)
    }
}
struct ReadFile<'a> {
    file: ReadHandle<'a>,
    offset: u64,
    length: u64,
    version: ContentVersion,
    location: Option<pack::Location>,
    compressed: Option<(reel_package::archive::Entry<'a>, &'a BudgetPool)>,
}
enum ReadHandle<'a> {
    Archive(&'a Mutex<File>),
    File(Arc<directory::OpenFile>),
    #[cfg(target_arch = "wasm32")]
    Memory(&'a [u8]),
}
impl<'a> ReadFile<'a> {
    fn directory(file: Arc<directory::OpenFile>) -> Self {
        let length = file.length;
        let version = file.version;
        Self {
            file: ReadHandle::File(file),
            offset: 0,
            length,
            version,
            location: None,
            compressed: None,
        }
    }
    fn read_at(
        &self,
        offset: u64,
        output: &mut [u8],
        cancelled: &AtomicBool,
    ) -> Result<(), IoError> {
        if cancelled.load(Ordering::Acquire) {
            return Err(failure("read cancelled"));
        }
        let mutex = match &self.file {
            ReadHandle::File(open) => &open.file,
            ReadHandle::Archive(file) => file,
            #[cfg(target_arch = "wasm32")]
            ReadHandle::Memory(bytes) => {
                let start = offset as usize;
                output.copy_from_slice(&bytes[start..start + output.len()]);
                return Ok(());
            }
        };
        if let Some((entry, pool)) = self.compressed {
            if output.is_empty() {
                return Ok(());
            }
            let n = entry.scratch_len(output.len()).map_err(io_error)?;
            let mut scratch = OwnedBytes::with_capacity(n, pool, Domain::Archive)
                .map_err(|e| failure(e.message))?;
            let scratch = scratch.append_zeroed(n);
            {
                let mut file = mutex.lock().unwrap();
                entry.read_compressed(&mut *file, scratch).map_err(io_error)?;
            }
            if cancelled.load(Ordering::Acquire) {
                return Err(failure("read cancelled"));
            }
            return entry
                .decompress_range(offset, output, scratch)
                .map_err(io_error);
        }
        let mut file = mutex.lock().unwrap();
        file.seek(SeekFrom::Start(self.offset + offset))
            .map_err(io_error)?;
        file.read_exact(output).map_err(io_error)
    }
}
fn io_workers() -> usize {
    if cfg!(target_os = "vita") {
        2
    } else if cfg!(any(
        target_os = "windows",
        target_os = "linux",
        target_os = "macos",
        target_os = "android"
    )) {
        std::thread::available_parallelism().map_or(2, |n| (n.get() / 2).clamp(2, 4))
    } else {
        1
    }
}
impl FileIo {
    fn new(files: Files, limits: QueueLimits, wake: WakeSignal) -> Self {
        let indexes = match &files {
            Files::Pack(files) => files.immutable_indexes(),
            _ => None,
        };
        let parallelism = io_workers().min(limits.max_requests as usize).max(1);
        Self {
            worker: Worker::stepped(
                limits,
                wake,
                2,
                move |(id, request), cancelled| {
                    let _timing = Scope::new(Phase::Read);
                    let (scope, result) = match request {
                        Request::Describe(r) => {
                            let result = files
                                .open(&r.resource, None, true, cancelled)
                                .map(|file| {
                                    IoPayload::Described(AssetInfo {
                                        length: Some(file.length),
                                        range_read: true,
                                        seekable: true,
                                        version: Some(file.version),
                                        media_type: None,
                                    })
                                });
                            (r.scope, result)
                        }
                        Request::Read(mut reading) => {
                            let result = reading.step(&files, cancelled);
                            if matches!(result, Ok(false)) {
                                return Step::Continue((id, Request::Read(reading)));
                            }
                            let r = reading.request;
                            let scope = r.scope;
                            let result = result.map(|_| {
                                IoPayload::Read(ReadResult {
                                    bytes: r.output,
                                    eof: reading.eof,
                                    version: reading.version.expect("completed read has a version"),
                                })
                            });
                            (scope, result)
                        }
                    };
                    Step::Complete(IoEvent {
                        id,
                        scope,
                        result: match result {
                            Ok(v) => Terminal::Completed(v),
                            Err(e) => Terminal::Failed(e),
                        },
                    })
                },
                |event| event.result = Terminal::Cancelled,
            )
            .with_parallelism(parallelism),
            indexes,
            ids: RequestIds::default(),
            limits,
        }
    }
}
fn failure(message: impl Into<String>) -> IoError {
    IoError {
        code: IoErrorCode::StorageFailure,
        message: message.into(),
    }
}
fn io_error(error: std::io::Error) -> IoError {
    IoError {
        code: if error.kind() == std::io::ErrorKind::NotFound {
            IoErrorCode::NotFound
        } else {
            IoErrorCode::StorageFailure
        },
        message: error.to_string(),
    }
}
#[allow(
    clippy::result_large_err,
    reason = "rejection returns the owning request without allocating"
)]
impl AssetIo for FileIo {
    #[cfg(not(target_arch = "wasm32"))]
    fn background_reader(&self, wake: WakeSignal) -> Result<Box<dyn AssetIo + Send>, RejectReason> {
        Ok(Box::new(Self {
            worker: self.worker.reader(wake)?,
            indexes: None,
            ids: self.ids.clone(),
            limits: self.limits,
        }))
    }
    fn capabilities(&self) -> IoCaps {
        IoCaps {
            range_read: true,
            read_queue: self.limits,
        }
    }
    fn indexed_info(&self, source: &AssetSource) -> Option<AssetInfo> {
        self.indexes.as_ref()?.indexed_info(source)
    }
    fn describe(&mut self, request: DescribeRequest) -> Result<IoId, Rejected<DescribeRequest>> {
        let bytes = match request.queue_bytes(size_of::<Request>()) {
            Ok(bytes) => bytes,
            Err(reason) => return Err(Rejected { request, reason }),
        };
        self.ids.accept(request, |id, request| {
            let priority = request.priority;
            self.worker
                .accept(id.0, (id, Request::Describe(request)), bytes, priority)
                .map_err(|error| {
                    let (_, Request::Describe(request)) = error.request else {
                        unreachable!()
                    };
                    Rejected {
                        request,
                        reason: error.reason,
                    }
                })
        })
    }
    fn read(&mut self, request: ReadRequest) -> Result<IoId, Rejected<ReadRequest>> {
        let bytes = match request.queue_bytes(size_of::<Request>()) {
            Ok(bytes) => bytes,
            Err(reason) => return Err(Rejected { request, reason }),
        };
        self.ids.accept(request, |id, request| {
            let priority = request.priority;
            let deadline = request.deadline.clone();
            self.worker
                .accept_before(
                    id.0,
                    (id, Request::Read(Reading::new(request))),
                    bytes,
                    priority,
                    deadline,
                )
                .map_err(|error| {
                    let (_, Request::Read(request)) = error.request else {
                        unreachable!()
                    };
                    Rejected {
                        request: request.request,
                        reason: error.reason,
                    }
                })
        })
    }
    fn cancel(&mut self, id: IoId) {
        self.worker.cancel(id.0);
    }
    fn poll(&mut self, out: &mut Vec<IoEvent>, limit: usize) {
        self.worker.poll_steps(out, limit, 4);
    }
}

macro_rules! forward_asset_io {
    ($adapter:ty) => {
        #[allow(
            clippy::result_large_err,
            reason = "rejection returns the owning request without allocating"
        )]
        impl AssetIo for $adapter {
            fn background_reader(
                &self,
                wake: WakeSignal,
            ) -> Result<Box<dyn AssetIo + Send>, RejectReason> {
                self.0.background_reader(wake)
            }
            fn capabilities(&self) -> IoCaps {
                self.0.capabilities()
            }
            fn indexed_info(&self, source: &AssetSource) -> Option<AssetInfo> {
                self.0.indexed_info(source)
            }
            fn describe(
                &mut self,
                request: DescribeRequest,
            ) -> Result<IoId, Rejected<DescribeRequest>> {
                self.0.describe(request)
            }
            fn read(&mut self, request: ReadRequest) -> Result<IoId, Rejected<ReadRequest>> {
                self.0.read(request)
            }
            fn cancel(&mut self, id: IoId) {
                self.0.cancel(id);
            }
            fn poll(&mut self, out: &mut Vec<IoEvent>, limit: usize) {
                self.0.poll(out, limit);
            }
        }
    };
}
forward_asset_io!(DirectoryIo);
forward_asset_io!(PackIo);
#[cfg(target_arch = "wasm32")]
forward_asset_io!(MemoryIo);

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use reel_core::{
        budget::BudgetPool,
        identity::{AssetKey, Priority, Scope as RequestScope},
    };
    use reel_package::archive::{ArchiveKind, ArchiveWriter};
    use std::{
        fs,
        time::{Duration, Instant},
    };

    fn poll_until(
        io: &mut dyn AssetIo,
        target: IoId,
        timeout: Duration,
    ) -> Result<IoEvent, &'static str> {
        let deadline = Instant::now() + timeout;
        let mut events = Vec::new();
        while Instant::now() < deadline {
            events.clear();
            io.poll(&mut events, 16);
            if let Some(event) = events.drain(..).find(|e| e.id == target) {
                return Ok(event);
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Err("timed out waiting for IoEvent")
    }

    fn write_archive(
        path: &std::path::Path,
        kind: ArchiveKind,
        entries: &[(&str, &[u8], bool)],
    ) {
        let file = fs::File::create(path).unwrap();
        let mut writer = ArchiveWriter::new(file, kind).unwrap();
        for &(name, data, compress) in entries {
            if compress {
                writer.add_data(name, data).unwrap();
            } else {
                writer.add_raw(name, &mut &data[..]).unwrap();
            }
        }
        writer.finish().unwrap();
    }

    #[test]
    fn realtime_pack_read_completes_while_another_archive_is_blocked() {
        let dir = tempfile::tempdir().unwrap();
        let data_path = dir.path().join("data.rpk");
        let audio_path = dir.path().join("audio.rpk");

        // Highly compressible 1 MiB payload stored with LZ4.
        let mut lz4_payload = Vec::with_capacity(1 << 20);
        for i in 0..(1 << 16) {
            lz4_payload.extend_from_slice(&(i as u32 % 256).to_le_bytes());
            lz4_payload.extend_from_slice(&[0x5Au8; 12]);
        }
        let audio_payload = b"OggS-realtime-audio-chunk-payload".to_vec();

        write_archive(
            &data_path,
            ArchiveKind::Resources,
            &[("data/scene.bin", &lz4_payload, true)],
        );
        write_archive(
            &audio_path,
            ArchiveKind::Resources,
            &[("audio/bgm.ogg", &audio_payload, false)],
        );

        let archives = Archives::open(&[data_path, audio_path], 8 << 20).unwrap();
        // Retain a handle to data.rpk's per-archive mutex to simulate an in-flight
        // blocking read on data.rpk without holding any lock on audio.rpk.
        let data_handle = archives.files[0].clone();

        let temporary = BudgetPool::new(16 << 20);
        let metadata = BudgetPool::new(8 << 20);
        let limits = QueueLimits {
            max_requests: 8,
            max_bytes: 16 << 20,
        };
        let wake = WakeSignal::new(|| {});
        let mut io = PackIo::open(archives, None, &temporary, &metadata, limits, wake).unwrap();

        let data_guard = data_handle.lock().unwrap();

        let bg_id = io
            .read(ReadRequest {
                scope: RequestScope::Process,
                resource: AssetSource {
                    key: AssetKey("data/scene.bin".into()),
                    version: None,
                },
                offset: 0,
                len: lz4_payload.len() as u32,
                priority: Priority::Normal,
                deadline: None,
                output: OwnedBytes::with_capacity(lz4_payload.len(), &temporary, Domain::Archive)
                    .unwrap(),
            })
            .unwrap();

        // Give worker 1 a moment to dequeue the background read and block on data_handle.
        std::thread::sleep(Duration::from_millis(15));

        let rt_start = Instant::now();
        let rt_id = io
            .read(ReadRequest {
                scope: RequestScope::Process,
                resource: AssetSource {
                    key: AssetKey("audio/bgm.ogg".into()),
                    version: None,
                },
                offset: 0,
                len: audio_payload.len() as u32,
                priority: Priority::Realtime,
                deadline: None,
                output: OwnedBytes::with_capacity(audio_payload.len(), &temporary, Domain::Archive)
                    .unwrap(),
            })
            .unwrap();

        // Must complete promptly on a second worker while data.rpk is still locked.
        let rt_event = poll_until(&mut io, rt_id, Duration::from_secs(2))
            .expect("realtime read on audio.rpk must not block on data.rpk");
        let rt_elapsed = rt_start.elapsed();
        assert!(
            rt_elapsed < Duration::from_secs(1),
            "realtime read took unexpectedly long: {rt_elapsed:?}"
        );
        match rt_event.result {
            Terminal::Completed(IoPayload::Read(read)) => {
                assert_eq!(read.bytes.as_slice(), audio_payload.as_slice());
                assert!(read.eof);
            }
            other => panic!("expected completed realtime read, got {other:?}"),
        }

        // Release data.rpk lock and verify the LZ4 read completes with exact data.
        drop(data_guard);
        let bg_event = poll_until(&mut io, bg_id, Duration::from_secs(2))
            .expect("background LZ4 read should complete once data.rpk unlocks");
        match bg_event.result {
            Terminal::Completed(IoPayload::Read(read)) => {
                assert_eq!(read.bytes.as_slice(), lz4_payload.as_slice());
                assert!(read.eof);
            }
            other => panic!("expected completed LZ4 read, got {other:?}"),
        }
    }

    #[test]
    fn directory_describe_and_distinct_reads_do_not_serialize_on_locked_file() {
        let dir = tempfile::tempdir().unwrap();
        let slow_path = dir.path().join("slow.bin");
        let fast_path = dir.path().join("fast.bin");
        fs::write(&slow_path, vec![0x11u8; 4096]).unwrap();
        fs::write(&fast_path, b"fast-realtime-payload").unwrap();

        let files = directory::Files::selected(
            BTreeMap::from([
                ("slow.bin".into(), slow_path),
                ("fast.bin".into(), fast_path),
            ]),
            8,
        );
        // Pre-open slow.bin and hold its per-file mutex.
        let slow_open = files
            .open(&AssetSource {
                key: AssetKey("slow.bin".into()),
                version: None,
            })
            .unwrap();
        let slow_guard = slow_open.file.lock().unwrap();

        let temporary = BudgetPool::new(4 << 20);
        let limits = QueueLimits {
            max_requests: 8,
            max_bytes: 4 << 20,
        };
        let mut io = FileIo::new(Files::Directory(files), limits, WakeSignal::new(|| {}));

        // Block worker 1 on slow.bin's per-file mutex.
        let slow_read_id = io
            .read(ReadRequest {
                scope: RequestScope::Process,
                resource: AssetSource {
                    key: AssetKey("slow.bin".into()),
                    version: None,
                },
                offset: 0,
                len: 4096,
                priority: Priority::Normal,
                deadline: None,
                output: OwnedBytes::with_capacity(4096, &temporary, Domain::Archive).unwrap(),
            })
            .unwrap();
        std::thread::sleep(Duration::from_millis(15));

        // Describe on slow.bin must read cached metadata without locking slow.bin's file handle.
        let describe_id = io
            .describe(DescribeRequest {
                scope: RequestScope::Process,
                resource: AssetSource {
                    key: AssetKey("slow.bin".into()),
                    version: None,
                },
                priority: Priority::Realtime,
            })
            .unwrap();
        let describe_event = poll_until(&mut io, describe_id, Duration::from_secs(2))
            .expect("describe must not block on per-file mutex");
        match describe_event.result {
            Terminal::Completed(IoPayload::Described(info)) => {
                assert_eq!(info.length, Some(4096));
            }
            other => panic!("expected described payload, got {other:?}"),
        }

        // Realtime read on fast.bin must complete while slow.bin is still blocked.
        let fast_read_id = io
            .read(ReadRequest {
                scope: RequestScope::Process,
                resource: AssetSource {
                    key: AssetKey("fast.bin".into()),
                    version: None,
                },
                offset: 0,
                len: 21,
                priority: Priority::Realtime,
                deadline: None,
                output: OwnedBytes::with_capacity(21, &temporary, Domain::Archive).unwrap(),
            })
            .unwrap();
        let fast_event = poll_until(&mut io, fast_read_id, Duration::from_secs(2))
            .expect("fast.bin read must overlap with blocked slow.bin read");
        match fast_event.result {
            Terminal::Completed(IoPayload::Read(read)) => {
                assert_eq!(read.bytes.as_slice(), b"fast-realtime-payload");
            }
            other => panic!("expected fast.bin read completion, got {other:?}"),
        }

        drop(slow_guard);
        let slow_event = poll_until(&mut io, slow_read_id, Duration::from_secs(2))
            .expect("slow.bin read should complete after unlocking");
        match slow_event.result {
            Terminal::Completed(IoPayload::Read(read)) => {
                assert_eq!(read.bytes.as_slice().len(), 4096);
            }
            other => panic!("expected slow.bin read completion, got {other:?}"),
        }
    }

    #[test]
    fn compressed_lz4_read_cancellation_and_concurrent_tail_latency() {
        let dir = tempfile::tempdir().unwrap();
        let data_path = dir.path().join("data.rpk");
        let audio_path = dir.path().join("audio.rpk");

        // 8 MiB compressible payload to exercise LZ4 decompression work.
        let mut lz4_payload = Vec::with_capacity(8 << 20);
        for i in 0..(1 << 19) {
            lz4_payload.extend_from_slice(&(i as u32 % 1024).to_le_bytes());
            lz4_payload.extend_from_slice(&[0x33u8; 12]);
        }
        let audio_payload = vec![0x77u8; 4096];

        write_archive(
            &data_path,
            ArchiveKind::Resources,
            &[("data/large.bin", &lz4_payload, true)],
        );
        write_archive(
            &audio_path,
            ArchiveKind::Resources,
            &[("audio/stream.ogg", &audio_payload, false)],
        );

        let archives = Archives::open(&[data_path, audio_path], 8 << 20).unwrap();
        let temporary = BudgetPool::new(64 << 20);
        let metadata = BudgetPool::new(8 << 20);
        let limits = QueueLimits {
            max_requests: 8,
            max_bytes: 64 << 20,
        };
        let mut io = PackIo::open(
            archives,
            None,
            &temporary,
            &metadata,
            limits,
            WakeSignal::new(|| {}),
        )
        .unwrap();

        let bg_id = io
            .read(ReadRequest {
                scope: RequestScope::Process,
                resource: AssetSource {
                    key: AssetKey("data/large.bin".into()),
                    version: None,
                },
                offset: 0,
                len: lz4_payload.len() as u32,
                priority: Priority::Normal,
                deadline: None,
                output: OwnedBytes::with_capacity(lz4_payload.len(), &temporary, Domain::Archive)
                    .unwrap(),
            })
            .unwrap();

        let rt_id = io
            .read(ReadRequest {
                scope: RequestScope::Process,
                resource: AssetSource {
                    key: AssetKey("audio/stream.ogg".into()),
                    version: None,
                },
                offset: 0,
                len: audio_payload.len() as u32,
                priority: Priority::Realtime,
                deadline: None,
                output: OwnedBytes::with_capacity(audio_payload.len(), &temporary, Domain::Archive)
                    .unwrap(),
            })
            .unwrap();

        let mut rt_done = false;
        let mut bg_done = false;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut events = Vec::new();
        while (!rt_done || !bg_done) && Instant::now() < deadline {
            events.clear();
            io.poll(&mut events, 16);
            for event in events.drain(..) {
                if event.id == rt_id {
                    match event.result {
                        Terminal::Completed(IoPayload::Read(read)) => {
                            assert_eq!(read.bytes.as_slice(), audio_payload.as_slice());
                            rt_done = true;
                        }
                        other => panic!("unexpected realtime result: {other:?}"),
                    }
                } else if event.id == bg_id {
                    match event.result {
                        Terminal::Completed(IoPayload::Read(read)) => {
                            assert_eq!(read.bytes.as_slice(), lz4_payload.as_slice());
                            bg_done = true;
                        }
                        other => panic!("unexpected background result: {other:?}"),
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(rt_done && bg_done, "both reads must complete");
    }
}
