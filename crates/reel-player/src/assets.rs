//! Shared author-resource IO and decoding. Adapters own platform work; consumers own waits.
mod data;
mod decode;
mod driver;
pub use crate::artwork::{VITA_DECODE_BYTES, check_vita_webp};
pub use data::AssetDataLoader;
use driver::Adapters;
mod io;
mod origins;
mod requests;
pub(crate) use io::file;
use requests::Loads;
mod stream;
pub use stream::{AssetStream, StreamControl};
#[cfg(test)]
pub(crate) mod tests;

use crate::artwork::Artwork;
use hashbrown::HashMap;
pub use io::{Archives, DirectoryIo, PackIo};
use reel_core::{
    budget::{BudgetPool, Domain, OwnedBytes, QueueLimits},
    identity::{AssetKey, AssetSource, IoId, ResourceVersion, Scope, WorkId},
    io::{AssetInfo, AssetIo, DescribeRequest, IoError, IoEvent, IoPayload, ReadRequest},
    result::{RejectCode, RejectReason, Terminal},
    wake::WakeSignal,
};
use reel_package::resource_target::ResourceDirectory;
use reel_ui::{
    frame::{RetainedAsset, RetainedAssetKind},
    resources::{ResourceData, ResourceLease},
};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    path::PathBuf,
    rc::Rc,
    sync::{Arc, Mutex},
};

/// Resource budgets for one asset service, independent of its reader.
#[derive(Clone, Debug)]
pub struct AssetOptions {
    /// Decoded source payload budget: 512 MiB on desktop hosts and 256 MiB
    /// elsewhere by default. Vita shares this allowance with archive metadata.
    pub resident_bytes: u64,
    /// Archive index storage, including the ASB parsing peak.
    pub metadata_bytes: u64,
    /// Total encoded input ceiling. Streaming reserves min(128 KiB, one quarter)
    /// within this ceiling; ordinary resources must fit the remaining capacity.
    pub input_bytes: u64,
    /// Temporary allowance shared by the archive reader and admitted image decodes.
    /// An archive reserves its LZ4 scratch only while reading a compressed entry.
    pub decode_bytes: u64,
}
impl Default for AssetOptions {
    fn default() -> Self {
        Self {
            resident_bytes: if cfg!(any(
                target_os = "windows",
                target_os = "linux",
                target_os = "macos"
            )) {
                512 << 20
            } else {
                256 << 20
            },
            metadata_bytes: 32 << 20,
            input_bytes: 64 << 20,
            decode_bytes: 256 << 20,
        }
    }
}
impl AssetOptions {
    const MAX_REQUESTS: u32 = 32;

    /// Shared limits for Vita export checks and the native player.
    pub fn vita() -> Self {
        Self {
            resident_bytes: 64 << 20,
            input_bytes: 24 << 20,
            decode_bytes: VITA_DECODE_BYTES,
            ..Self::default()
        }
    }

    fn stream_input_bytes(&self) -> u64 {
        (128 << 10).min(self.input_bytes / 4)
    }
    /// Maximum encoded length of an individual non-streamed asset.
    pub fn ordinary_input_bytes(&self) -> u64 {
        self.input_bytes - self.stream_input_bytes()
    }
    fn resident_pools(&self, share_metadata: bool) -> (BudgetPool, BudgetPool) {
        if share_metadata {
            let pool = BudgetPool::with_limits(
                self.resident_bytes.saturating_add(self.metadata_bytes),
                &[(Domain::Archive, self.metadata_bytes)],
            );
            (pool.clone(), pool)
        } else {
            (
                BudgetPool::new(self.metadata_bytes),
                BudgetPool::new(self.resident_bytes),
            )
        }
    }
    fn queue_limits(&self) -> QueueLimits {
        QueueLimits {
            max_requests: Self::MAX_REQUESTS,
            max_bytes: self
                .input_bytes
                .saturating_add(self.decode_bytes)
                .saturating_add(self.resident_bytes)
                .saturating_add(1 << 20),
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct LoadId(u64);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetKind {
    Image,
    Font,
    EffectShader,
    Bytes,
}
/// A submitted decoder owns its input until its terminal result.
#[derive(Default)]
enum Phase {
    #[default]
    Lookup,
    /// The index has been consulted. A miss needs an asynchronous description.
    Describe(Option<AssetInfo>),
    Describing(IoId),
    Read(u32),
    /// The previous attempt could not reserve input. No worker event is owed.
    WaitingForInput(u32),
    Reading(IoId),
    Input(OwnedBytes),
    Image(Box<Artwork>),
    Decoding(WorkId, [u32; 2]),
    Done(Result<ResourceLease, String>),
    Bytes(OwnedBytes),
}

impl Phase {
    /// Active work belongs to a worker until collection. Consumers own terminal results.
    fn needs_submission(&self) -> bool {
        matches!(
            self,
            Self::Lookup
                | Self::Describe(_)
                | Self::Read(_)
                | Self::WaitingForInput(_)
                | Self::Input(_)
                | Self::Image(..)
        )
    }

    fn failed(error: String) -> Self {
        Self::Done(Err(error))
    }

    fn resource_ready(&self) -> bool {
        matches!(self, Self::Done(_))
    }
}

/// Standalone VM loaders own their maintenance call. Loaders installed by
/// the player participate in the host's shared IO and decode turn.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MaintenanceOwner {
    Loader,
    Host,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ImageUse {
    Resident,
    Stage,
    Reload,
}

struct Load {
    source: AssetSource,
    reloadable: bool,
    image_use: ImageUse,
    kind: AssetKind,
    phase: Phase,
}
impl Load {
    fn new(source: AssetSource, kind: AssetKind) -> Self {
        Self {
            source,
            reloadable: true,
            image_use: ImageUse::Resident,
            kind,
            phase: Phase::Lookup,
        }
    }

    fn named(source: String, kind: AssetKind) -> Self {
        Self::new(
            AssetSource {
                key: AssetKey(source),
                version: None,
            },
            kind,
        )
    }

    fn version(&self) -> ResourceVersion {
        ResourceVersion {
            key: self.source.key.clone(),
            version: self.source.version.expect("read returns a fixed version"),
        }
    }
}

type Notify = Arc<Mutex<Arc<dyn Fn() + Send + Sync>>>;

/// Synchronous artwork decoder for offline project inspection only.
/// The byte slice is an admitted input. Charge temporary work to the first
/// pool and return pixels owned by the second. None selects packaged decoding.
pub type SourceImageDecoder = fn(
    &[u8],
    &BudgetPool,
    &BudgetPool,
) -> Result<Option<(reel_ui::resources::ImageDescriptor, OwnedBytes)>, String>;

/// Budgets and resident resources outlive adapter shutdown. Existing leases
/// and streams can still return their reservations after the service closes.
struct AssetStorage {
    prefixed_images: bool,
    source_decoder: Option<SourceImageDecoder>,
    upload_pending: bool,
    options: AssetOptions,
    input: BudgetPool,
    stream_input: BudgetPool,
    output: BudgetPool,
    temporary: BudgetPool,
    io_workspace_bytes: u64,
    origins: origins::Origins,
}

struct Service {
    adapters: Option<Adapters>,
    storage: AssetStorage,
    wake: WakeSignal,
    notify: Notify,
    next: u64,
    loads: Loads,
    streams: stream::Streams,
}

/// Cloneable main-thread handle. Closing it cancels all consumers using this service.
/// Dropping a clone leaves other consumers and their immutable leases alive.
#[derive(Clone)]
pub struct Assets(Rc<RefCell<Service>>);
impl Assets {
    /// Mount browser-supplied resources. Images are ordinary static WebP bytes.
    #[cfg(target_arch = "wasm32")]
    pub fn memory(
        options: AssetOptions,
        files: BTreeMap<String, Arc<[u8]>>,
    ) -> Result<Self, IoError> {
        let input_bytes = options.input_bytes;
        let assets = Self::with_io(options, |limits, wake, _, _| {
            Ok(Box::new(io::MemoryIo::new(
                files,
                input_bytes,
                limits,
                wake,
            )?))
        })?;
        assets.0.borrow_mut().storage.prefixed_images = false;
        Ok(assets)
    }

    /// Open fixed loose resources for this run. File identities use source paths;
    /// preparation reads only requested data. Restart after changing assets.
    pub fn directory(options: AssetOptions, directory: ResourceDirectory) -> Self {
        Self::with_io(options, |limits, wake, _, _| {
            Ok::<_, std::convert::Infallible>(Box::new(DirectoryIo::new(directory, limits, wake)))
        })
        .unwrap()
    }
    /// Open a loose source project for offline inspection. Only requested
    /// images pass through the authoring decoder. Other resources use normal IO.
    pub fn source_directory(
        options: AssetOptions,
        directory: ResourceDirectory,
        decoder: SourceImageDecoder,
    ) -> Self {
        let assets = Self::directory(options, directory);
        assets.0.borrow_mut().storage.source_decoder = Some(decoder);
        assets
    }
    /// Mount only the selected physical files, without a fallback directory.
    pub fn selected(options: AssetOptions, files: BTreeMap<String, PathBuf>) -> Self {
        Self::with_io(options, |limits, wake, _, _| {
            Ok::<_, std::convert::Infallible>(Box::new(DirectoryIo::selected(files, limits, wake)))
        })
        .unwrap()
    }
    /// Mount archives and their optional directory of runtime-ready overrides.
    pub fn packaged(
        options: AssetOptions,
        archives: Archives,
        overlay: Option<ResourceDirectory>,
    ) -> Result<Self, IoError> {
        Self::with_io(options, |limits, wake, temporary, metadata| {
            Ok(Box::new(PackIo::open(
                archives, overlay, temporary, metadata, limits, wake,
            )?))
        })
    }
    /// Attach a platform asset reader to the built-in image decoder. The reader
    /// receives the queue limits, wake signal, temporary and metadata budgets.
    pub fn with_io<E>(
        options: AssetOptions,
        open_io: impl FnOnce(
            QueueLimits,
            WakeSignal,
            &BudgetPool,
            &BudgetPool,
        ) -> Result<Box<dyn AssetIo>, E>,
    ) -> Result<Self, E> {
        Self::open(options, decode::image_workers(), open_io)
    }

    fn open<E>(
        options: AssetOptions,
        image_workers: usize,
        open_io: impl FnOnce(
            QueueLimits,
            WakeSignal,
            &BudgetPool,
            &BudgetPool,
        ) -> Result<Box<dyn AssetIo>, E>,
    ) -> Result<Self, E> {
        let limits = options.queue_limits();
        let notify: Notify = Arc::new(Mutex::new(Arc::new(|| {})));
        let callback = notify.clone();
        let wake = WakeSignal::new(move || {
            let notify = callback.lock().unwrap().clone();
            notify();
        });
        let temporary = BudgetPool::new(options.decode_bytes);
        let (metadata, output) = options.resident_pools(cfg!(target_os = "vita"));
        let io = open_io(limits, wake.clone(), &temporary, &metadata)?;
        let decoder = decode::ImageDecoder::new(limits, wake.clone(), image_workers);
        let storage = AssetStorage {
            prefixed_images: true,
            source_decoder: None,
            upload_pending: false,
            input: BudgetPool::new(options.ordinary_input_bytes()),
            stream_input: BudgetPool::new(options.stream_input_bytes()),
            output,
            origins: origins::Origins::new(),
            io_workspace_bytes: temporary.usage().bytes,
            temporary,
            options,
        };
        Ok(Self(Rc::new(RefCell::new(Service {
            adapters: Some(Adapters::new(io, decoder)),
            storage,
            wake,
            notify,
            next: 0,
            loads: Loads::default(),
            streams: stream::Streams::default(),
        }))))
    }

    pub fn set_waker(&self, notify: Arc<dyn Fn() + Send + Sync>) {
        *self.0.borrow().notify.lock().unwrap() = notify;
    }
    pub(crate) fn worker_limits(&self) -> QueueLimits {
        QueueLimits {
            max_requests: AssetOptions::MAX_REQUESTS,
            max_bytes: self.0.borrow().storage.options.input_bytes,
        }
    }
    /// Advance IO and decode work once before taking a batch of results.
    /// Call again after a wake to collect completions, including cancellations.
    pub fn maintain(&self) {
        let mut service = self.0.borrow_mut();
        service.collect();
        service.submit();
    }

    /// A submitted upload can still free decoded pixels before the next
    /// admission. Only the renderer can renew this wait on the next turn.
    pub(crate) fn wait_for_upload(&self) {
        self.0.borrow_mut().storage.upload_pending = true;
    }

    /// The outer host owns one maintenance turn. Consumers inspect completed
    /// work and queue demand between the two phases. Even an early return from
    /// the host must submit new work before the host can go back to sleep.
    pub(crate) fn run_turn<T>(&self, consume: impl FnOnce() -> T) -> T {
        self.0.borrow_mut().collect();
        let result = consume();
        self.submit_pending();
        result
    }

    /// Start new work issued outside a tick, without spending another worker
    /// slice. A cache hit or local rejection may already have a terminal result.
    pub(crate) fn submit_pending(&self) {
        let mut service = self.0.borrow_mut();
        if service.submit() {
            service.wake.wake();
        }
    }
    /// Whether a maintenance turn can submit work or collect a notification.
    /// Unclaimed terminal results stay available without keeping the service awake.
    /// Keep the accepted IDs and check their results after maintenance. A worker
    /// wake or enough returned input or scratch space can make work runnable.
    pub fn needs_poll(&self) -> bool {
        let service = self.0.borrow();
        service.adapters.is_some()
            && (service.wake.is_pending() || service.loads.can_submit(&service.storage))
    }

    pub(crate) fn resources_ready(&self, mut ids: impl Iterator<Item = LoadId>) -> bool {
        let service = self.0.borrow();
        ids.any(|id| {
            service
                .loads
                .get(&id)
                .is_none_or(|load| load.phase.resource_ready())
        })
    }

    pub fn close(&self) {
        let mut service = self.0.borrow_mut();
        let has_waiters = !service.loads.is_empty();
        service.loads.clear();
        service.storage.origins.clear();
        service.streams.close();
        service.adapters = None;
        if has_waiters {
            service.wake.wake();
        }
    }
    /// Release recent CPU images and expired origin records. Keep current
    /// leases and in-flight requests.
    #[cfg(any(feature = "window", test))]
    pub(crate) fn release_idle(&self) {
        self.0.borrow_mut().storage.origins.release_idle();
    }
    pub(crate) fn remember_stage_image(&self, source: String, lease: ResourceLease) {
        let mut service = self.0.borrow_mut();
        if service.adapters.is_some() {
            let limit = service.storage.options.resident_bytes / 32;
            service
                .storage
                .origins
                .remember_stage_image(source, lease, limit);
        }
    }
    pub(crate) fn take_recent_image(&self, source: &str) -> Option<ResourceLease> {
        self.0
            .borrow_mut()
            .storage
            .origins
            .take_recent_image(source)
    }
    /// Create a media reader using this service's adapters and budgets.
    /// Read/seek may block a decoder worker or native media callback. Its reader
    /// shares the adapter's bounded IO lane and progresses without host polling.
    /// Adapters must provide [`AssetIo::background_reader`].
    pub fn stream(
        &self,
        source: impl Into<String>,
    ) -> Result<(StreamControl, AssetStream), String> {
        let mut service = self.0.borrow_mut();
        let Service {
            adapters,
            streams,
            storage,
            ..
        } = &mut *service;
        let adapters = adapters.as_ref().ok_or("asset service closed")?;
        let chunk = storage
            .options
            .stream_input_bytes()
            .div_ceil(2)
            .min(64 << 10) as u32;
        if chunk == 0 {
            return Err("streaming requires a nonempty reserved input allowance".into());
        }
        streams.create(
            source.into(),
            adapters.io.as_ref(),
            storage.stream_input.clone(),
            chunk,
        )
    }
    /// Queue one asset. A busy service wakes waiting consumers when a request retires.
    /// Rejection leaves no request or terminal result to collect.
    pub fn request(
        &self,
        source: impl Into<String>,
        kind: AssetKind,
    ) -> Result<LoadId, RejectReason> {
        self.enqueue(Load::named(source.into(), kind))
    }
    /// Stage presentation can share an uploaded raster's identity while the
    /// renderer retains its pixels. A miss uses ordinary exact-version recovery.
    pub(crate) fn request_stage_asset(
        &self,
        source: String,
        kind: AssetKind,
    ) -> Result<LoadId, RejectReason> {
        let mut load = Load::named(source, kind);
        if kind == AssetKind::Image {
            load.image_use = ImageUse::Stage;
        }
        self.enqueue(load)
    }
    /// Restore a retained asset from the selected fixed source.
    pub fn request_version(
        &self,
        version: ResourceVersion,
        kind: AssetKind,
    ) -> Result<LoadId, RejectReason> {
        self.enqueue(Load::new(version.into(), kind))
    }
    pub(crate) fn request_pixel_reload(
        &self,
        version: ResourceVersion,
    ) -> Result<LoadId, RejectReason> {
        self.enqueue(Load {
            image_use: ImageUse::Reload,
            ..Load::new(version.into(), AssetKind::Image)
        })
    }
    fn enqueue(&self, load: Load) -> Result<LoadId, RejectReason> {
        self.0.borrow_mut().enqueue(load)
    }
    /// Origin is registered by the producer; keys never imply file provenance.
    pub fn retained_asset(&self, lease: &ResourceLease) -> Option<RetainedAsset> {
        let service = self.0.borrow();
        let kind = service.storage.origins.kind(lease)?;
        Some(RetainedAsset {
            version: lease.version().clone(),
            kind,
        })
    }
    /// Enqueue one plain WebP image supplied by an author or a capture.
    pub fn request_encoded(&self, key: String, bytes: &[u8]) -> Result<LoadId, RejectReason> {
        let mut service = self.0.borrow_mut();
        if service.adapters.is_none() {
            return Err(RejectReason::new(
                RejectCode::Unavailable,
                "asset service closed",
            ));
        }
        if bytes.len() as u64 > service.storage.options.ordinary_input_bytes() {
            return Err(RejectReason::invalid(format!(
                "image {key:?} requires {} input bytes; ordinary input capacity is {} ({} reserved for streaming)",
                bytes.len(),
                service.storage.options.ordinary_input_bytes(),
                service.storage.options.stream_input_bytes()
            )));
        }
        let mut input =
            OwnedBytes::with_capacity(bytes.len(), &service.storage.input, Domain::Archive)?;
        input.append_zeroed(bytes.len()).copy_from_slice(bytes);
        let id = service.enqueue(Load {
            reloadable: false,
            ..Load::new(
                AssetSource {
                    key: AssetKey(key),
                    version: Some(reel_core::identity::ContentVersion([0; 32])),
                },
                AssetKind::Image,
            )
        })?;
        service.loads.get_mut(&id).unwrap().phase = Phase::Input(input);
        Ok(id)
    }
    /// Take one completed image, font or shader lease after [`Self::maintain`].
    /// Returns `None` while pending. Use [`Self::take_bytes`] for raw data.
    pub fn take_ready(&self, id: LoadId) -> Result<Option<ResourceLease>, String> {
        let Some(load) = self.take_resource(id)? else {
            return Ok(None);
        };
        match load.phase {
            Phase::Done(result) => result.map(Some),
            _ => unreachable!(),
        }
    }

    /// Install only after the owner has checked the candidate and device generation.
    pub(crate) fn restore_ready_pixels(
        &self,
        id: LoadId,
        target: &ResourceLease,
    ) -> Result<bool, String> {
        let Some(lease) = self.take_ready(id)? else {
            return Ok(false);
        };
        target
            .restore_pixels(&lease)
            .map_err(|error| format!("restore pixels: {error:?}"))?;
        Ok(true)
    }

    fn take_resource(&self, id: LoadId) -> Result<Option<Load>, String> {
        let mut service = self.0.borrow_mut();
        let Some(load) = service.loads.get(&id) else {
            return Err("asset request no longer active".into());
        };
        if load.kind == AssetKind::Bytes {
            return Err("asset is a raw byte request".into());
        }
        if load.phase.resource_ready() {
            Ok(service.loads.remove(&id))
        } else {
            Ok(None)
        }
    }
    pub(crate) fn pending_image_size(&self, id: LoadId) -> Option<[u32; 2]> {
        let service = self.0.borrow();
        let load = service.loads.get(&id)?;
        match &load.phase {
            Phase::Image(image) => Some(image.layout.logical_size),
            Phase::Decoding(_, size) => Some(*size),
            _ => None,
        }
    }
    /// Take one completed raw byte request after [`Self::maintain`].
    /// Returns `None` while pending without advancing any workers.
    pub fn take_bytes(&self, id: LoadId) -> Result<Option<(ResourceVersion, OwnedBytes)>, String> {
        let mut service = self.0.borrow_mut();
        let Some(load) = service.loads.get(&id) else {
            return Err("asset request no longer active".into());
        };
        if load.kind != AssetKind::Bytes {
            return Err("asset is not a raw byte request".into());
        }
        if !matches!(load.phase, Phase::Bytes(..) | Phase::Done(Err(_))) {
            return Ok(None);
        }
        let load = service.loads.remove(&id).unwrap();
        match load.phase {
            Phase::Bytes(bytes) => Ok(Some((
                ResourceVersion {
                    key: load.source.key,
                    version: load.source.version.expect("read returns a fixed version"),
                },
                bytes,
            ))),
            Phase::Done(Err(error)) => Err(error),
            _ => unreachable!(),
        }
    }
    /// Includes work cancelled by a caller until its terminal event is drained.
    pub fn pending_io(&self) -> bool {
        let service = self.0.borrow();
        service.adapters.as_ref().is_some_and(Adapters::pending)
            || service.storage.input.usage().bytes != 0
            || service.storage.stream_input.usage().bytes != 0
    }
    pub fn cancel(&self, id: LoadId) {
        self.0.borrow_mut().cancel_load(id);
    }
    pub fn output_pool(&self) -> BudgetPool {
        self.0.borrow().storage.output.clone()
    }
    pub fn temporary_pool(&self) -> BudgetPool {
        self.0.borrow().storage.temporary.clone()
    }
}
impl Service {
    // IDs are issued only on acceptance and are never reused.
    fn retired(&self) -> u64 {
        if self.adapters.is_none() {
            u64::MAX
        } else {
            self.next - self.loads.len() as u64
        }
    }

    fn enqueue(&mut self, load: Load) -> Result<LoadId, RejectReason> {
        if self.adapters.is_none() {
            return Err(RejectReason::new(
                RejectCode::Unavailable,
                "asset service closed",
            ));
        }
        let next = self.next.checked_add(1).ok_or_else(|| {
            RejectReason::new(RejectCode::ServiceFault, "asset request identity exhausted")
        })?;
        let id = LoadId(next);
        self.loads.insert(id, load, &self.wake)?;
        self.next = next;
        Ok(id)
    }

    fn cancel_load(&mut self, id: LoadId) {
        let Some(load) = self.loads.remove(&id) else {
            return;
        };
        if let Some(adapters) = &mut self.adapters {
            adapters.cancel(&load.phase);
        }
    }

    fn collect(&mut self) {
        if std::mem::take(&mut self.storage.upload_pending) {
            self.loads.retry();
        }
        let Some(adapters) = &mut self.adapters else {
            return;
        };
        if !self.wake.is_pending() && !adapters.pending() {
            return;
        }
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::AssetPump);
        if self.wake.acknowledge() {
            self.loads.retry();
        }
        if adapters.collect(&mut self.loads, &mut self.storage) {
            self.wake.wake();
        }
    }

    fn submit(&mut self) -> bool {
        if !self.loads.can_submit(&self.storage) {
            return false;
        }
        let Some(adapters) = &mut self.adapters else {
            return false;
        };
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::AssetPump);
        let mut ready = false;
        self.loads.submit(|id, load, admission| {
            ready |= adapters.submit(id, load, &mut self.storage, admission);
        });
        ready
    }
}

impl AssetStorage {
    fn resident_error(&self, kind: &str, requested: u64, message: &str) -> String {
        #[allow(unused_mut)]
        let mut detail = format!(
            "{kind} resident budget: {message}; requested {requested} bytes, resident {} / {} bytes",
            self.output.used(Domain::Image),
            self.output.limit()
        );
        #[cfg(target_os = "vita")]
        {
            use std::fmt::Write;
            let main = vita_native::allocator::main_usage();
            let _ = write!(
                detail,
                ", physical MAIN {} / {} bytes",
                main.committed_bytes, main.capacity_bytes
            );
            if let Ok(free) = vita_native::app::memory::free_memory() {
                let _ = write!(detail, ", kernel MAIN free {} bytes", free.main_bytes);
            }
        }
        detail
    }

    fn decode_bytes(&self) -> u64 {
        self.options.decode_bytes - self.io_workspace_bytes
    }

    fn prepare(&mut self, load: &Load, mut data: OwnedBytes) -> Result<Phase, String> {
        if load.kind == AssetKind::Image {
            if load.reloadable
                && let Some(decode) = self.source_decoder
                && let Some((descriptor, pixels)) =
                    decode(data.as_slice(), &self.temporary, &self.output)?
            {
                let lease = ResourceLease::from_decoded(load.version(), descriptor, pixels)
                    .map_err(|e| format!("source image: {e:?}"))?;
                if load.image_use != ImageUse::Reload {
                    self.origins.remember(load.kind, &lease);
                }
                return Ok(Phase::Done(Ok(lease)));
            }
            return Artwork::open(data, load.reloadable && self.prefixed_images).map(Phase::Image);
        }
        if let Some(lease) = self.origins.shared(load) {
            return Ok(Phase::Done(Ok(lease)));
        }
        let requested = data.capacity() as u64;
        self.origins.make_output_room(&self.output, requested);
        data.transfer_to(&self.output, Domain::Image)
            .map_err(|error| self.resident_error("asset", requested, &error.message))?;
        let resource = match load.kind {
            AssetKind::Font => ResourceData::font(data),
            AssetKind::EffectShader => {
                let (descriptor, raw) = reel_ui::resources::EffectShaderDescriptor::decode_payload(
                    data.as_slice(),
                    data.as_slice().len(),
                )
                .map_err(|e| format!("effect shader: {e}"))?;
                let payload = data.into_slice(raw).map_err(|e| e.reason.message)?;
                ResourceData::effect_shader(descriptor, payload)
            }
            AssetKind::Bytes | AssetKind::Image => unreachable!("not a descriptor-backed blob"),
        };
        let lease = self.origins.publish(load, resource)?;
        Ok(Phase::Done(Ok(lease)))
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.streams.close();
    }
}
