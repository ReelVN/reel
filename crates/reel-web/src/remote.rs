//! AssetIO for downloaded text and range-addressable Web release payloads.
//! The browser owns fetch and cache policy. Rust admits one terminal result per
//! request and verifies complete assets before passing them to the decoder.
use js_sys::{Object, Promise, Reflect, Uint8Array};
use reel_core::{
    budget::{BudgetTicket, OwnedBytes, QueueLimits},
    identity::{AssetSource, ContentVersion, IoId, Scope},
    io::{
        AssetInfo, AssetIo, DescribeRequest, IoCaps, IoError, IoErrorCode, IoEvent, IoPayload,
        ReadRequest, ReadResult,
    },
    queue::{Entry, Queue},
    request_ids::RequestIds,
    result::{Rejected, Terminal},
    wake::WakeSignal,
};
use reel_package::{
    archive::{self, ArchiveIndex, ReadScratch},
    distribution::{WEB_BOOT_FILE_BYTES, WEB_MANIFEST_BYTES, WebManifest, web_media_type},
};
use reel_player::assets::{AssetOptions, Assets};
use std::{cell::Cell, io::Cursor, rc::Rc};
use wasm_bindgen::{JsCast, JsValue, prelude::wasm_bindgen};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{AbortController, AbortSignal};

const MAX_IN_FLIGHT: usize = 4;
const CHUNK: usize = 1 << 20;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

#[wasm_bindgen(typescript_custom_section)]
const RANGE_LOADER: &str = r#"
export interface RangeLoader {
    load(range: {
        file: string, fileOffset: number, fileSize: number,
        hash: string, assetOffset: number, length: number
    }, signal: AbortSignal): Promise<Uint8Array>;
    invalidate(hash: string): Promise<void>;
}
"#;

#[wasm_bindgen]
extern "C" {
    /// Browser transport for validated byte ranges and best-effort cache eviction.
    #[wasm_bindgen(typescript_type = "RangeLoader")]
    pub type RangeLoader;

    #[wasm_bindgen(method, catch)]
    fn load(this: &RangeLoader, range: &Object, signal: &AbortSignal) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(method, catch)]
    fn invalidate(this: &RangeLoader, hash: &str) -> Result<(), JsValue>;
}

pub(super) struct Resources {
    pub text: Vec<u8>,
    pub index: ArchiveIndex,
    assets: Vec<RemoteAsset>,
    loader: RangeLoader,
    metadata_bytes: u64,
}

// A single sorted table covers packed assets and direct media URLs.
struct RemoteAsset {
    key: String,
    file: Rc<str>,
    hash: blake3::Hash,
    offset: u64,
    length: u64,
    total: u64,
}

impl RemoteAsset {
    fn download(
        &self,
        loader: &RangeLoader,
        asset_offset: u64,
        length: usize,
    ) -> Result<(AbortController, Promise), JsValue> {
        // HTTP addresses the containing file. Cache keys address the logical
        // asset so they survive repacking. Manifest admission bounds both offsets.
        let range = Object::new();
        for (name, value) in [
            ("file", self.file.as_ref().into()),
            (
                "fileOffset",
                JsValue::from_f64((self.offset + asset_offset) as f64),
            ),
            ("fileSize", JsValue::from_f64(self.total as f64)),
            ("hash", self.hash.to_hex().as_str().into()),
            ("assetOffset", JsValue::from_f64(asset_offset as f64)),
            ("length", JsValue::from(length as u32)),
        ] {
            if !Reflect::set(&range, &name.into(), &value)? {
                return Err("Could not create Web range request".into());
            }
        }
        let controller = AbortController::new()?;
        let promise = loader.load(&range, &controller.signal())?.dyn_into()?;
        Ok((controller, promise))
    }
}

impl Resources {
    pub fn new(
        text: Vec<u8>,
        json: &str,
        indexes: js_sys::Array,
        distribution: &reel_package::distribution::Distribution,
        loader: RangeLoader,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        if text.len() > WEB_BOOT_FILE_BYTES || json.len() > WEB_MANIFEST_BYTES {
            return Err("Web text archive or index exceeds its startup limit".into());
        }
        let manifest: WebManifest = serde_json::from_str(json)?;
        if manifest.version != 2
            || manifest.ranges.len() != distribution.resources.len()
            || indexes.length() as usize != manifest.ranges.len()
        {
            return Err("Expected Web resource manifest v2 for this ASB".into());
        }
        let mut assets = Vec::with_capacity(manifest.media.len());
        for (key, asset) in manifest.media {
            archive::validate_path(&key)?;
            let hash = blake3::Hash::from_hex(&asset.hash)?;
            let valid = asset
                .file
                .strip_prefix("media/")
                .and_then(|s| s.split_once('.'))
                .is_some_and(|(stem, ext)| {
                    stem == hash.to_hex().as_str() && web_media_type(ext).is_some()
                });
            if !valid || asset.length > MAX_SAFE_INTEGER {
                return Err(format!("Invalid Web media descriptor for {key}").into());
            }
            assets.push(RemoteAsset {
                key,
                file: asset.file.into(),
                hash,
                offset: 0,
                length: asset.length,
                total: asset.length,
            });
        }
        let mut file_bytes = assets.iter().map(|a| a.file.len()).sum::<usize>();
        let mut remaining = WEB_MANIFEST_BYTES;
        for (i, raw) in indexes.iter().enumerate() {
            let [total, len] = manifest.ranges[i];
            let bytes = raw
                .dyn_into::<Uint8Array>()
                .map_err(|_| "Expected Web archive index")?;
            if total > MAX_SAFE_INTEGER || len.checked_add(32) != Some(u64::from(bytes.length())) {
                return Err("Invalid Web index length".into());
            }
            remaining = remaining
                .checked_sub(bytes.length() as usize)
                .ok_or("Web index limit exceeded")?;
            let index = ArchiveIndex::read_ranges(
                &bytes.to_vec(),
                total,
                AssetOptions::default().metadata_bytes,
            )?;
            if index.identity != distribution.volumes[i + 1] || index.has_block_entries() {
                return Err(
                    "Web resource archive does not match ASB or requires decompression".into(),
                );
            }
            let file: Rc<str> = distribution.resources[i].as_str().into();
            file_bytes += file.len();
            assets.try_reserve_exact(index.entries().len())?;
            for entry in index.entries() {
                assets.push(RemoteAsset {
                    key: entry.path.to_owned(),
                    file: file.clone(),
                    hash: entry.version.into(),
                    offset: entry.offset,
                    length: entry.length,
                    total,
                });
            }
        }
        assets.sort_unstable_by(|a, b| a.key.cmp(&b.key));
        if assets.windows(2).any(|pair| pair[0].key == pair[1].key) {
            return Err("Duplicate Web asset".into());
        }
        let mut metadata_bytes = (assets.capacity() * size_of::<RemoteAsset>()) as u64
            + file_bytes as u64
            + assets.iter().map(|a| a.key.capacity() as u64).sum::<u64>();
        let index = ArchiveIndex::read_with_admission(&mut Cursor::new(&text), |bytes| {
            if metadata_bytes.saturating_add(bytes) > AssetOptions::default().metadata_bytes {
                return Err(std::io::Error::other(
                    "Text archive index exceeds metadata budget",
                ));
            }
            Ok(())
        })?;
        if index.identity != distribution.volumes[0] {
            return Err("Web text archive does not match ASB".into());
        }
        if let Some(entry) = index.entries().find(|entry| {
            assets
                .binary_search_by(|asset| asset.key.as_str().cmp(entry.path))
                .is_ok()
        }) {
            return Err(format!("Web resource conflicts with text archive: {}", entry.path).into());
        }
        metadata_bytes += index.capacity_bytes();
        Ok(Self {
            text,
            index,
            assets,
            loader,
            metadata_bytes,
        })
    }

    pub fn media_files(&self) -> impl Iterator<Item = (&str, &str)> {
        self.assets
            .iter()
            .filter(|asset| asset.file.starts_with("media/"))
            .map(|asset| (asset.key.as_str(), asset.file.as_ref()))
    }

    pub fn mount(self, options: AssetOptions) -> Result<Assets, String> {
        Assets::with_io(options, |limits, wake, temporary, metadata| {
            let index = metadata
                .reserve(self.metadata_bytes)
                .map_err(|error| error.message)?;
            let workspace = temporary
                .reserve((archive::SCRATCH_BYTES + CHUNK * MAX_IN_FLIGHT) as u64)
                .map_err(|error| error.message)?;
            Ok(Box::new(RemoteIo {
                resources: self,
                limits,
                wake,
                ids: RequestIds::default(),
                queue: Queue::with_realtime_reserve(limits, 2),
                active: Vec::with_capacity(MAX_IN_FLIGHT),
                scratch: ReadScratch::new(),
                _index: index,
                _workspace: workspace,
            }))
        })
    }

    fn resolve(&self, source: &AssetSource) -> Result<Asset, IoError> {
        let key = &source.key.0;
        let asset = if let Ok(index) = self.assets.binary_search_by(|asset| asset.key.cmp(key)) {
            let resource = &self.assets[index];
            Asset {
                version: ContentVersion(*resource.hash.as_bytes()),
                length: resource.length,
                location: Location::Remote(index),
            }
        } else if let Some(index) = self.index.index_of(key) {
            let entry = self.index.entry_at(index).expect("indexed text entry");
            Asset {
                version: ContentVersion(entry.version),
                length: entry.length,
                location: Location::Text(index),
            }
        } else {
            return Err(IoError {
                code: IoErrorCode::NotFound,
                message: format!("Web asset not found: {key}"),
            });
        };
        if source
            .version
            .is_some_and(|version| version != asset.version)
        {
            return Err(IoError {
                code: IoErrorCode::VersionUnavailable,
                message: format!("Web asset version changed: {key}"),
            });
        }
        Ok(asset)
    }
}

// Both indexes are immutable for the lifetime of this mount. A read keeps its
// ordinal across queue turns and HTTP replies, without retaining a JS object.
#[derive(Clone, Copy)]
enum Location {
    Text(usize),
    Remote(usize),
}

struct Asset {
    length: u64,
    version: ContentVersion,
    location: Location,
}

impl Asset {
    fn info(self) -> AssetInfo {
        AssetInfo {
            length: Some(self.length),
            range_read: true,
            seekable: true,
            version: Some(self.version),
            media_type: None,
        }
    }
}

fn storage_error(error: impl std::fmt::Display) -> IoError {
    IoError {
        code: IoErrorCode::StorageFailure,
        message: error.to_string(),
    }
}

fn fetch_error(error: JsValue) -> IoError {
    storage_error(format!(
        "Could not load Web resource: {}",
        crate::browser_message(error)
    ))
}

struct Reading {
    request: ReadRequest,
    plan: Option<ReadPlan>,
    data: Vec<u8>,
    hash: blake3::Hasher,
}

#[derive(Clone, Copy)]
struct ReadPlan {
    location: Location,
    version: ContentVersion,
    length: usize,
    eof: bool,
}

enum Next {
    Download(AbortController, Promise),
    More,
    Done(ContentVersion, bool),
}

impl Reading {
    // Resolve and reserve only when dispatched. Cancelling queued work before
    // its first turn never allocates an output buffer.
    fn prepare(&mut self, resources: &Resources) -> Result<ReadPlan, IoError> {
        let asset = resources.resolve(&self.request.resource)?;
        let available = asset
            .length
            .checked_sub(self.request.offset)
            .ok_or_else(|| storage_error("Web asset read starts after EOF"))?;
        let length = u64::from(self.request.len).min(available) as usize;
        self.data
            .try_reserve_exact(length)
            .map_err(|error| IoError {
                code: IoErrorCode::OutOfMemory,
                message: error.to_string(),
            })?;
        let plan = ReadPlan {
            location: asset.location,
            version: asset.version,
            length,
            eof: length as u64 == available,
        };
        self.plan = Some(plan);
        Ok(plan)
    }

    // A turn starts an HTTP request or consumes one bounded chunk. Yield
    // between chunks so foreground work can preempt a long background read.
    fn step(
        &mut self,
        resources: &Resources,
        scratch: &mut ReadScratch,
        incoming: Option<Uint8Array>,
    ) -> Result<Next, IoError> {
        let plan = match self.plan {
            Some(plan) => plan,
            None => self.prepare(resources)?,
        };
        let start = self.data.len();
        let count = CHUNK.min(plan.length - start);
        let offset = self.request.offset + start as u64;
        if count != 0 {
            match plan.location {
                Location::Text(index) => {
                    let entry = resources.index.entry_at(index).expect("indexed text entry");
                    self.data.resize(start + count, 0);
                    entry
                        .read_range(
                            &mut Cursor::new(&resources.text),
                            offset,
                            &mut self.data[start..],
                            scratch,
                            || false,
                        )
                        .map_err(storage_error)?;
                }
                Location::Remote(index) => {
                    let Some(bytes) = incoming else {
                        let (abort, promise) = resources.assets[index]
                            .download(&resources.loader, offset, count)
                            .map_err(fetch_error)?;
                        return Ok(Next::Download(abort, promise));
                    };
                    if bytes.length() as usize != count {
                        return Err(storage_error("Web range response has the wrong length"));
                    }
                    self.data.resize(start + count, 0);
                    bytes.copy_to(&mut self.data[start..]);
                }
            }
        }
        let entire_asset = self.request.offset == 0 && plan.eof;
        if entire_asset {
            self.hash.update(&self.data[start..]);
        }
        if self.data.len() < plan.length {
            return Ok(Next::More);
        }
        if entire_asset && self.hash.finalize().as_bytes() != &plan.version.0 {
            if let Location::Remote(index) = plan.location {
                // Cache eviction must not mask the integrity error.
                let remote = &resources.assets[index];
                let _ = resources.loader.invalidate(remote.hash.to_hex().as_str());
            }
            return Err(storage_error(format!(
                "Web asset hash mismatch: {}",
                self.request.resource.key.0
            )));
        }
        Ok(Next::Done(plan.version, plan.eof))
    }
}

enum Job {
    Describe(DescribeRequest),
    Read(Box<Reading>),
}

type Reply = Result<Uint8Array, IoError>;

struct Mailbox {
    reply: Cell<Option<Reply>>,
    wake: WakeSignal,
}

struct Flight {
    entry: Entry<Job>,
    controller: AbortController,
    mailbox: Rc<Mailbox>,
}

impl Flight {
    fn start(
        entry: Entry<Job>,
        controller: AbortController,
        promise: Promise,
        wake: WakeSignal,
    ) -> Self {
        let mailbox = Rc::new(Mailbox {
            reply: Cell::new(None),
            wake,
        });
        // A late promise cannot retain the entry, its tickets or the host wake.
        let weak = Rc::downgrade(&mailbox);
        spawn_local(async move {
            let response = JsFuture::from(promise).await;
            if let Some(mailbox) = weak.upgrade() {
                let reply = response
                    .and_then(|value| value.dyn_into())
                    .map_err(fetch_error);
                mailbox.reply.set(Some(reply));
                mailbox.wake.wake();
            }
        });
        Self {
            entry,
            controller,
            mailbox,
        }
    }

    fn cancel(self) -> Entry<Job> {
        drop(self.mailbox);
        self.controller.abort();
        self.entry
    }
}

struct RemoteIo {
    resources: Resources,
    limits: QueueLimits,
    wake: WakeSignal,
    ids: RequestIds<IoId>,
    queue: Queue<Job, IoEvent>,
    active: Vec<Flight>,
    scratch: ReadScratch,
    _index: BudgetTicket,
    _workspace: BudgetTicket,
}

impl Drop for RemoteIo {
    fn drop(&mut self) {
        for flight in self.active.drain(..) {
            flight.cancel();
        }
    }
}

impl RemoteIo {
    fn finish(
        &mut self,
        slot: reel_core::queue::CompletionSlot,
        scope: Scope,
        completion: BudgetTicket,
        result: Terminal<IoPayload, IoError>,
    ) {
        self.queue.finish(
            IoEvent {
                id: IoId(slot.id()),
                scope,
                result,
                completion,
            },
            slot,
        );
    }

    fn cancel_entry(&mut self, entry: Entry<Job>) {
        let (scope, completion) = match entry.request {
            Job::Describe(request) => (request.scope, request.completion),
            Job::Read(read) => (read.request.scope, read.request.completion),
        };
        self.finish(entry.slot, scope, completion, Terminal::Cancelled);
        self.wake.wake();
    }

    fn advance(&mut self, mut entry: Entry<Job>, response: Option<Reply>) {
        let mut read = match entry.request {
            Job::Describe(request) => {
                let result = match self.resources.resolve(&request.resource) {
                    Ok(asset) => Terminal::Completed(IoPayload::Described(asset.info())),
                    Err(error) => Terminal::Failed(error),
                };
                self.finish(entry.slot, request.scope, request.completion, result);
                return;
            }
            Job::Read(read) => read,
        };
        let next = response
            .transpose()
            .and_then(|incoming| read.step(&self.resources, &mut self.scratch, incoming));
        let result = match next {
            Ok(Next::Download(controller, promise)) => {
                entry.request = Job::Read(read);
                self.active
                    .push(Flight::start(entry, controller, promise, self.wake.clone()));
                return;
            }
            Ok(Next::More) => {
                entry.request = Job::Read(read);
                self.queue.requeue(entry);
                return;
            }
            Ok(Next::Done(version, eof)) => match OwnedBytes::new(read.data, read.request.output) {
                Ok(bytes) => Terminal::Completed(IoPayload::Read(ReadResult {
                    bytes,
                    version,
                    eof,
                })),
                Err(error) => Terminal::Failed(storage_error(error.reason.message)),
            },
            Err(error) => Terminal::Failed(error),
        };
        self.finish(
            entry.slot,
            read.request.scope,
            read.request.completion,
            result,
        );
    }
}

#[allow(
    clippy::result_large_err,
    reason = "rejection returns the owning request without allocating"
)]
impl AssetIo for RemoteIo {
    fn capabilities(&self) -> IoCaps {
        IoCaps {
            range_read: true,
            read_queue: self.limits,
        }
    }

    fn indexed_info(&self, source: &AssetSource) -> Option<AssetInfo> {
        self.resources.resolve(source).ok().map(Asset::info)
    }

    fn describe(&mut self, request: DescribeRequest) -> Result<IoId, Rejected<DescribeRequest>> {
        let bytes = match request.queue_bytes(size_of::<Job>()) {
            Ok(bytes) => bytes,
            Err(reason) => return Err(Rejected { request, reason }),
        };
        let priority = request.priority;
        let id = self.ids.accept(request, |id, request| {
            self.queue
                .accept(id.0, Job::Describe(request), bytes, priority)
                .map_err(|error| {
                    let Job::Describe(request) = error.request else {
                        unreachable!()
                    };
                    Rejected {
                        request,
                        reason: error.reason,
                    }
                })
        })?;
        self.wake.wake();
        Ok(id)
    }

    fn read(&mut self, request: ReadRequest) -> Result<IoId, Rejected<ReadRequest>> {
        let bytes = match request.queue_bytes(size_of::<Job>() + size_of::<Reading>()) {
            Ok(bytes) => bytes,
            Err(reason) => return Err(Rejected { request, reason }),
        };
        let priority = request.priority;
        let id = self.ids.accept(request, |id, request| {
            let read = Reading {
                request,
                plan: None,
                data: Vec::new(),
                hash: blake3::Hasher::new(),
            };
            self.queue
                .accept(id.0, Job::Read(Box::new(read)), bytes, priority)
                .map_err(|error| {
                    let Job::Read(read) = error.request else {
                        unreachable!()
                    };
                    Rejected {
                        request: read.request,
                        reason: error.reason,
                    }
                })
        })?;
        self.wake.wake();
        Ok(id)
    }

    fn cancel(&mut self, id: IoId) {
        if let Some(entry) = self.queue.take(id.0) {
            self.cancel_entry(entry);
        } else if let Some(index) = self
            .active
            .iter()
            .position(|flight| flight.entry.slot.id() == id.0)
        {
            let flight = self.active.swap_remove(index);
            self.cancel_entry(flight.cancel());
        }
    }

    fn poll(&mut self, out: &mut Vec<IoEvent>, limit: usize) {
        if limit == 0 {
            return;
        }
        for index in (0..self.active.len()).rev() {
            if let Some(reply) = self.active[index].mailbox.reply.take() {
                let flight = self.active.swap_remove(index);
                self.advance(flight.entry, Some(reply));
            }
        }
        for _ in 0..MAX_IN_FLIGHT {
            if self.active.len() >= MAX_IN_FLIGHT {
                break;
            }
            let Some(entry) = self.queue.pop() else {
                break;
            };
            self.advance(entry, None);
        }
        self.queue.drain(out, limit);
        let usage = self.queue.usage();
        if usage.completed > 0 || (usage.pending > 0 && self.active.len() < MAX_IN_FLIGHT) {
            self.wake.wake();
        }
    }
}
