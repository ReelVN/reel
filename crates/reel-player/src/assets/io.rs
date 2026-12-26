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
#[cfg(not(target_os = "vita"))]
impl Request {
    fn source(&self) -> (&str, reel_core::identity::Scope) {
        match self {
            Self::Describe(r) => (&r.resource.key.0, r.scope),
            Self::Read(r) => (&r.request.resource.key.0, r.request.scope),
        }
    }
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
    fn step(&mut self, files: &mut Files, cancelled: &AtomicBool) -> Result<bool, IoError> {
        let mut file = files.open(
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
/// Source preview work published to the file service for one session.
#[cfg(not(target_os = "vita"))]
pub trait PrepareFile: Send + Sync {
    /// Check whether the path needs conversion. This lookup must never block.
    fn pending(&self, name: &str) -> bool;
    /// Prepare a missing file or borrow its published path. Only the primary
    /// worker can request a pending file. Unrelated names return None.
    fn resolve(
        &self,
        name: &str,
        cancelled: &AtomicBool,
    ) -> std::io::Result<Option<&std::path::Path>>;
}

/// A resource selection and the temporary products that live until its worker retires.
#[derive(Default)]
pub struct SelectedFiles {
    /// Logical names mapped to ready physical files.
    pub files: BTreeMap<String, PathBuf>,
    /// Optional authoring source. Only completed products become readable.
    #[cfg(not(target_os = "vita"))]
    pub prepare: Option<Arc<dyn PrepareFile>>,
    /// A source preview owns its temporary conversions. Packaged games have none.
    #[cfg(not(target_os = "vita"))]
    pub temporary: Option<tempfile::TempDir>,
}

impl SelectedFiles {
    /// Resolve one logical name, preparing it once before the first successful read.
    pub fn resolve(&mut self, name: &str) -> std::io::Result<Option<&std::path::Path>> {
        if let Some(path) = self.files.get(name) {
            return Ok(Some(path));
        }
        #[cfg(not(target_os = "vita"))]
        if let Some(prepare) = &self.prepare {
            return prepare.resolve(name, &AtomicBool::new(false));
        }
        Ok(None)
    }
}

impl std::fmt::Debug for SelectedFiles {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SelectedFiles")
            .field("files", &self.files)
            .finish_non_exhaustive()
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
    /// Prepared files take precedence over the target-specific directory and its base.
    pub fn new(
        directory: ResourceDirectory,
        prepared: SelectedFiles,
        limits: QueueLimits,
        wake: WakeSignal,
    ) -> Self {
        let files = directory::Files::new(directory, prepared, limits.max_requests as usize);
        Self(FileIo::new(Files::Directory(files), limits, wake))
    }
    /// Reads logical resources from selected physical files, retaining ordinary
    /// range IO, content identity and bounded descriptor caching.
    pub fn selected(files: SelectedFiles, limits: QueueLimits, wake: WakeSignal) -> Self {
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
/// File lookup that takes precedence over the mounted archive entries.
#[derive(Debug)]
pub enum ArchiveOverlay {
    /// Resolve every path from the archives.
    None,
    /// Search the selected directory and its target overlays first.
    Loose(ResourceDirectory),
    /// Search only these prepared files before the archives.
    Prepared(SelectedFiles),
}

impl PackIo {
    /// Transfer already opened volumes and the optional directory overlay to the worker.
    /// Compressed entries share one fixed workspace charged to `temporary` until
    /// the IO worker exits. Raw-only mounts allocate no decoding workspace.
    /// The worker and foreground share the same immutable archive indexes.
    pub fn open(
        archives: Archives,
        overlay: ArchiveOverlay,
        temporary: &BudgetPool,
        metadata: &BudgetPool,
        limits: QueueLimits,
        wake: WakeSignal,
    ) -> Result<Self, IoError> {
        let capacity = limits.max_requests as usize;
        let overlay = match overlay {
            ArchiveOverlay::None => None,
            ArchiveOverlay::Loose(directory) => Some(directory::Files::new(
                directory,
                SelectedFiles::default(),
                capacity,
            )),
            ArchiveOverlay::Prepared(files) => Some(directory::Files::selected(files, capacity)),
        };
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
        &mut self,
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
    Archive(std::sync::MutexGuard<'a, File>),
    File(&'a mut File),
    #[cfg(target_arch = "wasm32")]
    Memory(&'a [u8]),
}
impl<'a> ReadFile<'a> {
    fn directory(file: &'a mut directory::OpenFile) -> Self {
        Self {
            file: ReadHandle::File(&mut file.file),
            offset: 0,
            length: file.length,
            version: file.version,
            location: None,
            compressed: None,
        }
    }
    fn read_at(
        &mut self,
        offset: u64,
        output: &mut [u8],
        cancelled: &AtomicBool,
    ) -> Result<(), IoError> {
        if cancelled.load(Ordering::Acquire) {
            return Err(failure("read cancelled"));
        }
        let file = match &mut self.file {
            ReadHandle::File(file) => &mut **file,
            ReadHandle::Archive(file) => &mut **file,
            #[cfg(target_arch = "wasm32")]
            ReadHandle::Memory(bytes) => {
                let start = offset as usize;
                output.copy_from_slice(&bytes[start..start + output.len()]);
                return Ok(());
            }
        };
        if let Some((entry, pool)) = self.compressed {
            let n = entry.scratch_len(output.len()).map_err(io_error)?;
            let mut scratch = OwnedBytes::with_capacity(n, pool, Domain::Archive)
                .map_err(|e| failure(e.message))?;
            return entry
                .read_range(file, offset, output, scratch.append_zeroed(n))
                .map_err(io_error);
        }
        file.seek(SeekFrom::Start(self.offset + offset))
            .map_err(io_error)?;
        file.read_exact(output).map_err(io_error)
    }
}
impl FileIo {
    fn new(files: Files, limits: QueueLimits, wake: WakeSignal) -> Self {
        let indexes = match &files {
            Files::Pack(files) => files.immutable_indexes(),
            _ => None,
        };
        #[cfg(not(target_os = "vita"))]
        let preview = match &files {
            Files::Directory(d) => Some(d),
            Files::Pack(p) => p.overlay.as_ref(),
            #[cfg(target_arch = "wasm32")]
            Files::Memory(_) => None,
        }
        .and_then(|d| d.selection().prepare.clone());
        #[cfg(not(any(target_os = "vita", target_arch = "wasm32")))]
        let ready = preview.clone();
        let files = Mutex::new(files);
        let worker = Worker::stepped(
            limits,
            wake,
            2,
            move |(id, request): (IoId, Request), cancelled| {
                let _timing = Scope::new(Phase::Read);
                #[cfg(not(target_os = "vita"))]
                if let Some(preview) = &preview {
                    let (name, scope) = request.source();
                    if !cancelled.load(Ordering::Acquire)
                        && preview.pending(name)
                        && let Err(error) = preview.resolve(name, cancelled)
                    {
                        return Step::Complete(IoEvent {
                            id,
                            scope,
                            result: Terminal::Failed(io_error(error)),
                        });
                    }
                }
                let (scope, result) = match request {
                    Request::Describe(r) => {
                        let result = files
                            .lock()
                            .unwrap()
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
                        let mut files = files.lock().unwrap();
                        let result = reading.step(&mut files, cancelled);
                        drop(files);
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
        );
        #[cfg(not(any(target_os = "vita", target_arch = "wasm32")))]
        let worker = match ready {
            Some(preview) => {
                worker.with_helper(move |(_, request)| !preview.pending(request.source().0))
            }
            None => worker,
        };
        Self {
            worker,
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
