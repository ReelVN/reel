//! AssetIO for downloaded text and range-addressable Web release payloads.
//! The browser owns fetch and cache policy. Rust admits one terminal result per
//! request and verifies complete assets before passing them to the decoder.
use js_sys::{Function, Promise, Reflect, Uint8Array};
use reel_core::{
    budget::{BudgetCategory, BudgetTicket, OwnedBytes, QueueLimits},
    identity::{AssetSource, ContentVersion, IoId, Scope},
    io::{
        AssetInfo, AssetIo, DescribeRequest, IoCaps, IoError, IoErrorCode, IoEvent, IoPayload,
        ReadRequest, ReadResult, SaveWrite,
    },
    queue::{Entry, Queue, charge, invalid},
    request_ids::RequestIds,
    result::{RejectCode, RejectReason, Rejected, Terminal},
    wake::WakeSignal,
};
use reel_package::{
    archive::{self, ArchiveIndex, ArchiveKind, ReadScratch},
    distribution::{WEB_BOOT_FILE_BYTES, WEB_MANIFEST_BYTES, WebManifest, web_media_type},
};
use reel_player::assets::{AssetOptions, Assets};
use std::{cell::Cell, collections::BTreeMap, io::Cursor, rc::Rc};
use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::AbortController;

const MAX_IN_FLIGHT: usize = 4;
const CHUNK: usize = 1 << 20;
const MAX_SAFE_INTEGER: u64 = (1 << 53) - 1;

pub(super) struct Resources {
    pub text: Vec<u8>,
    pub index: ArchiveIndex,
    assets: Vec<RemoteAsset>,
    load_range: Function,
    metadata_bytes: u64,
}

// The manifest is already sorted by key. Keep its entries contiguous and
// decode digests once, without retaining tree nodes or 64-byte hash strings.
struct RemoteAsset {
    key: String,
    file: String,
    hash: blake3::Hash,
    offset: u64,
    length: u64,
    total: u64,
}

impl Resources {
    pub fn new(
        text: Vec<u8>,
        json: &str,
        volumes: &[String],
        load_range: Function,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        if text.len() > WEB_BOOT_FILE_BYTES || json.len() > WEB_MANIFEST_BYTES {
            return Err("Web text archive or index exceeds its startup limit".into());
        }
        let manifest: WebManifest = serde_json::from_str(json)?;
        if manifest.version != 1 {
            return Err("Unsupported Web resource manifest version".into());
        }
        let mut sizes: BTreeMap<&str, Option<u64>> =
            volumes.iter().map(|name| (name.as_str(), None)).collect();
        let mut assets = Vec::new();
        assets.try_reserve_exact(manifest.assets.len())?;
        let mut metadata_bytes = (assets.capacity() * size_of::<RemoteAsset>()) as u64;
        for (name, asset) in manifest.assets {
            archive::validate_path(&name)?;
            let hash = blake3::Hash::from_hex(&asset.hash)
                .map_err(|_| format!("Invalid Web resource hash for {name}"))?;
            if asset.hash.bytes().any(|byte| byte.is_ascii_uppercase())
                || asset.total > MAX_SAFE_INTEGER
                || asset
                    .offset
                    .checked_add(asset.length)
                    .is_none_or(|end| end > asset.total)
            {
                return Err(format!("Invalid Web resource range or hash for {name}").into());
            }
            if let Some(media) = asset.file.strip_prefix("media/") {
                let valid_name = media.split_once('.').is_some_and(|(stem, extension)| {
                    stem == asset.hash && web_media_type(extension).is_some()
                });
                if !valid_name || asset.offset != 0 || asset.length != asset.total {
                    return Err(format!("Invalid Web media descriptor for {name}").into());
                }
            } else {
                let size = sizes
                    .get_mut(asset.file.as_str())
                    .ok_or_else(|| format!("Undeclared Web resource volume for {name}"))?;
                if *size.get_or_insert(asset.total) != asset.total {
                    return Err(format!("Inconsistent volume size for {name}").into());
                }
            }
            metadata_bytes += (name.capacity() + asset.file.capacity()) as u64;
            assets.push(RemoteAsset {
                key: name,
                file: asset.file,
                hash,
                offset: asset.offset,
                length: asset.length,
                total: asset.total,
            });
        }
        let index = ArchiveIndex::read_with_admission(&mut Cursor::new(&text), |bytes| {
            if metadata_bytes.saturating_add(bytes) > AssetOptions::default().metadata_bytes {
                return Err(std::io::Error::other(
                    "Text archive index exceeds metadata budget",
                ));
            }
            Ok(())
        })?;
        if index.kind() != ArchiveKind::Text {
            return Err("Expected a text archive for the Web game".into());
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
            load_range,
            metadata_bytes,
        })
    }

    pub fn media_files(&self) -> impl Iterator<Item = (&str, &str)> {
        self.assets
            .iter()
            .filter(|asset| asset.file.starts_with("media/"))
            .map(|asset| (asset.key.as_str(), asset.file.as_str()))
    }

    pub fn mount(self, options: AssetOptions) -> Result<Assets, String> {
        Assets::with_image_executor(options, |limits, wake, temporary, metadata| {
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

    fn resolve(&self, source: &AssetSource) -> Result<Asset<'_>, IoError> {
        let key = &source.key.0;
        let asset = if let Ok(index) = self.assets.binary_search_by(|asset| asset.key.cmp(key)) {
            let resource = &self.assets[index];
            Asset {
                version: ContentVersion(*resource.hash.as_bytes()),
                length: resource.length,
                data: Payload::Remote(resource),
            }
        } else if let Some(entry) = self.index.get(key) {
            Asset {
                version: ContentVersion(entry.version),
                length: entry.length,
                data: Payload::Text(entry),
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

    fn invalidate(&self, hash: &str) {
        // A cache failure must not mask the integrity error from the read.
        if let Ok(invalidate) = Reflect::get(&self.load_range, &"invalidate".into())
            && let Some(function) = invalidate.dyn_ref::<Function>()
        {
            let _ = function.call1(&self.load_range, &hash.into());
        }
    }
}

enum Payload<'a> {
    Text(archive::Entry<'a>),
    Remote(&'a RemoteAsset),
}
struct Asset<'a> {
    length: u64,
    version: ContentVersion,
    data: Payload<'a>,
}

impl Asset<'_> {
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
    data: Vec<u8>,
    hash: blake3::Hasher,
}

enum Next {
    Download(AbortController, Promise),
    More,
    Done(ContentVersion, bool),
}

impl Reading {
    // One step either starts a fetch or consumes one bounded chunk. Requeue
    // between chunks so foreground work can preempt a long background read.
    fn step(
        &mut self,
        resources: &Resources,
        scratch: &mut ReadScratch,
        incoming: Option<Uint8Array>,
    ) -> Result<Next, IoError> {
        let request = &self.request;
        let asset = resources.resolve(&request.resource)?;
        let available = asset
            .length
            .checked_sub(request.offset)
            .ok_or_else(|| storage_error("Web asset read starts after EOF"))?;
        let length = u64::from(request.len).min(available) as usize;
        let start = self.data.len();
        let count = CHUNK.min(length - start);
        let offset = request.offset + start as u64;
        if start == 0 && incoming.is_none() {
            self.data
                .try_reserve_exact(length)
                .map_err(|error| IoError {
                    code: IoErrorCode::OutOfMemory,
                    message: error.to_string(),
                })?;
        }
        if count != 0 {
            if let Some(bytes) = incoming {
                if bytes.length() as usize != count {
                    return Err(storage_error("Web range response has the wrong length"));
                }
                self.data.resize(start + count, 0);
                bytes.copy_to(&mut self.data[start..]);
            } else {
                match asset.data {
                    Payload::Text(entry) => {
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
                    Payload::Remote(asset) => {
                        let abort = AbortController::new().map_err(fetch_error)?;
                        let promise = resources
                            .load_range
                            .call7(
                                &JsValue::UNDEFINED,
                                &asset.file.as_str().into(),
                                &JsValue::from_f64((asset.offset + offset) as f64),
                                &JsValue::from(count as u32),
                                &JsValue::from_f64(asset.total as f64),
                                &asset.hash.to_hex().as_str().into(),
                                &JsValue::from(abort.signal()),
                                &JsValue::from_f64(offset as f64),
                            )
                            .map_err(fetch_error)?
                            .dyn_into::<Promise>()
                            .map_err(fetch_error)?;
                        return Ok(Next::Download(abort, promise));
                    }
                }
            }
        }
        let eof = length as u64 == available;
        if request.offset == 0 && eof {
            self.hash.update(&self.data[start..]);
        }
        if self.data.len() < length {
            return Ok(Next::More);
        }
        if request.offset == 0 && eof && self.hash.finalize().as_bytes() != &asset.version.0 {
            if let Payload::Remote(remote) = asset.data {
                resources.invalidate(remote.hash.to_hex().as_str());
            }
            return Err(storage_error(format!(
                "Web asset hash mismatch: {}",
                request.resource.key.0
            )));
        }
        Ok(Next::Done(asset.version, eof))
    }
}

enum Job {
    Describe(DescribeRequest),
    Read(Box<Reading>),
}

type Reply = Result<Uint8Array, IoError>;

struct Flight {
    entry: Entry<Job>,
    controller: AbortController,
    reply: Rc<Cell<Option<Reply>>>,
    promoted: bool,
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
        for flight in &self.active {
            flight.controller.abort();
        }
    }
}

impl RemoteIo {
    fn start(&mut self, entry: Entry<Job>, controller: AbortController, promise: Promise) {
        let reply = Rc::new(Cell::new(None));
        let weak = Rc::downgrade(&reply);
        let wake = self.wake.clone();
        self.active.push(Flight {
            entry,
            controller,
            reply,
            promoted: false,
        });
        // The queue owns the request and both tickets. A cancelled fetch can
        // still resolve later, but its promise cannot retain a scene or buffer.
        spawn_local(async move {
            let response = JsFuture::from(promise).await;
            if let Some(reply) = weak.upgrade() {
                reply.set(Some(
                    response
                        .and_then(|value| value.dyn_into())
                        .map_err(fetch_error),
                ));
                wake.wake();
            }
        });
    }

    fn finish(
        &mut self,
        slot: reel_core::queue::CompletionSlot,
        scope: Scope,
        completion: BudgetTicket,
        result: Terminal<IoPayload, IoError>,
    ) {
        self.queue.finish(
            IoEvent {
                id: IoId(slot.id),
                scope,
                process_request: None,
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

    fn advance(&mut self, mut entry: Entry<Job>, response: Option<Reply>, promoted: bool) {
        if let Job::Describe(request) = entry.request {
            let result = match self.resources.resolve(&request.resource) {
                Ok(asset) => Terminal::Completed(IoPayload::Described(asset.info())),
                Err(error) => Terminal::Failed(error),
            };
            self.finish(entry.slot, request.scope, request.completion, result);
            return;
        }
        let Job::Read(read) = &mut entry.request else {
            unreachable!()
        };
        let next = response
            .transpose()
            .and_then(|incoming| read.step(&self.resources, &mut self.scratch, incoming));
        let result = match next {
            Ok(Next::Download(controller, promise)) => {
                self.start(entry, controller, promise);
                return;
            }
            Ok(Next::More) => {
                if promoted {
                    self.queue.requeue_visible(entry);
                } else {
                    self.queue.requeue(entry);
                }
                return;
            }
            Ok(Next::Done(version, eof)) => Ok((version, eof)),
            Err(error) => Err(error),
        };
        let Job::Read(read) = entry.request else {
            unreachable!()
        };
        let Reading { request, data, .. } = *read;
        let result = result.and_then(|(version, eof)| {
            let bytes = OwnedBytes::new(data, request.output)
                .map_err(|error| storage_error(error.reason.message))?;
            Ok(IoPayload::Read(ReadResult {
                bytes,
                version,
                eof,
            }))
        });
        let terminal = match result {
            Ok(data) => Terminal::Completed(data),
            Err(error) => Terminal::Failed(error),
        };
        self.finish(entry.slot, request.scope, request.completion, terminal);
    }
}

fn charge_job(
    source: &AssetSource,
    completion: &BudgetTicket,
    output: u64,
) -> Result<u64, RejectReason> {
    if completion.category() != BudgetCategory::Completion || completion.bytes() < 512 {
        return Err(invalid("completion ticket missing or too small"));
    }
    charge(&[
        size_of::<Job>() as u64,
        source.key.0.capacity() as u64,
        completion.bytes(),
        output,
    ])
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
            save_queue: QueueLimits {
                max_requests: 0,
                max_bytes: 0,
            },
            save_levels: Vec::new(),
        }
    }

    fn indexed_info(&self, source: &AssetSource) -> Option<AssetInfo> {
        self.resources.resolve(source).ok().map(Asset::info)
    }

    fn describe(&mut self, request: DescribeRequest) -> Result<IoId, Rejected<DescribeRequest>> {
        let bytes = match charge_job(&request.resource, &request.completion, 0) {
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
        if !matches!(
            request.output.category(),
            BudgetCategory::CpuInput | BudgetCategory::CpuOutput
        ) || request.output.bytes() < u64::from(request.len)
        {
            return Err(Rejected {
                request,
                reason: invalid("read output ticket missing or too small"),
            });
        }
        let bytes = match charge_job(
            &request.resource,
            &request.completion,
            request
                .output
                .bytes()
                .saturating_add(size_of::<Reading>() as u64),
        ) {
            Ok(bytes) => bytes,
            Err(reason) => return Err(Rejected { request, reason }),
        };
        let priority = request.priority;
        let id = self.ids.accept(request, |id, request| {
            let read = Reading {
                request,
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

    fn replace_save(&mut self, request: SaveWrite) -> Result<IoId, Rejected<SaveWrite>> {
        Err(Rejected {
            request,
            reason: RejectReason::new(RejectCode::Unsupported, "asset storage is read-only"),
        })
    }

    fn promote_visible(&mut self, id: IoId) {
        self.queue.promote_visible(id.0);
        if let Some(flight) = self
            .active
            .iter_mut()
            .find(|flight| flight.entry.slot.id == id.0)
        {
            flight.promoted = true;
        }
    }

    fn cancel(&mut self, id: IoId) {
        if let Some(entry) = self.queue.take(id.0) {
            self.cancel_entry(entry);
        } else if let Some(index) = self
            .active
            .iter()
            .position(|flight| flight.entry.slot.id == id.0)
        {
            let flight = self.active.swap_remove(index);
            flight.controller.abort();
            self.cancel_entry(flight.entry);
        }
    }

    fn poll(&mut self, out: &mut Vec<IoEvent>, limit: usize) {
        if limit == 0 {
            return;
        }
        for index in (0..self.active.len()).rev() {
            if let Some(reply) = self.active[index].reply.take() {
                let flight = self.active.swap_remove(index);
                self.advance(flight.entry, Some(reply), flight.promoted);
            }
        }
        for _ in 0..MAX_IN_FLIGHT {
            if self.active.len() >= MAX_IN_FLIGHT {
                break;
            }
            let Some(entry) = self.queue.pop() else {
                break;
            };
            self.advance(entry, None, false);
        }
        self.queue.drain(out, limit);
        let usage = self.queue.usage();
        if usage.completed > 0 || (usage.pending > 0 && self.active.len() < MAX_IN_FLIGHT) {
            self.wake.wake();
        }
    }
}
