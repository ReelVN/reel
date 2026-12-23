//! Shared author-resource IO and decoding. Adapters own platform work; consumers own waits.
mod atlas;
mod data;
mod decode;
mod driver;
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

use hashbrown::HashMap;
pub use io::{ArchiveOverlay, DirectoryIo, PackIo};
use reel_core::{
    budget::{BudgetCategory, BudgetGroup, BudgetPool, COMPLETION_BYTES, OwnedBytes, QueueLimits},
    identity::{AssetKey, AssetSource, IoId, ResourceVersion, Scope, WorkId},
    io::{AssetInfo, AssetIo, DescribeRequest, IoError, IoEvent, IoPayload, ReadRequest},
    result::{RejectCode, RejectReason, Terminal},
    wake::WakeSignal,
};
use reel_core::{
    prepared_image::TileEncoding, prepared_raster::RasterHeader, texture::TextureHeader,
};
use reel_package::resource_target::ResourceDirectory;
use reel_ui::{
    frame::{RetainedAsset, RetainedAssetKind},
    resources::{OwnedResource, ResourceLease},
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
    /// Shared descriptor and archive metadata ceiling, including the archive parsing peak.
    /// The default 32 MiB is a limit; mounts reserve their actual capacities.
    pub metadata_bytes: u64,
    /// Total encoded input ceiling. Streaming reserves min(128 KiB, one quarter)
    /// within this ceiling; ordinary resources must fit the remaining capacity.
    pub input_bytes: u64,
    /// Temporary allowance shared by the archive reader and admitted image decodes.
    /// Compressed archives retain a fixed workspace; decode jobs share the remainder.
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

    fn stream_input_bytes(&self) -> u64 {
        (128 << 10).min(self.input_bytes / 4)
    }
    /// Maximum encoded length of an individual non-streamed asset.
    pub fn ordinary_input_bytes(&self) -> u64 {
        self.input_bytes - self.stream_input_bytes()
    }
    fn resident_pools(&self, share_metadata: bool) -> (BudgetPool, BudgetPool) {
        let limits = |max_bytes| QueueLimits {
            max_requests: u32::MAX,
            max_bytes,
        };
        if share_metadata {
            let combined = self.resident_bytes.saturating_add(self.metadata_bytes);
            let group = BudgetGroup::new(combined);
            (
                group.pool(BudgetCategory::Metadata, limits(self.metadata_bytes)),
                group.pool(BudgetCategory::CpuOutput, limits(combined)),
            )
        } else {
            (
                BudgetPool::new(BudgetCategory::Metadata, limits(self.metadata_bytes)),
                BudgetPool::new(BudgetCategory::CpuOutput, limits(self.resident_bytes)),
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct LoadId(u64);
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetKind {
    Image,
    Font,
    EffectShader,
    Bytes,
}
/// A submitted image job owns its input. A probe returns the original
/// allocation alongside the plan for the next admission.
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
    Image(OwnedBytes, ImageStep),
    Probing(WorkId),
    Decoding(WorkId, [u32; 2]),
    /// The consumer must still confirm that this version is needed.
    Reloaded(OwnedResource),
    Done(Result<ResourceLease, String>),
    Bytes(Arc<OwnedBytes>),
    ImageManifest(reel_core::prepared_image::PreparedImage),
    AtlasResolve(atlas::ViewRequest),
    AtlasWait(atlas::ViewRequest),
}

impl Phase {
    /// A worker owns each active ticket until collection. Terminal results
    /// belong to their consumers and need no submission work either.
    fn needs_submission(&self) -> bool {
        matches!(
            self,
            Self::Lookup
                | Self::Describe(_)
                | Self::Read(_)
                | Self::WaitingForInput(_)
                | Self::Input(_)
                | Self::Image(..)
                | Self::AtlasResolve(_)
                | Self::AtlasWait(_)
        )
    }

    fn failed(error: String) -> Self {
        Self::Done(Err(error))
    }

    fn resource_ready(&self) -> bool {
        matches!(
            self,
            Self::Done(_) | Self::ImageManifest(_) | Self::Reloaded(_)
        )
    }
}

#[derive(Clone, Copy)]
enum ImageStep {
    Probe,
    Decode(DecodePlan),
    /// The output pool already owns the complete prepared allocation.
    Transferred(PreparedPixels),
}

#[derive(Clone, Copy, Debug)]
struct DecodePlan {
    size: [u32; 2],
    output: u64,
    workspace: Workspace,
}

#[derive(Clone, Copy, Debug)]
enum Workspace {
    /// Share the temporary pool with other bounded image jobs.
    Bounded {
        temporary: u64,
        with_png_helper: Option<u64>,
    },
    /// Check the minimum, then reserve the full decoder allowance.
    Exclusive(u64),
    /// A prepared payload needs no scratch and may transfer its input allocation.
    Prepared(PreparedPixels),
}

/// Stage images can resolve to a tile manifest instead of a resource lease.
pub(crate) enum LoadedAsset {
    Lease(ResourceLease),
    Tiled(reel_core::prepared_image::PreparedImage),
}

/// Bound to one mounted asset service and retained only by current tile demand.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TilePlan {
    pub(crate) resident_bytes: u64,
    indexed: Option<AssetInfo>,
}

#[derive(Clone, Copy, Debug)]
enum PreparedPixels {
    Raster(RasterHeader),
    Texture(TextureHeader),
}
impl PreparedPixels {
    fn parse(bytes: &[u8]) -> Option<Result<Self, String>> {
        if bytes.starts_with(RasterHeader::MAGIC) {
            return Some(
                RasterHeader::parse(bytes)
                    .map(|(header, _)| Self::Raster(header))
                    .ok_or_else(|| "invalid prepared raster dimensions or payload".into()),
            );
        }
        if bytes.starts_with(TextureHeader::MAGIC) {
            return Some(
                TextureHeader::parse(bytes)
                    .map(|(header, _)| Self::Texture(header))
                    .map_err(|error| error.to_string()),
            );
        }
        None
    }

    fn size(self) -> [u32; 2] {
        match self {
            Self::Raster(header) => header.size(),
            Self::Texture(header) => header.descriptor().layout.logical_size,
        }
    }

    fn header_len(self) -> usize {
        match self {
            Self::Raster(_) => RasterHeader::LEN,
            Self::Texture(_) => TextureHeader::LEN,
        }
    }

    fn payload_len(self) -> u64 {
        match self {
            Self::Raster(header) => header.byte_len(),
            Self::Texture(header) => header.payload_len(),
        }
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

/// Budgets and resident resources outlive adapter shutdown. Existing leases
/// and streams can still return their reservations after the service closes.
struct AssetStorage {
    options: AssetOptions,
    input: BudgetPool,
    stream_input: BudgetPool,
    output: BudgetPool,
    metadata: BudgetPool,
    temporary: BudgetPool,
    io_workspace_bytes: u64,
    completion: BudgetPool,
    origins: origins::Origins,
}

struct Service {
    adapters: Option<Adapters>,
    storage: AssetStorage,
    wake: WakeSignal,
    notify: Notify,
    next: u64,
    loads: Loads,
    atlas_pages: atlas::Pages,
    streams: stream::Streams,
    #[cfg(test)]
    pumps: usize,
}

/// Cloneable main-thread handle. Closing it cancels all consumers using this service.
/// Dropping a clone leaves other consumers and their immutable leases alive.
#[derive(Clone)]
pub struct Assets(Rc<RefCell<Service>>);
impl Assets {
    /// Mount browser-supplied resource bytes under their ordinary logical paths.
    #[cfg(target_arch = "wasm32")]
    pub fn memory(
        options: AssetOptions,
        files: BTreeMap<String, Arc<[u8]>>,
    ) -> Result<Self, IoError> {
        let input_bytes = options.input_bytes;
        Self::with_io(options, |limits, wake, _, _| {
            Ok(Box::new(io::MemoryIo::new(
                files,
                input_bytes,
                limits,
                wake,
            )?))
        })
    }

    /// Open fixed loose resources for this run. File identities use source paths;
    /// preparation reads only requested data. Restart after changing assets.
    pub fn directory(options: AssetOptions, directory: ResourceDirectory) -> Self {
        Self::directory_with_prepared(options, directory, BTreeMap::new())
    }
    pub(crate) fn directory_with_prepared(
        options: AssetOptions,
        directory: ResourceDirectory,
        files: BTreeMap<String, PathBuf>,
    ) -> Self {
        Self::with_io(options, |limits, wake, _, _| {
            Ok::<_, std::convert::Infallible>(Box::new(DirectoryIo::new(
                directory, files, limits, wake,
            )))
        })
        .unwrap()
    }
    /// Mount only the selected physical files, without a fallback directory.
    pub fn selected(options: AssetOptions, files: BTreeMap<String, PathBuf>) -> Self {
        Self::with_io(options, |limits, wake, _, _| {
            Ok::<_, std::convert::Infallible>(Box::new(DirectoryIo::selected(files, limits, wake)))
        })
        .unwrap()
    }
    /// Mount archives and their optional loose directory or prepared selection.
    pub fn packaged(
        options: AssetOptions,
        paths: impl IntoIterator<Item = PathBuf>,
        overlay: ArchiveOverlay,
    ) -> Result<Self, IoError> {
        Self::with_io(options, |limits, wake, temporary, metadata| {
            Ok(Box::new(PackIo::open(
                paths, overlay, temporary, metadata, limits, wake,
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
        Self::open(options, decode::host_threads(), open_io)
    }

    fn open<E>(
        options: AssetOptions,
        threads: usize,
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
        let temporary = BudgetPool::new(
            BudgetCategory::Temporary,
            QueueLimits {
                max_requests: u32::MAX,
                max_bytes: options.decode_bytes,
            },
        );
        let (metadata, output) = options.resident_pools(cfg!(target_os = "vita"));
        let io = open_io(limits, wake.clone(), &temporary, &metadata)?;
        let decoder = decode::ImageDecoder::new(limits, wake.clone(), threads);
        let input_group = BudgetGroup::new(options.input_bytes);
        let input_pool = |bytes| {
            input_group.pool(
                BudgetCategory::CpuInput,
                QueueLimits {
                    max_requests: u32::MAX,
                    max_bytes: bytes,
                },
            )
        };
        let storage = AssetStorage {
            input: input_pool(options.ordinary_input_bytes()),
            stream_input: input_pool(options.stream_input_bytes()),
            output,
            origins: origins::Origins::new(metadata.clone()),
            metadata,
            io_workspace_bytes: temporary.usage().bytes,
            temporary,
            completion: BudgetPool::new(
                BudgetCategory::Completion,
                QueueLimits {
                    max_requests: u32::MAX,
                    max_bytes: 1 << 20,
                },
            ),
            options,
        };
        Ok(Self(Rc::new(RefCell::new(Service {
            adapters: Some(Adapters::new(io, decoder)),
            storage,
            wake,
            notify,
            next: 0,
            loads: Loads::default(),
            atlas_pages: atlas::Pages::default(),
            streams: stream::Streams::default(),
            #[cfg(test)]
            pumps: 0,
        }))))
    }

    pub fn set_waker(&self, notify: Arc<dyn Fn() + Send + Sync>) {
        *self.0.borrow().notify.lock().unwrap() = notify;
    }
    pub(crate) fn wake_signal(&self) -> WakeSignal {
        self.0.borrow().wake.clone()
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
        service.atlas_pages.clear();
        service.storage.origins.clear();
        service.streams.close();
        service.adapters = None;
        if has_waiters {
            service.wake.wake();
        }
    }
    /// Release recent CPU images and expired origin records. Keep current
    /// leases, atlas subscriptions and in-flight requests.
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
    /// Creation admits one 512-byte completion ticket, reused until cancellation
    /// or reader drop; insufficient completion capacity rejects creation.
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
            storage.completion.clone(),
            storage.metadata.clone(),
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
    /// Estimate the allocation for viewport admission without performing IO.
    /// Indexed textures transfer the full file, including the header, into the
    /// resident pool. Loose files have no layout until read, so use RGBA as an
    /// estimate. The actual header and reservations govern final admission.
    pub(crate) fn plan_tile(
        &self,
        source: &str,
        encoding: TileEncoding,
        [width, height]: [u32; 2],
    ) -> TilePlan {
        let service = self.0.borrow();
        let indexed = service.adapters.as_ref().and_then(|adapters| {
            let mut info = adapters.io.indexed_info(&AssetSource {
                key: AssetKey(source.to_owned()),
                version: None,
            })?;
            // Tile planning and admission only consume the length and version.
            info.media_type = None;
            Some(info)
        });
        let rgba = u64::from(width) * u64::from(height) * 4;
        let resident_bytes = match encoding {
            TileEncoding::Png => rgba,
            TileEncoding::ReelTexture => indexed
                .as_ref()
                .and_then(|info| info.length)
                .unwrap_or(rgba + TextureHeader::LEN as u64),
        };
        TilePlan {
            resident_bytes,
            indexed,
        }
    }
    pub(crate) fn request_tile(
        &self,
        source: String,
        plan: &TilePlan,
    ) -> Result<LoadId, RejectReason> {
        let mut load = Load::named(source, AssetKind::Image);
        load.phase = Phase::Describe(plan.indexed.clone());
        self.enqueue(load)
    }
    /// Return only the demand still missing from the output pool. An admitted
    /// decode already owns its output ticket even while the worker is running.
    pub(crate) fn unreserved_tile_bytes(&self, id: LoadId, plan: &TilePlan) -> u64 {
        let service = self.0.borrow();
        let Some(load) = service.loads.get(&id) else {
            return 0;
        };
        match load.phase {
            Phase::Image(_, ImageStep::Transferred(_))
            | Phase::Decoding(..)
            | Phase::Done(Ok(_)) => 0,
            Phase::Image(_, ImageStep::Decode(decode)) => decode.output,
            _ => plan.resident_bytes,
        }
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
        let kind = service.storage.origins.kind(lease.handle())?;
        Some(RetainedAsset {
            version: lease.version().clone(),
            kind,
        })
    }
    /// Encoded immutable author images use the same probe/decode/resident budgets as assets.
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
        let ticket = service.storage.input.reserve(bytes.len() as u64)?;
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
        // Both input and request metadata are admitted before copying the payload.
        let input = OwnedBytes::new(bytes.to_vec(), ticket).expect("exact-length encoded input");
        service.loads.get_mut(&id).unwrap().phase = Phase::Input(input);
        Ok(id)
    }
    /// Take one completed image, font or shader lease after [`Self::maintain`].
    /// Returns `None` while pending. A tiled image requires the stage image
    /// service and produces a terminal error here. Use [`Self::take_bytes`] for raw data.
    pub fn take_ready(&self, id: LoadId) -> Result<Option<ResourceLease>, String> {
        match self.take_asset(id)? {
            Some(LoadedAsset::Lease(lease)) => Ok(Some(lease)),
            Some(LoadedAsset::Tiled(_)) => {
                Err("a tiled image must be loaded through the stage image service".into())
            }
            None => Ok(None),
        }
    }
    /// Take a resource or a content-identified tile manifest after maintain.
    pub(crate) fn take_asset(&self, id: LoadId) -> Result<Option<LoadedAsset>, String> {
        let Some(load) = self.take_resource(id)? else {
            return Ok(None);
        };
        match load.phase {
            Phase::Done(result) => result.map(|lease| Some(LoadedAsset::Lease(lease))),
            Phase::ImageManifest(manifest) => Ok(Some(LoadedAsset::Tiled(manifest))),
            Phase::Reloaded(_) => Err("a reload requires an existing image lease".into()),
            _ => unreachable!(),
        }
    }

    /// Install only after the owner has checked the candidate and device generation.
    pub(crate) fn restore_ready_pixels(
        &self,
        id: LoadId,
        target: &ResourceLease,
    ) -> Result<bool, String> {
        let Some(load) = self.take_resource(id)? else {
            return Ok(false);
        };
        let restored = match load.phase {
            Phase::Done(result) => target.restore_pixels(&result?),
            Phase::Reloaded(resource) => {
                let version = ResourceVersion {
                    key: load.source.key,
                    version: load
                        .source
                        .version
                        .expect("pixel reload has a fixed version"),
                };
                target.restore_owned_pixels(&version, resource)
            }
            Phase::ImageManifest(_) => return Err("a tiled image has no standalone pixels".into()),
            _ => unreachable!(),
        };
        restored.map_err(|error| format!("restore pixels: {error:?}"))?;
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
        let size = match load.phase {
            Phase::Image(_, step) => step.size()?,
            Phase::Decoding(_, size) => size,
            _ => return None,
        };
        (size != [0; 2]).then_some(size)
    }
    /// Take one completed raw byte request after [`Self::maintain`].
    /// Returns `None` while pending without advancing any workers.
    pub fn take_bytes(
        &self,
        id: LoadId,
    ) -> Result<Option<(ResourceVersion, Arc<OwnedBytes>)>, String> {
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
    /// Includes cancelled IO whose owned buffers/completions have not returned yet.
    pub fn pending_io(&self) -> bool {
        let service = self.0.borrow();
        service.storage.completion.usage().tickets != 0
            || service.storage.input.usage().tickets != 0
            || service.storage.stream_input.usage().tickets != 0
    }
    pub fn cancel(&self, id: LoadId) {
        self.0.borrow_mut().cancel_load(id);
    }
    pub fn output_pool(&self) -> BudgetPool {
        self.0.borrow().storage.output.clone()
    }
    pub(crate) fn resident_available(&self) -> u64 {
        self.0.borrow().storage.output.available_bytes()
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
        self.loads.insert(id, load, &mut self.storage, &self.wake)?;
        self.next = next;
        Ok(id)
    }

    fn cancel_load(&mut self, id: LoadId) {
        let Some(load) = self.loads.remove(&id) else {
            return;
        };
        if let Phase::AtlasWait(view) = &load.phase {
            self.release_atlas(&view.manifest.page);
        } else if let Some(adapters) = &mut self.adapters {
            adapters.cancel(&load.phase);
        }
    }

    fn collect(&mut self) {
        let Some(adapters) = &mut self.adapters else {
            return;
        };
        // Cancelled requests keep their completion tickets until workers drain.
        // Their cleanup remains live even after the last consumer was removed.
        if !self.wake.is_pending() && self.storage.completion.usage().tickets == 0 {
            return;
        }
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::AssetPump);
        #[cfg(test)]
        {
            self.pumps += 1;
        }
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
        let mut has_atlas = false;
        self.loads.submit(|id, load, admission| {
            ready |= adapters.submit(id, load, &mut self.storage, admission);
            has_atlas |= matches!(load.phase, Phase::AtlasResolve(_) | Phase::AtlasWait(_));
        });
        if has_atlas {
            self.advance_atlases();
        }
        ready
    }
}

impl AssetStorage {
    fn resident_error(&self, kind: &str, requested: u64, message: &str) -> String {
        let output = self.output.snapshot();
        let mut detail = format!(
            "{kind} resident budget: {message}; requested {requested} bytes, resident {} / {} bytes",
            output.usage.bytes, output.limits.max_bytes
        );
        if let Some((limit, usage)) = output.group {
            use std::fmt::Write;
            let _ = write!(
                detail,
                ", resident and metadata {} / {limit} bytes",
                usage.bytes
            );
        }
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
            let bytes = data.as_slice();
            if reel_core::prepared_atlas::PreparedAtlasView::recognizes(bytes) {
                return atlas::ViewRequest::decode(bytes, self).map(Phase::AtlasResolve);
            }
            if bytes.starts_with(reel_core::prepared_image::PreparedImage::MAGIC) {
                return reel_core::prepared_image::PreparedImage::decode(bytes)
                    .map(Phase::ImageManifest)
                    .map_err(str::to_owned);
            }
            let step = ImageStep::inspect(bytes, self.decode_bytes())?;
            return Ok(Phase::Image(data, step));
        }
        if let Some(lease) = self.origins.shared(load) {
            return Ok(Phase::Done(Ok(lease)));
        }
        let requested = data.ticket().bytes();
        self.origins.make_output_room(&self.output, requested);
        data.transfer_to(&self.output)
            .map_err(|error| self.resident_error("asset", requested, &error.message))?;
        self.origins
            .make_metadata_room(OwnedResource::BLOB_METADATA_BYTES);
        let resource = match load.kind {
            AssetKind::Font => OwnedResource::font(&self.metadata, data),
            AssetKind::EffectShader => {
                let (descriptor, raw) = reel_ui::resources::EffectShaderDescriptor::decode_payload(
                    data.as_slice(),
                    data.as_slice().len(),
                )
                .map_err(|e| format!("effect shader: {e}"))?;
                let payload = data.into_slice(raw).map_err(|e| e.reason.message)?;
                OwnedResource::effect_shader(&self.metadata, descriptor, payload)
            }
            AssetKind::Bytes | AssetKind::Image => unreachable!("not a descriptor-backed blob"),
        }
        .map_err(|e| format!("asset payload: {e:?}"))?;
        let lease = self.origins.publish(load, resource.prepare())?;
        Ok(Phase::Done(Ok(lease)))
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        self.streams.close();
    }
}
