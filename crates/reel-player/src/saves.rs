//! Process-owned save IO. Storage workers never receive a VM or native device.
use crate::aside_session::AsideSessionUi;
use crate::assets::worker::Worker;
use reel_core::{budget::QueueLimits, identity::Priority, wake::WakeSignal};
use reel_engine::aside::saves::{SaveRequestId, SaveSlot};
use reel_engine::aside::{
    checkpoint::{
        CapturedCheckpoint, CheckpointCapture, CheckpointError, CheckpointLoad, CheckpointRecord,
    },
    data::DataDocument,
    saves::SaveRequest,
};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{SystemTime, UNIX_EPOCH};
use std::{
    fs,
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};
#[cfg(target_arch = "wasm32")]
use web_time::{SystemTime, UNIX_EPOCH};

pub(crate) struct Capture {
    driver: Option<Box<AsideSessionUi>>,
    cursor: Option<Box<CheckpointCapture>>,
    pub bytes: u64,
}
impl Capture {
    pub fn new(driver: &mut Option<Box<AsideSessionUi>>) -> Result<Self, CheckpointError> {
        // Leave the live session with its owner until capture admission succeeds.
        let cursor = driver.as_mut().unwrap().checkpoint_begin()?;
        Ok(Self {
            driver: driver.take(),
            cursor: Some(Box::new(cursor)),
            bytes: 0,
        })
    }
    pub fn owner(&self) -> &AsideSessionUi {
        self.driver.as_ref().unwrap()
    }
    pub fn cancel(mut self) -> Box<AsideSessionUi> {
        let mut driver = self.driver.take().unwrap();
        if let Some(cursor) = self.cursor.take() {
            let _ = cursor.cancel(driver.adapter_mut());
        }
        driver
    }
    pub fn step(&mut self, work: u32) -> Result<bool, CheckpointError> {
        let cursor = self.cursor.as_mut().unwrap();
        let complete = self
            .driver
            .as_mut()
            .unwrap()
            .checkpoint_step(cursor, work)?;
        self.bytes = cursor.retained_bytes();
        Ok(complete)
    }
    pub fn finish(
        mut self,
    ) -> (
        Box<AsideSessionUi>,
        Result<CapturedCheckpoint, CheckpointError>,
    ) {
        let mut driver = self.driver.take().unwrap();
        let checkpoint = self.cursor.take().unwrap().finish(driver.adapter_mut());
        (driver, checkpoint)
    }
}
impl Drop for Capture {
    fn drop(&mut self) {
        if let (Some(cursor), Some(driver)) = (self.cursor.take(), self.driver.as_mut()) {
            let _ = cursor.cancel(driver.adapter_mut());
        }
    }
}

/// Storage is injected independently of the window and audio backend.
pub struct RuntimeSaves {
    pub(crate) service: SaveService,
    pub(crate) max_snapshot_bytes: u64,
    pub(crate) pending: Option<SaveRequest>,
    pub(crate) captured: Option<CapturedCheckpoint>,
    pub(crate) restore: Option<CheckpointLoad>,
    pub(crate) candidate: Option<Candidate>,
    pub(crate) next_epoch: u64,
    pub(crate) history: crate::story_runtime::history::HistoryWindow,
}
impl RuntimeSaves {
    pub fn new(service: SaveService, max_snapshot_bytes: u64) -> Self {
        Self {
            service,
            max_snapshot_bytes,
            pending: None,
            captured: None,
            restore: None,
            candidate: None,
            next_epoch: 0,
            history: Default::default(),
        }
    }
    pub fn busy(&self) -> bool {
        self.pending.is_some()
            || self.restore.is_some()
            || self.candidate.is_some()
            || !self.service.is_idle()
    }

    pub(crate) fn needs_local_progress(&self, queued_request: bool) -> bool {
        self.restore.is_some()
            || self.candidate.is_some()
            || ((self.pending.is_some() || queued_request) && self.service.is_idle())
    }
}
pub(crate) struct Candidate {
    pub driver: Box<AsideSessionUi>,
    pub bridge: reel_ui::bridge::PresentationBridge,
    pub root: reel_ui::core::WidgetId,
}
impl Candidate {
    pub fn new(driver: AsideSessionUi) -> Result<Self, Box<dyn std::error::Error>> {
        use reel_ui::{
            app::{RenderRoot, RenderRootOptions, WindowSizePolicy},
            core::Widget,
            dpi::PhysicalSize,
        };
        let widget = driver.widget().prepare();
        let root = widget.id();
        let [width, height] = driver
            .adapter()
            .game_settings()
            .canvas_size
            .unwrap_or([1280, 720]);
        let tree = RenderRoot::new(
            widget,
            |_| {},
            RenderRootOptions {
                default_properties: Arc::new(Default::default()),
                use_system_fonts: false,
                size_policy: WindowSizePolicy::User,
                size: PhysicalSize::new(width, height),
                scale_factor: 1.,
                default_font: None,
            },
        );
        let bridge = reel_ui::bridge::PresentationBridge::new(
            tree,
            reel_core::identity::SurfaceEpoch(1),
            reel_ui::bridge::BridgeLimits {
                geometry: reel_ui::app::GeometryLimits { max_bytes: 8 << 20 },
                max_candidates: 1,
                max_bridge_bytes: 1 << 20,
                max_snapshot_bytes: 8 << 20,
            },
        )
        .map_err(|error| format!("restored stage layout: {error:?}"))?;
        Ok(Self {
            driver: Box::new(driver),
            bridge,
            root,
        })
    }
}

pub type StorageError = Box<dyn std::error::Error + Send + Sync>;

/// Storage implementations run on the worker. A successful write has published
/// the whole slot; errors before publication preserve the preceding slot.
pub trait SaveStorage: Send + Sync + 'static {
    fn write(
        &self,
        slot: SaveSlot,
        checkpoint: &CheckpointRecord,
        thumbnail: Option<&[u8]>,
    ) -> Result<(), StorageError>;
    fn thumbnail(&self, slot: &str) -> Result<Option<Vec<u8>>, StorageError>;
    fn read(&self, slot: &str) -> Result<CheckpointRecord, StorageError>;
    /// Copy a committed slot to `destination`, preserving its checkpoint, title,
    /// timestamp and thumbnail. Publish replacements atomically. Equal identifiers
    /// validate the source and succeed without writing; a missing source fails.
    fn copy(&self, source: &str, destination: &str) -> Result<(), StorageError>;
    fn delete(&self, slot: &str) -> Result<(), StorageError>;
    fn list(&self) -> Result<Vec<SaveSlot>, StorageError>;
    fn write_data(&self, key: &str, data: &DataDocument) -> Result<(), StorageError>;
    fn read_data(&self, key: &str) -> Result<Option<DataDocument>, StorageError>;
    fn delete_data(&self, key: &str) -> Result<(), StorageError>;
}

/// Bounded save and system record format shared by native and browser storage.
/// The host publishes each successfully encoded record in one atomic operation.
pub struct SaveCodec {
    max_snapshot_bytes: u64,
}

impl SaveCodec {
    /// Bound uncompressed records, metadata and attachments.
    pub fn new(max_snapshot_bytes: u64) -> Self {
        Self { max_snapshot_bytes }
    }

    fn write_slot_header(&self, file: &mut dyn Write, id: &str, slot: &SaveSlot) -> io::Result<()> {
        let metadata = (id, &slot.title, slot.saved_at);
        let len = postcard::experimental::serialized_size(&metadata).map_err(io::Error::other)?;
        if len as u64 > self.max_snapshot_bytes {
            return Err(io::Error::other("slot metadata exceeds storage budget"));
        }
        let metadata = postcard::to_allocvec(&metadata).map_err(io::Error::other)?;
        file.write_all(b"REELSLOT")?;
        file.write_all(&(len as u64).to_le_bytes())?;
        file.write_all(&metadata)
    }
    fn metadata(
        &self,
        file: &mut (impl Read + Seek),
    ) -> Result<(SaveSlot, Option<Range<u64>>), StorageError> {
        let mut magic = [0; 8];
        file.read_exact(&mut magic)?;
        if &magic != b"REELSLOT" {
            return Err("unsupported slot format".into());
        }
        let mut len = [0; 8];
        file.read_exact(&mut len)?;
        let len = u64::from_le_bytes(len);
        if len > self.max_snapshot_bytes {
            return Err("slot metadata exceeds storage budget".into());
        }
        let mut bytes = Vec::new();
        file.take(len).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != len {
            return Err("truncated slot metadata".into());
        }
        let ((id, title, saved_at), tail) = postcard::take_from_bytes(&bytes)?;
        if !tail.is_empty() {
            return Err("trailing slot metadata".into());
        }
        let thumbnail = self.thumbnail_range(file)?;
        let slot = SaveSlot {
            id,
            title,
            saved_at,
            has_thumbnail: thumbnail.is_some(),
        };
        Ok((slot, thumbnail))
    }
    // An optional indexed attachment follows the gzip stream. Listing only reads
    // metadata and this fixed-size footer; loading the checkpoint never reads PNG data.
    fn thumbnail_range(
        &self,
        file: &mut (impl Read + Seek),
    ) -> Result<Option<Range<u64>>, StorageError> {
        let position = file.stream_position()?;
        let footer = file.seek(SeekFrom::End(-16))?;
        let mut index = [0; 16];
        file.read_exact(&mut index)?;
        file.seek(SeekFrom::Start(position))?;
        if &index[8..] != b"REELTHMB" {
            return Ok(None);
        }
        let len = u64::from_le_bytes(index[..8].try_into().unwrap());
        if len > self.max_snapshot_bytes {
            return Err("thumbnail exceeds storage budget".into());
        }
        let start = footer
            .checked_sub(len)
            .filter(|start| *start >= position)
            .ok_or("invalid thumbnail range")?;
        Ok(Some(start..footer))
    }

    // Verify the gzip length and CRC before publishing a replacement. Forward
    // the original bytes in one pass, without materializing or re-encoding the
    // checkpoint. The optional thumbnail and footer follow the gzip member.
    fn copy_payload(
        &self,
        input: &mut (impl Read + Seek),
        output: &mut dyn Write,
        thumbnail: Option<Range<u64>>,
    ) -> io::Result<()> {
        let mut verifier = flate2::write::GzDecoder::new(LimitedWriter {
            inner: io::sink(),
            remaining: self.max_snapshot_bytes,
        });
        let end = match &thumbnail {
            Some(range) => range.start,
            None => {
                let position = input.stream_position()?;
                let end = input.seek(SeekFrom::End(0))?;
                input.seek(SeekFrom::Start(position))?;
                end
            }
        };
        let mut remaining = end
            .checked_sub(input.stream_position()?)
            .ok_or_else(|| io::Error::other("truncated checkpoint"))?;
        let mut buffer = [0; 8192];
        while remaining > 0 {
            let len = remaining.min(buffer.len() as u64) as usize;
            input.read_exact(&mut buffer[..len])?;
            verifier.write_all(&buffer[..len])?;
            output.write_all(&buffer[..len])?;
            remaining -= len as u64;
        }
        if verifier.finish()?.remaining == self.max_snapshot_bytes {
            return Err(io::Error::other("empty checkpoint"));
        }
        if let Some(range) = thumbnail {
            let expected = range.end - range.start + 16;
            if io::copy(input, output)? != expected {
                return Err(io::Error::other("invalid thumbnail length"));
            }
        }
        Ok(())
    }

    /// Read the slot identity and attachment flag without decoding the checkpoint.
    pub fn slot(&self, file: &mut (impl Read + Seek)) -> Result<SaveSlot, StorageError> {
        self.metadata(file).map(|(slot, _)| slot)
    }

    /// Validate the existing slot and copy its payload without rebuilding the checkpoint.
    /// Equal identifiers verify the source without writing any output.
    pub fn copy(
        &self,
        input: &mut (impl Read + Seek),
        output: &mut dyn Write,
        source: &str,
        destination: &str,
    ) -> Result<(), StorageError> {
        let (slot, thumbnail) = self.metadata(input)?;
        if slot.id != source {
            return Err("slot identity mismatch".into());
        }
        if source == destination {
            self.copy_payload(input, &mut io::sink(), thumbnail)?;
        } else {
            self.write_slot_header(output, destination, &slot)?;
            self.copy_payload(input, output, thumbnail)?;
        }
        Ok(())
    }

    /// Encode one named data record with the system data header.
    pub fn write_data(&self, file: &mut dyn Write, data: &DataDocument) -> io::Result<()> {
        file.write_all(b"REELDATA\x01")?;
        let compressed = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut writer = LimitedWriter {
            inner: BufWriter::new(compressed),
            remaining: self.max_snapshot_bytes,
        };
        data.write_to(&mut writer).map_err(io::Error::other)?;
        writer
            .inner
            .into_inner()
            .map_err(|e| e.into_error())?
            .finish()?;
        Ok(())
    }

    /// Decode one system record and check its retained memory cost.
    pub fn read_data(&self, file: &mut impl Read) -> Result<DataDocument, StorageError> {
        let mut magic = [0; 9];
        file.read_exact(&mut magic)?;
        if &magic != b"REELDATA\x01" {
            return Err("unsupported system record format".into());
        }
        let mut bytes = Vec::new();
        flate2::read::GzDecoder::new(file)
            .take(self.max_snapshot_bytes.saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > self.max_snapshot_bytes {
            return Err("system record exceeds storage budget".into());
        }
        let data = DataDocument::decode(&bytes)?;
        if data.retained_bytes() > self.max_snapshot_bytes {
            return Err("system data exceeds storage budget".into());
        }
        Ok(data)
    }

    /// Encode the slot header, checkpoint and optional PNG attachment.
    pub fn write(
        &self,
        file: &mut dyn Write,
        slot: &SaveSlot,
        checkpoint: &CheckpointRecord,
        thumbnail: Option<&[u8]>,
    ) -> io::Result<()> {
        if thumbnail.is_some_and(|bytes| !bytes.starts_with(b"\x89PNG\r\n\x1a\n")) {
            return Err(io::Error::other("save thumbnail requires PNG data"));
        }
        let thumbnail = thumbnail.unwrap_or_default();
        if thumbnail.len() as u64 > self.max_snapshot_bytes {
            return Err(io::Error::other("thumbnail exceeds storage budget"));
        }
        self.write_slot_header(file, &slot.id, slot)?;
        let compressed = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut writer = LimitedWriter {
            // Postcard emits small scalar writes. Batch those before compression,
            // while charging the original uncompressed byte limit.
            inner: BufWriter::new(compressed),
            remaining: self.max_snapshot_bytes,
        };
        checkpoint.write_to(&mut writer).map_err(io::Error::other)?;
        let file = writer
            .inner
            .into_inner()
            .map_err(|e| e.into_error())?
            .finish()?;
        if !thumbnail.is_empty() {
            file.write_all(thumbnail)?;
            file.write_all(&(thumbnail.len() as u64).to_le_bytes())?;
            file.write_all(b"REELTHMB")?;
        }
        Ok(())
    }

    /// Return only the optional PNG attachment of the selected slot.
    pub fn thumbnail(
        &self,
        file: &mut (impl Read + Seek),
        slot: &str,
    ) -> Result<Option<Vec<u8>>, StorageError> {
        let (metadata, thumbnail) = self.metadata(file)?;
        if metadata.id != slot {
            return Err("slot identity mismatch".into());
        }
        let Some(thumbnail) = thumbnail else {
            return Ok(None);
        };
        file.seek(SeekFrom::Start(thumbnail.start))?;
        let mut bytes = vec![0; (thumbnail.end - thumbnail.start) as usize];
        file.read_exact(&mut bytes)?;
        Ok(Some(bytes))
    }

    /// Decode a checkpoint after checking its slot identity and size.
    pub fn read(
        &self,
        file: &mut (impl Read + Seek),
        slot: &str,
    ) -> Result<CheckpointRecord, StorageError> {
        let (metadata, _) = self.metadata(file)?;
        if metadata.id != slot {
            return Err("slot identity mismatch".into());
        }
        let mut bytes = Vec::new();
        flate2::read::GzDecoder::new(file)
            .take(self.max_snapshot_bytes.saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > self.max_snapshot_bytes {
            return Err("checkpoint exceeds storage budget".into());
        }
        CheckpointRecord::decode(&bytes)
    }
}

/// Host-selected storage directory, independent of the game's read-only assets.
pub struct DirectorySaves {
    root: PathBuf,
    codec: SaveCodec,
}
impl DirectorySaves {
    pub fn new(root: impl Into<PathBuf>, max_snapshot_bytes: u64) -> Self {
        Self {
            root: root.into(),
            codec: SaveCodec::new(max_snapshot_bytes),
        }
    }
    fn path(&self, slot: &str) -> PathBuf {
        // Slot names are logical keys, including Unicode and slashes. They never
        // become paths supplied by script or escape the host-selected directory.
        self.root
            .join(format!("{}.save", blake3::hash(slot.as_bytes()).to_hex()))
    }
    fn data_path(&self, key: &str) -> PathBuf {
        self.root
            .join(format!("{}.data", blake3::hash(key.as_bytes()).to_hex()))
    }
}

impl SaveStorage for DirectorySaves {
    fn copy(&self, source: &str, destination: &str) -> Result<(), StorageError> {
        let mut input = reel_storage::open(&self.path(source))?;
        if source == destination {
            return self
                .codec
                .copy(&mut input, &mut io::sink(), source, destination);
        }
        let published = reel_storage::publish(&self.path(destination), true, |output| {
            self.codec
                .copy(&mut input, output, source, destination)
                .map_err(io::Error::other)
        })?;
        publication_warnings(published);
        Ok(())
    }

    fn write_data(&self, key: &str, data: &DataDocument) -> Result<(), StorageError> {
        fs::create_dir_all(&self.root)?;
        let published = reel_storage::publish(&self.data_path(key), true, |file| {
            self.codec.write_data(file, data)
        })?;
        publication_warnings(published);
        Ok(())
    }

    fn read_data(&self, key: &str) -> Result<Option<DataDocument>, StorageError> {
        let mut file = match reel_storage::open(&self.data_path(key)) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        self.codec.read_data(&mut file).map(Some)
    }
    fn delete_data(&self, key: &str) -> Result<(), StorageError> {
        match reel_storage::remove(&self.data_path(key)) {
            Ok(published) => {
                publication_warnings(published);
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
    fn write(
        &self,
        slot: SaveSlot,
        checkpoint: &CheckpointRecord,
        thumbnail: Option<&[u8]>,
    ) -> Result<(), StorageError> {
        fs::create_dir_all(&self.root)?;
        let published = reel_storage::publish(&self.path(&slot.id), true, |file| {
            self.codec.write(file, &slot, checkpoint, thumbnail)
        })?;
        publication_warnings(published);
        Ok(())
    }
    fn thumbnail(&self, slot: &str) -> Result<Option<Vec<u8>>, StorageError> {
        let mut file = reel_storage::open(&self.path(slot))?;
        self.codec.thumbnail(&mut file, slot)
    }
    fn read(&self, slot: &str) -> Result<CheckpointRecord, StorageError> {
        let mut file = reel_storage::open(&self.path(slot))?;
        self.codec.read(&mut file, slot)
    }
    fn delete(&self, slot: &str) -> Result<(), StorageError> {
        match reel_storage::remove(&self.path(slot)) {
            Ok(published) => {
                publication_warnings(published);
                Ok(())
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
    fn list(&self) -> Result<Vec<SaveSlot>, StorageError> {
        let entries = match reel_storage::entries(&self.root, |path| {
            path.extension().is_some_and(|e| e == "save")
        }) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut slots = Vec::new();
        for entry in entries {
            let (_, mut file) = entry?;
            let slot = self.codec.slot(&mut file)?;
            slots.push(slot);
        }
        slots.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(slots)
    }
}
fn publication_warnings(published: reel_storage::Published) {
    if let Some(warning) = published.cleanup_warning {
        eprintln!("{warning}");
    }
}
struct LimitedWriter<W> {
    inner: W,
    remaining: u64,
}
impl<W: Write> Write for LimitedWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() as u64 > self.remaining {
            return Err(io::Error::other("stored data exceeds storage budget"));
        }
        let n = self.inner.write(bytes)?;
        self.remaining -= n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub enum StorageJob {
    /// Stream an existing slot into an atomically published destination.
    Copy {
        source: String,
        destination: String,
    },
    Save {
        slot: String,
        title: String,
        thumbnail: Option<Arc<DataDocument>>,
        checkpoint: Arc<CheckpointRecord>,
    },
    Load(String),
    Delete(String),
    List,
    Thumbnail(String),
    ReadData(String),
    WriteData(String, Arc<DataDocument>),
    DeleteData(String),
}
pub enum StorageResult {
    Saved,
    Loaded(Box<CheckpointRecord>),
    Deleted,
    Slots(Vec<SaveSlot>),
    Data(Option<Arc<DataDocument>>),
}
pub struct StorageEvent {
    pub request: SaveRequestId,
    pub result: Result<StorageResult, String>,
}
/// One ordered lane ensures writes, deletes and reads observe submission order.
/// Keep this process service alive across session replacement. Drain accepted
/// operations before shutting down; dropping it cancels unstarted work.
pub struct SaveService {
    worker: Worker<(SaveRequestId, StorageJob), StorageEvent>,
    next: u64,
    wake: WakeSignal,
}
impl SaveService {
    pub fn new(storage: Arc<dyn SaveStorage>, limits: QueueLimits, wake: WakeSignal) -> Self {
        let worker = Worker::new(
            limits,
            wake.clone(),
            move |(request, job): (SaveRequestId, StorageJob), _| {
                let result = (|| -> Result<StorageResult, StorageError> {
                    Ok(match job {
                        StorageJob::Save {
                            slot,
                            title,
                            thumbnail,
                            checkpoint,
                        } => {
                            let saved_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
                            storage.write(
                                SaveSlot {
                                    id: slot,
                                    title,
                                    saved_at,
                                    has_thumbnail: thumbnail.is_some(),
                                },
                                &checkpoint,
                                thumbnail.as_ref().and_then(|data| data.as_bytes()),
                            )?;
                            StorageResult::Saved
                        }
                        StorageJob::Load(slot) => {
                            StorageResult::Loaded(Box::new(storage.read(&slot)?))
                        }
                        StorageJob::Copy {
                            source,
                            destination,
                        } => {
                            storage.copy(&source, &destination)?;
                            StorageResult::Saved
                        }
                        StorageJob::Delete(slot) => {
                            storage.delete(&slot)?;
                            StorageResult::Deleted
                        }
                        StorageJob::List => StorageResult::Slots(storage.list()?),
                        StorageJob::Thumbnail(slot) => StorageResult::Data(
                            storage
                                .thumbnail(&slot)?
                                .map(|bytes| Arc::new(DataDocument::from_bytes(bytes))),
                        ),
                        StorageJob::ReadData(key) => {
                            StorageResult::Data(storage.read_data(&key)?.map(Arc::new))
                        }
                        StorageJob::WriteData(key, data) => {
                            storage.write_data(&key, &data)?;
                            StorageResult::Saved
                        }
                        StorageJob::DeleteData(key) => {
                            storage.delete_data(&key)?;
                            StorageResult::Deleted
                        }
                    })
                })()
                .map_err(|error| error.to_string());
                StorageEvent { request, result }
            },
            |event| event.result = Err("storage service closed".into()),
        );
        Self {
            worker,
            next: 0,
            wake,
        }
    }
    pub fn submit(
        &mut self,
        request: SaveRequestId,
        job: StorageJob,
        retained_bytes: u64,
    ) -> Result<(), reel_core::result::Rejected<(SaveRequestId, StorageJob)>> {
        self.next += 1;
        self.worker
            .accept(self.next, (request, job), retained_bytes, Priority::Normal)
    }
    pub fn drain(&mut self, events: &mut Vec<StorageEvent>, limit: usize) {
        self.wake.acknowledge();
        #[cfg(target_arch = "wasm32")]
        self.worker.advance(limit.min(1) as u32);
        self.worker.drain(events, limit);
    }
    pub fn is_idle(&self) -> bool {
        self.worker.is_idle()
    }
}

/// Explicit game identity prevents two installed games from sharing slots.
/// The shell chooses the platform's user-data root, never the asset directory.
pub fn game_save_directory(user_data: &Path, game_id: &str) -> PathBuf {
    user_data
        .join("Reel")
        .join(blake3::hash(game_id.as_bytes()).to_hex().as_str())
        .join("saves")
}

/// Resolve a game's default save directory from its asset-root identity.
/// Existing roots retain their canonical identity. Missing path components are
/// appended to the nearest existing canonical ancestor without creating them;
/// other filesystem errors are returned to the caller.
pub fn default_save_directory(user_data: &Path, asset_root: &Path) -> io::Result<PathBuf> {
    let mut ancestor = std::path::absolute(asset_root)?;
    let mut missing = Vec::new();
    loop {
        match ancestor.canonicalize() {
            Ok(mut identity) => {
                if !missing.is_empty() && !fs::metadata(&identity)?.is_dir() {
                    return Err(io::Error::new(
                        io::ErrorKind::NotADirectory,
                        "asset root ancestor is not a directory",
                    ));
                }
                for component in missing.iter().rev() {
                    identity.push(component);
                }
                return Ok(game_save_directory(user_data, &identity.to_string_lossy()));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let Some(component) = ancestor.file_name() else {
                    return Err(error);
                };
                missing.push(component.to_os_string());
                ancestor.pop();
            }
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checkpoint() -> CheckpointRecord {
        let mut driver = AsideSessionUi::from_source(
            reel_engine::Session::new(reel_engine::SessionId(1), reel_engine::Epoch(1)).unwrap(),
            r#"use std::resume::{state,root,flow,point};
                class World {let mut score:int=7;}
                state(World,"world");root(main,"game");
                fn story(value:World){flow("story");point("line");narrator("checkpoint");value.score}
                fn main(value:World=model(World())){run_flow(story,value);}"#,
            "main",
            1,
            "main",
            "en",
            Default::default(),
        )
        .unwrap();
        for _ in 0..1000 {
            driver.tick(Default::default(), 256, || 0).unwrap();
            if driver.ui().session().view().interaction.is_some() {
                break;
            }
        }
        assert!(driver.ui().session().view().interaction.is_some());
        let mut capture = driver.checkpoint_begin().unwrap();
        while !driver.checkpoint_step(&mut capture, 256).unwrap() {}
        let captured = capture.finish(driver.adapter_mut()).unwrap();
        CheckpointRecord::decode(&encoded(captured.record())).unwrap()
    }
    fn encoded(checkpoint: &CheckpointRecord) -> Vec<u8> {
        let mut bytes = Vec::new();
        checkpoint.write_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn oversized_slot_metadata_preserves_the_committed_save() {
        let checkpoint = checkpoint();
        let expected_checkpoint = encoded(&checkpoint);
        let limit = expected_checkpoint.len().max(1024);
        let root = tempfile::tempdir().unwrap();
        let storage = DirectorySaves::new(root.path(), limit as u64);
        let slot = SaveSlot {
            id: "chapter/一".into(),
            title: "Original chapter".into(),
            saved_at: 42,
            has_thumbnail: false,
        };
        storage.write(slot.clone(), &checkpoint, None).unwrap();
        let oversized = SaveSlot {
            title: "x".repeat(limit),
            ..slot.clone()
        };
        let error = storage.write(oversized, &checkpoint, None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("slot metadata exceeds storage budget")
        );
        assert_eq!(
            storage.list().unwrap().as_slice(),
            std::slice::from_ref(&slot)
        );
        assert_eq!(
            encoded(&storage.read(&slot.id).unwrap()),
            expected_checkpoint
        );
    }

    #[test]
    fn slot_copy_preserves_checkpoint_metadata_thumbnail_and_source() {
        let root = tempfile::tempdir().unwrap();
        let storage = DirectorySaves::new(root.path(), 16 << 20);
        let checkpoint = checkpoint();
        let png = include_bytes!("../../../tests/fixtures/assets/panels.png");
        let source = SaveSlot {
            id: "chapter/一".into(),
            title: "Original chapter".into(),
            saved_at: 42,
            has_thumbnail: true,
        };
        storage
            .write(source.clone(), &checkpoint, Some(png))
            .unwrap();
        storage
            .write(
                SaveSlot {
                    id: "backup".into(),
                    title: "Old backup".into(),
                    saved_at: 99,
                    has_thumbnail: false,
                },
                &checkpoint,
                None,
            )
            .unwrap();
        let original = fs::read(storage.path(&source.id)).unwrap();
        storage.copy(&source.id, "backup").unwrap();
        assert_eq!(fs::read(storage.path(&source.id)).unwrap(), original);
        assert_eq!(
            encoded(&storage.read("backup").unwrap()),
            encoded(&checkpoint)
        );
        assert_eq!(
            storage.thumbnail("backup").unwrap().as_deref(),
            Some(png.as_slice())
        );
        let mut expected = source.clone();
        expected.id = "backup".into();
        assert_eq!(storage.list().unwrap(), [expected, source.clone()]);

        let mut input = fs::File::open(storage.path(&source.id)).unwrap();
        let mut output = fs::File::open(storage.path("backup")).unwrap();
        storage.codec.slot(&mut input).unwrap();
        storage.codec.slot(&mut output).unwrap();
        let mut source_payload = Vec::new();
        let mut copied_payload = Vec::new();
        input.read_to_end(&mut source_payload).unwrap();
        output.read_to_end(&mut copied_payload).unwrap();
        assert_eq!(copied_payload, source_payload);

        let copied = fs::read(storage.path("backup")).unwrap();
        storage.copy("backup", "backup").unwrap();
        assert_eq!(fs::read(storage.path("backup")).unwrap(), copied);
        assert!(storage.copy("missing", "backup").is_err());
        assert!(storage.copy("missing", "missing").is_err());
        assert_eq!(fs::read(storage.path("backup")).unwrap(), copied);
        fs::write(storage.path("corrupt"), b"invalid slot").unwrap();
        assert!(storage.copy("corrupt", "backup").is_err());
        assert_eq!(fs::read(storage.path("backup")).unwrap(), copied);

        // A readable slot header alone cannot establish that the checkpoint
        // survived a truncated write. Neither copy path may report success.
        let mut damaged = original;
        damaged.truncate(damaged.len() - png.len() - 16 - 1);
        fs::write(storage.path(&source.id), &damaged).unwrap();
        assert!(storage.copy(&source.id, "backup").is_err());
        assert!(storage.copy(&source.id, &source.id).is_err());
        assert_eq!(fs::read(storage.path("backup")).unwrap(), copied);
        assert_eq!(fs::read(storage.path(&source.id)).unwrap(), damaged);

        let destination = "x".repeat(128);
        storage.copy("backup", &destination).unwrap();
        let original = fs::read(storage.path(&destination)).unwrap();
        let constrained = DirectorySaves::new(root.path(), 64);
        assert!(constrained.copy("backup", &destination).is_err());
        assert_eq!(fs::read(storage.path(&destination)).unwrap(), original);
    }

    #[test]
    fn missing_asset_root_keeps_default_save_identity_when_created() {
        let root = tempfile::tempdir().unwrap();
        let assets = root.path().join("project/resources");
        let user_data = root.path().join("user-data");
        let before = default_save_directory(&user_data, &assets).unwrap();
        assert!(!assets.exists());
        assert!(!user_data.exists());

        fs::create_dir_all(&assets).unwrap();
        let expected = game_save_directory(
            &user_data,
            &assets.canonicalize().unwrap().to_string_lossy(),
        );
        assert_eq!(before, expected);
        assert_eq!(default_save_directory(&user_data, &assets).unwrap(), before);
        assert!(!user_data.exists());
    }

    #[test]
    fn existing_asset_root_retains_canonical_save_identity() {
        let root = tempfile::tempdir().unwrap();
        let assets = root.path().join("resources");
        fs::create_dir(&assets).unwrap();
        let user_data = root.path().join("user-data");
        assert_eq!(
            default_save_directory(&user_data, &assets.join(".")).unwrap(),
            game_save_directory(
                &user_data,
                &assets.canonicalize().unwrap().to_string_lossy()
            )
        );
    }

    #[test]
    fn asset_root_below_file_reports_not_a_directory() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("file");
        fs::write(&file, b"asset").unwrap();
        let error = default_save_directory(&root.path().join("user-data"), &file.join("resources"))
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotADirectory);
    }
}
