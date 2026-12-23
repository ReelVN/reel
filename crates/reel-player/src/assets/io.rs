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
use reel_core::{
    budget::{BudgetPool, OwnedBytes, QueueLimits},
    identity::{AssetSource, ContentVersion, IoId},
    io::*,
    profile::{Phase, Scope},
    request_ids::RequestIds,
    result::{RejectCode, RejectReason, Rejected, Terminal},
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
    data: Vec<u8>,
    length: Option<usize>,
    version: Option<ContentVersion>,
    eof: bool,
    location: Option<pack::Location>,
    cursor: Option<Box<reel_package::archive::ReadCursor>>,
}
impl Reading {
    fn new(request: ReadRequest) -> Self {
        Self {
            request,
            data: Vec::new(),
            length: None,
            version: None,
            eof: false,
            location: None,
            cursor: None,
        }
    }
    fn step(
        &mut self,
        files: &mut Files,
        cancelled: &AtomicBool,
        read_ahead: bool,
    ) -> Result<bool, IoError> {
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
            self.data
                .try_reserve_exact(length)
                .map_err(|error| failure(error.to_string()))?;
            self.eof = request.offset + length as u64 == file.length;
            self.version = Some(file.version);
            request.resource.version = Some(file.version);
            if length > reel_package::archive::BLOCK_BYTES
                && let Some((entry, _)) = &file.compressed
            {
                self.cursor = Some(Box::new(
                    entry
                        .read_cursor(request.offset, length)
                        .map_err(io_error)?,
                ));
            }
            self.length = Some(length);
            length
        };
        let start = self.data.len();
        let offset = self.request.offset + start as u64;
        let quantum = reel_package::archive::BLOCK_BYTES
            - offset as usize % reel_package::archive::BLOCK_BYTES;
        let end = length.min(start + quantum);
        // Capacity is reserved once, but only the next quantum is initialized.
        self.data.resize(end, 0);
        file.read_at(
            offset,
            &mut self.data[start..end],
            self.cursor.as_deref_mut(),
            cancelled,
            read_ahead,
        )?;
        Ok(end == length)
    }
}
/// Loose or individually selected files, with a bounded cache of open descriptors.
pub struct DirectoryIo(FileIo);
/// Indexed archives, mounted in declaration order (last matching entry wins).
pub struct PackIo(FileIo);
#[cfg(test)]
type ReadObserver = std::sync::Arc<dyn Fn(IoId, usize, usize, usize) + Send + Sync>;
struct FileIo {
    worker: Worker<(IoId, Request), IoEvent>,
    indexes: Option<Arc<pack::MountedIndexes>>,
    // Archive reads may retain a cursor between quanta. Overlays resolve on
    // the worker, so this reservation cannot depend on an index lookup here.
    cursor_bytes: usize,
    ids: RequestIds<IoId>,
    limits: QueueLimits,
}
impl DirectoryIo {
    /// Prepared files take precedence over the target-specific directory and its base.
    pub fn new(
        directory: ResourceDirectory,
        prepared: BTreeMap<String, PathBuf>,
        limits: QueueLimits,
        wake: WakeSignal,
    ) -> Self {
        let files = directory::Files::new(directory, prepared, limits.max_requests as usize);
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
/// File lookup that takes precedence over the mounted archive entries.
#[derive(Debug)]
pub enum ArchiveOverlay {
    /// Resolve every path from the archives.
    None,
    /// Search the selected directory and its target overlays first.
    Loose(ResourceDirectory),
    /// Search only these prepared files before the archives.
    Prepared(BTreeMap<String, PathBuf>),
}

impl PackIo {
    #[cfg(target_os = "android")]
    pub(crate) fn from_files(
        files: Vec<(PathBuf, File)>,
        temporary: &BudgetPool,
        metadata: &BudgetPool,
        limits: QueueLimits,
        wake: WakeSignal,
    ) -> Result<Self, IoError> {
        let volumes = pack::Files::mount(files.into_iter().map(Ok), None, temporary, metadata)?;
        Ok(Self(FileIo::new(Files::Pack(volumes), limits, wake)))
    }

    #[cfg(test)]
    pub(super) fn observed(
        paths: impl IntoIterator<Item = PathBuf>,
        temporary: &BudgetPool,
        metadata: &BudgetPool,
        limits: QueueLimits,
        wake: WakeSignal,
        observer: ReadObserver,
    ) -> Result<Self, IoError> {
        Ok(Self(FileIo::build(
            Files::Pack(pack::Files::open(paths, None, temporary, metadata)?),
            limits,
            wake,
            Some(observer),
        )))
    }
    /// Mount only archive indexes. Paths missing from the overlay fall through
    /// to the selected archive entry.
    /// Compressed entries share one fixed workspace charged to `temporary` until
    /// the IO worker exits. Raw-only mounts allocate no decoding workspace.
    /// `metadata` admits index/mount capacities and parsing peak before allocation;
    /// the worker and foreground share one immutable archive index allocation.
    pub fn open(
        paths: impl IntoIterator<Item = PathBuf>,
        overlay: ArchiveOverlay,
        temporary: &BudgetPool,
        metadata: &BudgetPool,
        limits: QueueLimits,
        wake: WakeSignal,
    ) -> Result<Self, IoError> {
        let capacity = limits.max_requests as usize;
        let overlay = match overlay {
            ArchiveOverlay::None => None,
            ArchiveOverlay::Loose(directory) => {
                Some(directory::Files::new(directory, BTreeMap::new(), capacity))
            }
            ArchiveOverlay::Prepared(files) => Some(directory::Files::selected(files, capacity)),
        };
        let files = pack::Files::open(paths, overlay, temporary, metadata)?;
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
        let _timing = Scope::new(Phase::ReadOpen);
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
    compressed: Option<(
        reel_package::archive::Entry<'a>,
        &'a mut reel_package::archive::ReadScratch,
    )>,
}
enum ReadHandle<'a> {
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
        cursor: Option<&mut reel_package::archive::ReadCursor>,
        cancelled: &AtomicBool,
        read_ahead: bool,
    ) -> Result<(), IoError> {
        let _timing = Scope::new(Phase::ReadPayload);
        let file = match &mut self.file {
            ReadHandle::File(file) => &mut **file,
            #[cfg(target_arch = "wasm32")]
            ReadHandle::Memory(bytes) => {
                let start = offset as usize;
                output.copy_from_slice(&bytes[start..start + output.len()]);
                return Ok(());
            }
        };
        if let Some((entry, scratch)) = &mut self.compressed {
            let mut single;
            let cursor = if let Some(cursor) = cursor {
                cursor
            } else {
                single = entry.read_cursor(offset, output.len()).map_err(io_error)?;
                &mut single
            };
            cursor.set_read_ahead(read_ahead);
            return entry
                .read_range_with_cursor(file, offset, output, scratch, cursor, || {
                    cancelled.load(Ordering::Acquire)
                })
                .map_err(io_error);
        }
        file.seek(SeekFrom::Start(self.offset + offset))
            .map_err(io_error)?;
        for chunk in output.chunks_mut(reel_package::archive::BLOCK_BYTES) {
            if cancelled.load(Ordering::Acquire) {
                return Err(failure("read cancelled"));
            }
            file.read_exact(chunk).map_err(io_error)?;
        }
        Ok(())
    }
}
impl FileIo {
    fn new(files: Files, limits: QueueLimits, wake: WakeSignal) -> Self {
        Self::build(
            files,
            limits,
            wake,
            #[cfg(test)]
            None,
        )
    }
    fn build(
        files: Files,
        limits: QueueLimits,
        wake: WakeSignal,
        #[cfg(test)] observer: Option<ReadObserver>,
    ) -> Self {
        let (indexes, cursor_bytes) = match &files {
            Files::Pack(files) => (
                files.immutable_indexes(),
                size_of::<reel_package::archive::ReadCursor>(),
            ),
            _ => (None, 0),
        };
        let files = Mutex::new(files);
        Self {
            worker: Worker::stepped(
                limits,
                wake,
                2,
                move |(id, request), cancelled, read_ahead| {
                    let _timing = Scope::new(Phase::Read);
                    let (scope, completion, result) = match request {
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
                            (r.scope, r.completion, result)
                        }
                        Request::Read(mut reading) => {
                            let mut files = files.lock().unwrap();
                            let result = reading.step(&mut files, cancelled, read_ahead);
                            #[cfg(test)]
                            if let Some(observer) = &observer {
                                let seeks = match &*files {
                                    Files::Pack(files) => files.seek_calls(),
                                    _ => 0,
                                };
                                observer(
                                    id,
                                    reading.data.len(),
                                    reading.data.as_ptr() as usize,
                                    seeks,
                                );
                            }
                            drop(files);
                            if matches!(result, Ok(false)) {
                                return Step::Continue((id, Request::Read(reading)));
                            }
                            let r = reading.request;
                            let scope = r.scope;
                            let completion = r.completion;
                            let result = result.and_then(|_| {
                                let bytes = OwnedBytes::new(reading.data, r.output)
                                    .map_err(|e| failure(e.reason.message))?;
                                Ok(IoPayload::Read(ReadResult {
                                    bytes,
                                    eof: reading.eof,
                                    version: reading.version.expect("completed read has a version"),
                                }))
                            });
                            (scope, completion, result)
                        }
                    };
                    Step::Complete(IoEvent {
                        id,
                        scope,
                        process_request: None,
                        result: match result {
                            Ok(v) => Terminal::Completed(v),
                            Err(e) => Terminal::Failed(e),
                        },
                        completion,
                    })
                },
                |event| event.result = Terminal::Cancelled,
            ),
            indexes,
            cursor_bytes,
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
            cursor_bytes: self.cursor_bytes,
            ids: self.ids.clone(),
            limits: self.limits,
        }))
    }
    fn capabilities(&self) -> IoCaps {
        IoCaps {
            range_read: true,
            read_queue: self.limits,
            save_queue: QueueLimits {
                max_requests: 0,
                max_bytes: 0,
            },
            save_levels: vec![],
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
        let mut storage = size_of::<Request>();
        if request.len as usize > reel_package::archive::BLOCK_BYTES {
            storage += self.cursor_bytes;
        }
        let bytes = match request.queue_bytes(storage) {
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
    fn replace_save(&mut self, request: SaveWrite) -> Result<IoId, Rejected<SaveWrite>> {
        Err(Rejected {
            request,
            reason: RejectReason::new(RejectCode::Unsupported, "asset storage is read-only"),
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
            fn replace_save(&mut self, request: SaveWrite) -> Result<IoId, Rejected<SaveWrite>> {
                self.0.replace_save(request)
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
