//! Process-owned save IO. Storage workers never receive a VM or native device.
use crate::worker::Worker;
use reel_core::{budget::QueueLimits, identity::Priority, wake::WakeSignal};
use reel_engine::aside::{
    story::StorySave,
    data::DataDocument,
    saves::{SaveRequestId, SaveSlot},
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

pub type StorageError = Box<dyn std::error::Error + Send + Sync>;

/// Storage implementations run on the worker. A successful write has published
/// the whole slot; errors before publication preserve the preceding slot.
pub trait SaveStorage: Send + Sync + 'static {
    fn write(
        &self,
        slot: SaveSlot,
        record: &StorySave,
        thumbnail: Option<&[u8]>,
    ) -> Result<(), StorageError>;
    fn thumbnail(&self, slot: &str) -> Result<Option<Vec<u8>>, StorageError>;
    fn read(&self, slot: &str) -> Result<StorySave, StorageError>;
    /// Copy a committed slot to `destination`, preserving its record, title,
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
    max_slot_bytes: u64,
}

impl SaveCodec {
    /// Bound uncompressed records, metadata and attachments.
    pub fn new(max_slot_bytes: u64) -> Self {
        Self { max_slot_bytes }
    }

    fn write_slot_header(&self, file: &mut dyn Write, id: &str, slot: &SaveSlot) -> io::Result<()> {
        let metadata = (id, &slot.title, slot.saved_at);
        let len = postcard::experimental::serialized_size(&metadata).map_err(io::Error::other)?;
        if len as u64 > self.max_slot_bytes {
            return Err(io::Error::other("slot metadata exceeds storage budget"));
        }
        let metadata = postcard::to_allocvec(&metadata).map_err(io::Error::other)?;
        file.write_all(b"REELSAV2")?;
        file.write_all(&(len as u64).to_le_bytes())?;
        file.write_all(&metadata)
    }
    fn metadata(
        &self,
        file: &mut (impl Read + Seek),
    ) -> Result<(SaveSlot, Option<Range<u64>>), StorageError> {
        let mut magic = [0; 8];
        file.read_exact(&mut magic)?;
        if &magic != b"REELSAV2" {
            return Err("unsupported slot format".into());
        }
        let mut len = [0; 8];
        file.read_exact(&mut len)?;
        let len = u64::from_le_bytes(len);
        if len > self.max_slot_bytes {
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
    // metadata and this fixed-size footer; loading the record never reads WebP data.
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
        if len > self.max_slot_bytes {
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
    // record. The optional thumbnail and footer follow the gzip member.
    fn copy_payload(
        &self,
        input: &mut (impl Read + Seek),
        output: &mut dyn Write,
        thumbnail: Option<Range<u64>>,
    ) -> io::Result<()> {
        let mut verifier = flate2::write::GzDecoder::new(LimitedWriter {
            inner: io::sink(),
            remaining: self.max_slot_bytes,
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
            .ok_or_else(|| io::Error::other("truncated record"))?;
        let mut buffer = [0; 8192];
        while remaining > 0 {
            let len = remaining.min(buffer.len() as u64) as usize;
            input.read_exact(&mut buffer[..len])?;
            verifier.write_all(&buffer[..len])?;
            output.write_all(&buffer[..len])?;
            remaining -= len as u64;
        }
        if verifier.finish()?.remaining == self.max_slot_bytes {
            return Err(io::Error::other("empty record"));
        }
        if let Some(range) = thumbnail {
            let expected = range.end - range.start + 16;
            if io::copy(input, output)? != expected {
                return Err(io::Error::other("invalid thumbnail length"));
            }
        }
        Ok(())
    }

    /// Read the slot identity and attachment flag without decoding the record.
    pub fn slot(&self, file: &mut (impl Read + Seek)) -> Result<SaveSlot, StorageError> {
        self.metadata(file).map(|(slot, _)| slot)
    }

    /// Validate the existing slot and copy its payload without rebuilding the record.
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
            remaining: self.max_slot_bytes,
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
            .take(self.max_slot_bytes.saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > self.max_slot_bytes {
            return Err("system record exceeds storage budget".into());
        }
        let data = DataDocument::decode(&bytes)?;
        if data.retained_bytes() > self.max_slot_bytes {
            return Err("system data exceeds storage budget".into());
        }
        Ok(data)
    }

    /// Encode the slot header, record and optional WebP attachment.
    pub fn write(
        &self,
        file: &mut dyn Write,
        slot: &SaveSlot,
        record: &StorySave,
        thumbnail: Option<&[u8]>,
    ) -> io::Result<()> {
        if thumbnail.is_some_and(|bytes| {
            bytes.get(..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WEBP")
        }) {
            return Err(io::Error::other("save thumbnail requires WebP data"));
        }
        let thumbnail = thumbnail.unwrap_or_default();
        if thumbnail.len() as u64 > self.max_slot_bytes {
            return Err(io::Error::other("thumbnail exceeds storage budget"));
        }
        self.write_slot_header(file, &slot.id, slot)?;
        if record.retained_bytes() > self.max_slot_bytes {
            return Err(io::Error::other("story exceeds storage budget"));
        }
        let compressed = flate2::write::GzEncoder::new(file, flate2::Compression::fast());
        let mut writer = LimitedWriter {
            // Postcard emits small scalar writes. Batch those before compression,
            // while charging the original uncompressed byte limit.
            inner: BufWriter::new(compressed),
            remaining: self.max_slot_bytes,
        };
        record.write_to(&mut writer).map_err(io::Error::other)?;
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

    /// Return only the optional WebP attachment of the selected slot.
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

    /// Decode a record after checking its slot identity and size.
    pub fn read(
        &self,
        file: &mut (impl Read + Seek),
        slot: &str,
    ) -> Result<StorySave, StorageError> {
        let (metadata, _) = self.metadata(file)?;
        if metadata.id != slot {
            return Err("slot identity mismatch".into());
        }
        let mut bytes = Vec::new();
        flate2::read::GzDecoder::new(file)
            .take(self.max_slot_bytes.saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > self.max_slot_bytes {
            return Err("record exceeds storage budget".into());
        }
        let record = StorySave::decode(&bytes)?;
        if record.retained_bytes() > self.max_slot_bytes {
            return Err("story exceeds storage budget".into());
        }
        Ok(record)
    }
}

/// Host-selected storage directory, independent of the game's read-only assets.
pub struct DirectorySaves {
    root: PathBuf,
    codec: SaveCodec,
}
impl DirectorySaves {
    pub fn new(root: impl Into<PathBuf>, max_slot_bytes: u64) -> Self {
        Self {
            root: root.into(),
            codec: SaveCodec::new(max_slot_bytes),
        }
    }
    /// Logical slot path on disk. Slashes in the identifier never create folders.
    pub fn slot_path(&self, slot: &str) -> PathBuf {
        self.root.join(format!("{}.save", file_stem(slot)))
    }

    fn data_path(&self, key: &str) -> PathBuf {
        self.root
            .join("system")
            .join(format!("{}.data", file_stem(key)))
    }
}

// Keep common keys readable and distinct even on case-insensitive filesystems.
// A slash separates groups, a literal hyphen separates words. All other
// spellings outside this alphabet get an unambiguous, bounded basename.
fn file_stem(key: &str) -> String {
    let portable = !key.is_empty()
        && key.len() <= 80
        && !key.starts_with(['.', '-'])
        && !key.ends_with(['.', '-'])
        && key
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"_.-/".contains(&c));
    let device = key.split('.').next().unwrap_or_default().as_bytes();
    if portable
        && !matches!(
            device,
            b"con"
                | b"prn"
                | b"aux"
                | b"nul"
                | [b'c', b'o', b'm', b'0'..=b'9']
                | [b'l', b'p', b't', b'0'..=b'9']
        )
    {
        return key.replace('-', " ").replace('/', "-");
    }
    format!("~{}", &blake3::hash(key.as_bytes()).to_hex()[..32])
}

impl SaveStorage for DirectorySaves {
    fn copy(&self, source: &str, destination: &str) -> Result<(), StorageError> {
        let mut input = reel_storage::open(&self.slot_path(source))?;
        if source == destination {
            return self
                .codec
                .copy(&mut input, &mut io::sink(), source, destination);
        }
        let published = reel_storage::publish(&self.slot_path(destination), true, |output| {
            self.codec
                .copy(&mut input, output, source, destination)
                .map_err(io::Error::other)
        })?;
        publication_warnings(published);
        Ok(())
    }

    fn write_data(&self, key: &str, data: &DataDocument) -> Result<(), StorageError> {
        fs::create_dir_all(self.root.join("system"))?;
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
        record: &StorySave,
        thumbnail: Option<&[u8]>,
    ) -> Result<(), StorageError> {
        fs::create_dir_all(&self.root)?;
        let published = reel_storage::publish(&self.slot_path(&slot.id), true, |file| {
            self.codec.write(file, &slot, record, thumbnail)
        })?;
        publication_warnings(published);
        Ok(())
    }
    fn thumbnail(&self, slot: &str) -> Result<Option<Vec<u8>>, StorageError> {
        let mut file = reel_storage::open(&self.slot_path(slot))?;
        self.codec.thumbnail(&mut file, slot)
    }
    fn read(&self, slot: &str) -> Result<StorySave, StorageError> {
        let mut file = reel_storage::open(&self.slot_path(slot))?;
        self.codec.read(&mut file, slot)
    }
    fn delete(&self, slot: &str) -> Result<(), StorageError> {
        match reel_storage::remove(&self.slot_path(slot)) {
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
        /// The storage job retains both the detached data and its memory charge.
        record: StorySave,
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
    Loaded(Box<StorySave>),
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
    max_bytes: u64,
    next: u64,
    wake: WakeSignal,
}
impl SaveService {
    /// Use the queue's byte ceiling for capture and for reserving unknown read sizes.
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
                            record,
                        } => {
                            let saved_at = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
                            storage.write(
                                SaveSlot {
                                    id: slot,
                                    title,
                                    saved_at,
                                    has_thumbnail: thumbnail.is_some(),
                                },
                                &record,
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
            max_bytes: limits.max_bytes,
            next: 0,
            wake,
        }
    }
    /// Submit a storage operation in order. Writes reserve their actual payload
    /// bytes. Operations without a known payload reserve the full byte limit.
    /// A refusal returns the original job and its reservations to the caller.
    pub fn submit(
        &mut self,
        request: SaveRequestId,
        job: StorageJob,
    ) -> Result<(), reel_core::result::Rejected<(SaveRequestId, StorageJob)>> {
        let retained_bytes = match &job {
            StorageJob::Save {
                record, thumbnail, ..
            } => record
                .retained_bytes()
                .saturating_add(thumbnail.as_ref().map_or(0, |data| data.retained_bytes())),
            StorageJob::WriteData(_, data) => data.retained_bytes(),
            _ => self.max_bytes,
        };
        self.next += 1;
        self.worker
            .accept(self.next, (request, job), retained_bytes, Priority::Normal)
    }
    /// Collect up to `limit` completions. A full batch can leave ready events
    /// behind the same coalesced wake, so signal another turn if work remains.
    pub fn drain(&mut self, events: &mut Vec<StorageEvent>, limit: usize) {
        if limit == 0 {
            return;
        }
        let start = events.len();
        self.wake.acknowledge();
        self.worker.poll(events, limit);
        if events.len() - start == limit && !self.is_idle() {
            self.wake.wake();
        }
    }
    /// Whether the service has neither pending jobs nor undelivered results.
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
    use crate::session::Game;

    fn record() -> StorySave {
        let mut driver = Game::from_source(
            reel_engine::Reading::new(reel_engine::SessionId(1), reel_engine::Epoch(1)).unwrap(),
            r#"fn scene(data) { narrator("start"); return data.score; }
               fn main() { story.play("scene", {score:7}); }"#,
            "main",
            1,
            "main",
            "en",
            Default::default(),
        )
        .unwrap();
        for _ in 0..1000 {
            driver.run_script(Default::default(), 256, || 0).unwrap();
            if driver.session.reader().view().interaction.is_some() {
                break;
            }
        }
        assert!(driver.session.reader().view().interaction.is_some());
        let save = driver.session.story_save(&driver.media).unwrap();
        StorySave::decode(&encoded(&save)).unwrap()
    }
    fn encoded(record: &StorySave) -> Vec<u8> {
        let mut bytes = Vec::new();
        record.write_to(&mut bytes).unwrap();
        bytes
    }

    #[test]
    fn file_names_keep_logical_keys_distinct_and_local() {
        let storage = DirectorySaves::new("saves", 1024);
        assert_eq!(storage.slot_path("slot/1"), Path::new("saves/slot-1.save"));
        assert_eq!(storage.slot_path("quick"), Path::new("saves/quick.save"));
        assert_eq!(
            storage.data_path("parfait.settings"),
            Path::new("saves/system/parfait.settings.data")
        );
        let keys = [
            "slot/1",
            "slot-1",
            "slot 1",
            "../slot/1",
            "slot/一",
            "Slot/1",
            "con",
            "con.data",
            "",
        ];
        let names = keys.map(|key| {
            let path = storage.slot_path(key);
            assert_eq!(path.parent(), Some(Path::new("saves")));
            path
        });
        assert_eq!(
            names.iter().collect::<std::collections::HashSet<_>>().len(),
            keys.len()
        );
    }

    #[test]
    fn oversized_slot_metadata_preserves_the_committed_save() {
        let record = record();
        let expected_record = encoded(&record);
        let limit = expected_record.len().max(record.retained_bytes() as usize);
        let root = tempfile::tempdir().unwrap();
        let storage = DirectorySaves::new(root.path(), limit as u64);
        let slot = SaveSlot {
            id: "chapter/一".into(),
            title: "Original chapter".into(),
            saved_at: 42,
            has_thumbnail: false,
        };
        storage.write(slot.clone(), &record, None).unwrap();
        let oversized = SaveSlot {
            title: "x".repeat(limit),
            ..slot.clone()
        };
        let error = storage.write(oversized, &record, None).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("slot metadata exceeds storage budget")
        );
        assert_eq!(
            storage.list().unwrap().as_slice(),
            std::slice::from_ref(&slot)
        );
        assert_eq!(encoded(&storage.read(&slot.id).unwrap()), expected_record);
    }

    #[test]
    fn slot_copy_preserves_record_metadata_thumbnail_and_source() {
        let root = tempfile::tempdir().unwrap();
        let storage = DirectorySaves::new(root.path(), 16 << 20);
        let record = record();
        let webp = crate::assets::tests::webp([2, 2], &[255; 16]);
        let source = SaveSlot {
            id: "chapter/一".into(),
            title: "Original chapter".into(),
            saved_at: 42,
            has_thumbnail: true,
        };
        storage.write(source.clone(), &record, Some(&webp)).unwrap();
        storage
            .write(
                SaveSlot {
                    id: "backup".into(),
                    title: "Old backup".into(),
                    saved_at: 99,
                    has_thumbnail: false,
                },
                &record,
                None,
            )
            .unwrap();
        let original = fs::read(storage.slot_path(&source.id)).unwrap();
        storage.copy(&source.id, "backup").unwrap();
        assert_eq!(fs::read(storage.slot_path(&source.id)).unwrap(), original);
        assert_eq!(encoded(&storage.read("backup").unwrap()), encoded(&record));
        assert_eq!(
            storage.thumbnail("backup").unwrap().as_deref(),
            Some(webp.as_slice())
        );
        let mut expected = source.clone();
        expected.id = "backup".into();
        assert_eq!(storage.list().unwrap(), [expected, source.clone()]);

        let mut input = fs::File::open(storage.slot_path(&source.id)).unwrap();
        let mut output = fs::File::open(storage.slot_path("backup")).unwrap();
        storage.codec.slot(&mut input).unwrap();
        storage.codec.slot(&mut output).unwrap();
        let mut source_payload = Vec::new();
        let mut copied_payload = Vec::new();
        input.read_to_end(&mut source_payload).unwrap();
        output.read_to_end(&mut copied_payload).unwrap();
        assert_eq!(copied_payload, source_payload);

        let copied = fs::read(storage.slot_path("backup")).unwrap();
        storage.copy("backup", "backup").unwrap();
        assert_eq!(fs::read(storage.slot_path("backup")).unwrap(), copied);
        assert!(storage.copy("missing", "backup").is_err());
        assert!(storage.copy("missing", "missing").is_err());
        assert_eq!(fs::read(storage.slot_path("backup")).unwrap(), copied);
        fs::write(storage.slot_path("corrupt"), b"invalid slot").unwrap();
        assert!(storage.copy("corrupt", "backup").is_err());
        assert_eq!(fs::read(storage.slot_path("backup")).unwrap(), copied);

        // A readable slot header alone cannot establish that the record
        // survived a truncated write. Neither copy path may report success.
        let mut damaged = original;
        damaged.truncate(damaged.len() - webp.len() - 16 - 1);
        fs::write(storage.slot_path(&source.id), &damaged).unwrap();
        assert!(storage.copy(&source.id, "backup").is_err());
        assert!(storage.copy(&source.id, &source.id).is_err());
        assert_eq!(fs::read(storage.slot_path("backup")).unwrap(), copied);
        assert_eq!(fs::read(storage.slot_path(&source.id)).unwrap(), damaged);

        let destination = "x".repeat(128);
        storage.copy("backup", &destination).unwrap();
        let original = fs::read(storage.slot_path(&destination)).unwrap();
        let constrained = DirectorySaves::new(root.path(), 64);
        assert!(constrained.copy("backup", &destination).is_err());
        assert_eq!(fs::read(storage.slot_path(&destination)).unwrap(), original);
    }
}
