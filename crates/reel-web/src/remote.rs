//! AssetIO for range-addressable Web release payloads.
//! The browser owns fetch and cache policy. Rust admits one terminal result per
//! request and verifies complete assets before passing them to the decoder.
use js_sys::{Object, Promise, Reflect, Uint8Array};
use reel_core::{
    budget::{BudgetPool, Domain, QueueLimits},
    identity::{AssetSource, ContentVersion, IoId, Scope},
    io::{
        AssetInfo, AssetIo, DescribeRequest, IoCaps, IoError, IoErrorCode, IoEvent, IoPayload,
        ReadRequest, ReadResult,
    },
    queue::{Queue, Step},
    request_ids::RequestIds,
    result::{Rejected, Terminal},
    wake::WakeSignal,
};
use reel_package::{
    archive::{self, ArchiveIndex},
    distribution::{WEB_MANIFEST_BYTES, WebManifest, web_media_type},
};
use reel_player::assets::{AssetOptions, Assets};
use std::{
    cell::Cell,
    io,
    rc::Rc,
    sync::{Arc, Mutex},
};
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
    #[derive(Clone)]
    pub type RangeLoader;

    #[wasm_bindgen(method, catch)]
    fn load(this: &RangeLoader, range: &Object, signal: &AbortSignal) -> Result<JsValue, JsValue>;

    #[wasm_bindgen(method, catch)]
    fn invalidate(this: &RangeLoader, hash: &str) -> Result<(), JsValue>;
}

pub(super) struct Resources {
    text: Option<ArchiveIndex>,
    assets: Vec<RemoteAsset>,
    loader: RangeLoader,
    metadata_bytes: u64,
}

// A single sorted table covers packed assets and direct media URLs.
#[derive(Clone)]
struct RemoteAsset {
    key: String,
    file: Arc<str>,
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
    // One outstanding request per admitted program file. A late reply cannot
    // outlive a cancelled request or satisfy a newer read of the same range.
    fn reader(
        self,
        loader: RangeLoader,
    ) -> impl Fn(u64, usize) -> io::Result<Vec<u8>> + Send + Sync {
        struct Request {
            key: (u64, usize),
            abort: AbortController,
            reply: Arc<Mutex<Option<Reply>>>,
        }
        impl Drop for Request {
            fn drop(&mut self) {
                self.abort.abort();
            }
        }
        let pending = Mutex::new(None::<Request>);
        move |offset, len| {
            let key = (offset, len);
            let mut slot = pending.lock().unwrap();
            if let Some(request) = slot.as_ref().filter(|r| r.key == key) {
                let reply = request.reply.lock().unwrap().take();
                let Some(reply) = reply else {
                    return Err(io::ErrorKind::WouldBlock.into());
                };
                *slot = None;
                let data = reply.map_err(|e| io::Error::other(e.message))?;
                if data.length() as usize != len {
                    return Err(io::Error::other("incorrect program range length"));
                }
                return Ok(data.to_vec());
            }
            let (abort, promise) = self
                .download(&loader, offset, len)
                .map_err(|e| io::Error::other(crate::browser_message(e)))?;
            let reply = Arc::new(Mutex::new(None));
            let weak = Arc::downgrade(&reply);
            *slot = Some(Request { key, abort, reply });
            spawn_local(async move {
                let result = JsFuture::from(promise)
                    .await
                    .and_then(|v| v.dyn_into())
                    .map_err(fetch_error);
                if let Some(reply) = weak.upgrade() {
                    *reply.lock().unwrap() = Some(result);
                }
            });
            Err(io::ErrorKind::WouldBlock.into())
        }
    }
}

pub(super) fn code_reader(
    bytes: &[u8],
    total: usize,
    loader: RangeLoader,
) -> impl Fn(u64, usize) -> io::Result<Vec<u8>> + Send + Sync + use<> {
    RemoteAsset {
        key: String::new(),
        file: "".into(),
        hash: blake3::hash(bytes),
        offset: 0,
        length: total as u64,
        total: total as u64,
    }
    .reader(loader)
}

impl Resources {
    pub fn new(
        json: &str,
        indexes: js_sys::Array,
        distribution: &reel_package::distribution::Distribution,
        loader: RangeLoader,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        if json.len() > WEB_MANIFEST_BYTES {
            return Err("Web index exceeds its startup limit".into());
        }
        let manifest: WebManifest = serde_json::from_str(json)?;
        if manifest.version != WebManifest::VERSION
            || manifest.ranges.len() != distribution.volumes.len()
            || indexes.length() as usize != manifest.ranges.len()
        {
            return Err("Web resource manifest does not match this ASB".into());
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
        let mut text = None;
        let names = distribution.text.iter().chain(&distribution.resources);
        for (i, (raw, name)) in indexes.iter().zip(names).enumerate() {
            let [total, len] = manifest.ranges[i];
            let bytes = raw
                .dyn_into::<Uint8Array>()
                .map_err(|_| "Expected Web archive index")?;
            if total > MAX_SAFE_INTEGER
                || len.checked_add(reel_package::archive::HEADER_LEN)
                    != Some(u64::from(bytes.length()))
            {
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
            if index.identity != distribution.volumes[i]
                || index
                    .entries()
                    .any(|e| e.storage != archive::EntryStorage::Raw)
            {
                return Err(
                    "Web resource archive does not match ASB or requires decompression".into(),
                );
            }
            let file: Arc<str> = name.as_str().into();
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
            if i == 0 {
                text = Some(index);
            }
        }
        assets.sort_unstable_by(|a, b| a.key.cmp(&b.key));
        if assets.windows(2).any(|pair| pair[0].key == pair[1].key) {
            return Err("Duplicate Web asset".into());
        }
        let metadata_bytes = (assets.capacity() * size_of::<RemoteAsset>()) as u64
            + file_bytes as u64
            + assets.iter().map(|a| a.key.capacity() as u64).sum::<u64>();
        Ok(Self {
            text,
            assets,
            loader,
            metadata_bytes,
        })
    }

    pub async fn translations(
        &self,
        locale: &str,
    ) -> Result<reel_engine::localization::Tables, JsValue> {
        use reel_engine::localization::{Tables, language, matches_locale};
        use std::collections::VecDeque;

        struct InFlightChunk {
            abort: AbortController,
            response: JsFuture,
            size: usize,
            completed: bool,
        }
        impl Drop for InFlightChunk {
            fn drop(&mut self) {
                if !self.completed {
                    self.abort.abort();
                }
            }
        }

        let mut tables = Tables::default();
        for a in self.assets.iter().filter(|a| language(&a.key).is_some()) {
            let tag = language(&a.key).unwrap();
            let read = Arc::new(a.clone().reader(self.loader.clone()));
            if !matches_locale(tag, locale) {
                let loader = self.loader.clone();
                let digest = a.hash;
                tables.defer(
                    &a.key,
                    a.length,
                    CHUNK,
                    Some(*digest.as_bytes()),
                    read,
                    move || {
                        let _ = loader.invalidate(digest.to_hex().as_str());
                    },
                );
                continue;
            }
            let mut index = tables.index(&a.key, a.length, read);
            let mut hash = blake3::Hasher::new();
            let mut in_flight = VecDeque::with_capacity(MAX_IN_FLIGHT);
            let mut next_offset = 0u64;
            loop {
                while in_flight.len() < MAX_IN_FLIGHT && next_offset < a.length {
                    let size = (a.length - next_offset).min(CHUNK as u64) as usize;
                    let (abort, promise) = a.download(&self.loader, next_offset, size)?;
                    // Attach both handlers immediately, even if an earlier chunk
                    // is slow or fails and the remaining requests get aborted.
                    in_flight.push_back(InFlightChunk {
                        abort,
                        response: JsFuture::from(promise),
                        size,
                        completed: false,
                    });
                    next_offset += size as u64;
                }
                let Some(mut chunk) = in_flight.pop_front() else {
                    break;
                };
                let bytes = (&mut chunk.response)
                    .await?
                    .dyn_into::<Uint8Array>()?
                    .to_vec();
                chunk.completed = true;
                if bytes.len() != chunk.size {
                    return Err("Translation range response has the wrong length".into());
                }
                hash.update(&bytes);
                index(&bytes).map_err(|error| {
                    let _ = self.loader.invalidate(a.hash.to_hex().as_str());
                    crate::preview::js_error(error)
                })?;
            }
            if hash.finalize() != a.hash {
                let _ = self.loader.invalidate(a.hash.to_hex().as_str());
                return Err("Translation digest mismatch".into());
            }
        }
        Ok(tables)
    }

    pub fn bind_text(
        &mut self,
        package: reel_package::CodePackage,
    ) -> io::Result<reel_package::CodePackage> {
        let index = self.text.take().unwrap();
        let total = u64::from_le_bytes(index.identity[1..9].try_into().unwrap());
        let archive = RemoteAsset {
            key: String::new(),
            file: package
                .distribution()
                .unwrap()
                .text
                .as_deref()
                .unwrap()
                .into(),
            hash: blake3::hash(&index.identity),
            offset: 0,
            length: total,
            total,
        };
        reel_player::distribution::bind_text_archive(
            package,
            &index,
            archive.reader(self.loader.clone()),
        )
    }

    pub fn media_files(&self) -> impl Iterator<Item = (&str, &str)> {
        self.assets
            .iter()
            .filter(|asset| asset.file.starts_with("media/"))
            .map(|asset| (asset.key.as_str(), asset.file.as_ref()))
    }

    pub fn mount(self, options: AssetOptions) -> Result<Assets, String> {
        Assets::with_io(options, |limits, wake, temporary, metadata| {
            metadata
                .try_reserve(Domain::Archive, self.metadata_bytes)
                .map_err(|e| e.message)?;
            if let Err(e) = temporary.try_reserve(Domain::Archive, WORKSPACE_BYTES) {
                metadata.release(Domain::Archive, self.metadata_bytes);
                return Err(e.message);
            }
            Ok(Box::new(RemoteIo {
                resources: self,
                limits,
                wake,
                ids: RequestIds::default(),
                queue: Queue::new(limits, 2),
                active: Vec::with_capacity(MAX_IN_FLIGHT),
                metadata: metadata.clone(),
                temporary: temporary.clone(),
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
                location: index,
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
struct Asset {
    length: u64,
    version: ContentVersion,
    location: usize,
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
    hash: blake3::Hasher,
}

#[derive(Clone, Copy)]
struct ReadPlan {
    location: usize,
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
    fn prepare(&mut self, resources: &Resources) -> Result<ReadPlan, IoError> {
        let asset = resources.resolve(&self.request.resource)?;
        let available = asset
            .length
            .checked_sub(self.request.offset)
            .ok_or_else(|| storage_error("Web asset read starts after EOF"))?;
        let length = u64::from(self.request.len).min(available) as usize;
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
        incoming: Option<Uint8Array>,
    ) -> Result<Next, IoError> {
        let plan = match self.plan {
            Some(plan) => plan,
            None => self.prepare(resources)?,
        };
        let start = self.request.output.as_slice().len();
        let count = CHUNK.min(plan.length - start);
        let offset = self.request.offset + start as u64;
        if count != 0 {
            let index = plan.location;
            let Some(bytes) = incoming else {
                let (abort, promise) = resources.assets[index]
                    .download(&resources.loader, offset, count)
                    .map_err(fetch_error)?;
                return Ok(Next::Download(abort, promise));
            };
            if bytes.length() as usize != count {
                return Err(storage_error("Web range response has the wrong length"));
            }
            bytes.copy_to(self.request.output.append_zeroed(count));
        }
        let entire_asset = self.request.offset == 0 && plan.eof;
        if entire_asset {
            self.hash.update(&self.request.output.as_slice()[start..]);
        }
        if self.request.output.as_slice().len() < plan.length {
            return Ok(Next::More);
        }
        if entire_asset && self.hash.finalize().as_bytes() != &plan.version.0 {
            let remote = &resources.assets[plan.location];
            let _ = resources.loader.invalidate(remote.hash.to_hex().as_str());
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
    entry: (u64, Job),
    controller: AbortController,
    mailbox: Rc<Mailbox>,
}

impl Flight {
    fn start(
        entry: (u64, Job),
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

    fn cancel(self) -> (u64, Job) {
        drop(self.mailbox);
        self.controller.abort();
        self.entry
    }
}

const WORKSPACE_BYTES: u64 = (CHUNK * MAX_IN_FLIGHT) as u64;
struct RemoteIo {
    resources: Resources,
    limits: QueueLimits,
    wake: WakeSignal,
    ids: RequestIds<IoId>,
    queue: Queue<Job, IoEvent>,
    active: Vec<Flight>,
    metadata: BudgetPool,
    temporary: BudgetPool,
}

impl Drop for RemoteIo {
    fn drop(&mut self) {
        for flight in self.active.drain(..) {
            flight.cancel();
        }
        self.metadata
            .release(Domain::Archive, self.resources.metadata_bytes);
        self.temporary.release(Domain::Archive, WORKSPACE_BYTES);
    }
}

impl RemoteIo {
    fn finish(&mut self, id: u64, scope: Scope, result: Terminal<IoPayload, IoError>) {
        self.queue.settle(
            id,
            Some(Step::Complete(IoEvent {
                id: IoId(id),
                scope,
                result,
            })),
        );
    }

    fn cancel_entry(&mut self, (id, job): (u64, Job)) {
        let scope = match job {
            Job::Describe(request) => request.scope,
            Job::Read(read) => read.request.scope,
        };
        self.finish(id, scope, Terminal::Cancelled);
        self.wake.wake();
    }

    fn advance(&mut self, (id, job): (u64, Job), response: Option<Reply>) {
        let mut read = match job {
            Job::Describe(request) => {
                let result = match self.resources.resolve(&request.resource) {
                    Ok(asset) => Terminal::Completed(IoPayload::Described(asset.info())),
                    Err(error) => Terminal::Failed(error),
                };
                self.finish(id, request.scope, result);
                return;
            }
            Job::Read(read) => read,
        };
        let next = response
            .transpose()
            .and_then(|incoming| read.step(&self.resources, incoming));
        let result = match next {
            Ok(Next::Download(controller, promise)) => {
                self.active.push(Flight::start(
                    (id, Job::Read(read)),
                    controller,
                    promise,
                    self.wake.clone(),
                ));
                return;
            }
            Ok(Next::More) => {
                self.queue.settle(id, Some(Step::Continue(Job::Read(read))));
                return;
            }
            Ok(Next::Done(version, eof)) => Terminal::Completed(IoPayload::Read(ReadResult {
                bytes: read.request.output,
                version,
                eof,
            })),
            Err(error) => Terminal::Failed(error),
        };
        self.finish(id, read.request.scope, result);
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
                .accept(id.0, request, bytes, priority, None, Job::Describe)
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
        let deadline = request.deadline.clone();
        let id = self.ids.accept(request, |id, request| {
            self.queue
                .accept(id.0, request, bytes, priority, deadline, |request| {
                    Job::Read(Box::new(Reading {
                        request,
                        plan: None,
                        hash: blake3::Hasher::new(),
                    }))
                })
        })?;
        self.wake.wake();
        Ok(id)
    }

    fn cancel(&mut self, id: IoId) {
        if let Some(entry) = self.queue.pop(Some(id.0)) {
            self.cancel_entry(entry);
        } else if let Some(index) = self.active.iter().position(|flight| flight.entry.0 == id.0) {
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
            let Some(entry) = self.queue.pop(None) else {
                break;
            };
            self.advance(entry, None);
        }
        out.extend((0..limit).map_while(|_| self.queue.take_finished(|_| true)));
        let usage = self.queue.usage();
        if usage.completed > 0 || (usage.pending > 0 && self.active.len() < MAX_IN_FLIGHT) {
            self.wake.wake();
        }
    }
}
