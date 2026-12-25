//! Seekable release archives. Only the index is resident; payloads stay in storage.
use std::{
    collections::BTreeMap,
    io::{self, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    ops::Range,
};

mod blocks;
pub use blocks::{BLOCK_BYTES, ReadCursor, ReadScratch, SCRATCH_BYTES};

pub const MAGIC: [u8; 8] = *b"REELPAK\0";
/// Fixed seekable prefix including the zero-padded game identity.
pub const HEADER_LEN: u64 = 32 + crate::distribution::GAME_ID_BYTES as u64;
const VERSION: u32 = 2;
const ENTRY_FIXED_LEN: u64 = 72;

/// Physical representation of one entry's logical bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntryStorage {
    /// Contiguous bytes, suitable for direct seek and range reads.
    Raw,
    /// Independent 64 KiB blocks with an on-disk directory immediately after payload.
    Blocks { directory_offset: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum ArchiveKind {
    Resources = 1,
    Text = 2,
}

/// ASB record containing the archive kind, file length and BLAKE3 index digest.
pub type VolumeId = [u8; 41];

impl ArchiveKind {
    /// Identify this exact volume using its stored length and encoded index.
    pub fn identity(self, length: u64, index: &blake3::Hasher) -> VolumeId {
        let mut id = [0; 41];
        id[0] = self as u8;
        id[1..9].copy_from_slice(&length.to_le_bytes());
        id[9..].copy_from_slice(index.finalize().as_bytes());
        id
    }
}

/// Borrowed immutable descriptor. Its path belongs to the index or writer that
/// returned it; copying the view does not extend that owner's storage lifetime.
/// ```compile_fail,E0515
/// use reel_package::archive::{ArchiveIndex, Entry};
/// fn escape(index: ArchiveIndex) -> Option<Entry<'static>> {
///     index.get("image.png")
/// }
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry<'a> {
    /// Immutable portable logical path relative to the archive's resource root.
    pub path: &'a str,
    /// Absolute file offset of the physical payload region.
    pub offset: u64,
    /// Decoded content length, independent of physical storage.
    pub length: u64,
    /// BLAKE3 of this entry's logical bytes, computed once when packaging.
    pub version: [u8; 32],
    /// Physical payload bytes, excluding the optional block directory.
    pub stored_length: u64,
    /// Representation used to recover the logical content.
    pub storage: EntryStorage,
}

impl Entry<'_> {
    /// Bytes to copy when relocating the stored representation without decoding.
    pub fn encoded_bytes(&self) -> u64 {
        self.stored_length
            + match self.storage {
                EntryStorage::Raw => 0,
                EntryStorage::Blocks { .. } => blocks::directory_bytes(self.length).unwrap(),
            }
    }
    /// Serialize the fixed part of a record. The UTF-8 path follows immediately.
    fn index_record(&self) -> [u8; 72] {
        let mut record = [0; 72];
        record[..4].copy_from_slice(&(self.path.len() as u32).to_le_bytes());
        record[4..12].copy_from_slice(&self.offset.to_le_bytes());
        record[12..20].copy_from_slice(&self.length.to_le_bytes());
        record[20..52].copy_from_slice(&self.version);
        record[52..60].copy_from_slice(&self.stored_length.to_le_bytes());
        if let EntryStorage::Blocks { directory_offset } = self.storage {
            record[60..68].copy_from_slice(&directory_offset.to_le_bytes());
            record[68] = 1;
        }
        record
    }
}

#[derive(Clone, Copy, Debug)]
struct EntryData<Offset = u64> {
    offset: Offset,
    length: u64,
    version: [u8; 32],
    // A block directory starts exactly where the payload ends. Zero denotes
    // raw data, whose stored length is its logical length.
    directory_offset: Offset,
}
impl<Offset: Copy + Into<u64>> EntryData<Offset> {
    fn stored_length(&self) -> u64 {
        match self.directory_offset.into() {
            0 => self.length,
            end => end - self.offset.into(),
        }
    }
    #[inline]
    fn view<'a>(&self, path: &'a str) -> Entry<'a> {
        Entry {
            path,
            offset: self.offset.into(),
            length: self.length,
            version: self.version,
            stored_length: self.stored_length(),
            storage: match self.directory_offset.into() {
                0 => EntryStorage::Raw,
                directory_offset => EntryStorage::Blocks { directory_offset },
            },
        }
    }
}
#[derive(Debug)]
struct IndexRecord<Offset> {
    path: Range<Offset>,
    data: EntryData<Offset>,
}
impl<Offset: Copy + Into<u64>> IndexRecord<Offset> {
    fn range(&self) -> Range<usize> {
        // Both endpoints were offsets into the addressable path arena at admission.
        self.path.start.into() as usize..self.path.end.into() as usize
    }
    fn find(entries: &[Self], paths: &[u8], path: &[u8]) -> Option<usize> {
        entries
            .binary_search_by(|entry| paths[entry.range()].cmp(path))
            .ok()
    }
    fn view<'a>(&self, paths: &'a str) -> Entry<'a> {
        self.data.view(&paths[self.range()])
    }
}

// File offsets and path positions fit in u32 for ordinary volumes, even on
// 64-bit hosts. A compressed entry's logical length remains u64 in both cases.
#[derive(Debug)]
enum Records {
    Compact(Vec<IndexRecord<u32>>),
    Wide(Vec<IndexRecord<u64>>),
}

#[derive(Debug)]
pub struct ArchiveIndex {
    /// Identity computed while reading the index, before sorting the in-memory records.
    /// Project identifier, empty for non-distribution standalone archives.
    pub game_id: Box<str>,
    pub identity: VolumeId,
    kind: ArchiveKind,
    entries: Records,
    paths: String,
    has_block_entries: bool,
}
impl ArchiveIndex {
    pub fn kind(&self) -> ArchiveKind {
        self.kind
    }
    /// Whether any entry needs a block decoder workspace.
    pub fn has_block_entries(&self) -> bool {
        self.has_block_entries
    }
    /// Find a logical path without allocating or copying path storage.
    #[inline]
    pub fn get(&self, path: &str) -> Option<Entry<'_>> {
        self.index_of(path).and_then(|index| self.entry_at(index))
    }
    /// Find an entry's ordinal for subsequent reads through the same immutable index.
    #[inline]
    pub fn index_of(&self, path: &str) -> Option<usize> {
        let paths = self.paths.as_bytes();
        match &self.entries {
            Records::Compact(entries) => IndexRecord::find(entries, paths, path.as_bytes()),
            Records::Wide(entries) => IndexRecord::find(entries, paths, path.as_bytes()),
        }
    }
    /// Resolve an ordinal returned by [`Self::index_of`] on this index.
    #[inline]
    pub fn entry_at(&self, index: usize) -> Option<Entry<'_>> {
        match &self.entries {
            Records::Compact(entries) => entries.get(index).map(|entry| entry.view(&self.paths)),
            Records::Wide(entries) => entries.get(index).map(|entry| entry.view(&self.paths)),
        }
    }
    /// Iterate sorted borrowed views. The index retains every path allocation.
    #[inline]
    pub fn entries(&self) -> impl ExactSizeIterator<Item = Entry<'_>> {
        let len = match &self.entries {
            Records::Compact(entries) => entries.len(),
            Records::Wide(entries) => entries.len(),
        };
        (0..len).map(|index| self.entry_at(index).unwrap())
    }
    /// Heap payload bytes retained by record and path capacities. Inline owner
    /// metadata and the caller's collection of index owners are excluded.
    pub fn capacity_bytes(&self) -> u64 {
        let bytes = match &self.entries {
            Records::Compact(entries) => entries.capacity() * size_of::<IndexRecord<u32>>(),
            Records::Wide(entries) => entries.capacity() * size_of::<IndexRecord<u64>>(),
        };
        bytes as u64 + self.paths.capacity() as u64 + self.game_id.len() as u64
    }
    /// Reads the header and index only. Payloads are neither loaded nor hashed.
    /// Runtime owners use [`Self::read_with_admission`] to retain a capacity reservation.
    pub fn read(input: &mut (impl Read + Seek)) -> io::Result<Self> {
        Self::read_with_admission(input, |_| Ok(()))
    }
    /// Read through the same bounded parser, admitting heap capacity before
    /// allocation. The callback receives this index's total live requirement,
    /// including its temporary parsing buffer. On success the final call reports
    /// [`Self::capacity_bytes`]. The caller retains its reservation until the
    /// returned owner drops and releases it on any read/admission failure.
    pub fn read_with_admission(
        input: &mut (impl Read + Seek),
        admit: impl FnMut(u64) -> io::Result<()>,
    ) -> io::Result<Self> {
        let length = input.seek(SeekFrom::End(0))?;
        input.seek(SeekFrom::Start(0))?;
        let mut header = [0; HEADER_LEN as usize];
        input.read_exact(&mut header)?;
        Self::parse(
            &header,
            length,
            |offset| {
                input.seek(SeekFrom::Start(offset))?;
                Ok(input)
            },
            admit,
        )
    }

    /// Read the concatenated header and index received from two HTTP byte ranges.
    /// The caller verifies the range responses against the containing file length.
    pub fn read_ranges(bytes: &[u8], length: u64, limit: u64) -> io::Result<Self> {
        let (header, tail) = bytes
            .split_first_chunk::<{ HEADER_LEN as usize }>()
            .ok_or_else(|| invalid("truncated archive header"))?;
        Self::parse(
            header,
            length,
            |offset| {
                if length - offset != tail.len() as u64 {
                    return Err(invalid("archive index range length mismatch"));
                }
                Ok(tail)
            },
            |size| {
                if size > limit {
                    return Err(invalid("Web index exceeds memory limit"));
                }
                Ok(())
            },
        )
    }

    fn parse<R: Read>(
        header: &[u8; HEADER_LEN as usize],
        length: u64,
        open: impl FnOnce(u64) -> io::Result<R>,
        mut admit: impl FnMut(u64) -> io::Result<()>,
    ) -> io::Result<Self> {
        if header[..8] != MAGIC || u32::from_le_bytes(header[8..12].try_into().unwrap()) != VERSION
        {
            return Err(invalid("unsupported Reel archive header"));
        }
        let kind = match u32::from_le_bytes(header[12..16].try_into().unwrap()) {
            1 => ArchiveKind::Resources,
            2 => ArchiveKind::Text,
            _ => return Err(invalid("unknown Reel archive kind")),
        };
        let index_offset = u64::from_le_bytes(header[16..24].try_into().unwrap());
        let count = u64::from_le_bytes(header[24..32].try_into().unwrap());
        if index_offset < HEADER_LEN || index_offset > length {
            return Err(invalid("archive index lies outside the file"));
        }
        let remaining = length - index_offset;
        if count > remaining / ENTRY_FIXED_LEN {
            return Err(invalid("archive entry count exceeds index length"));
        }
        let path_bytes = usize::try_from(remaining - count * ENTRY_FIXED_LEN)
            .map_err(|_| invalid("archive paths exceed addressable memory"))?;
        let count = usize::try_from(count)
            .map_err(|_| invalid("archive index exceeds addressable memory"))?;
        let compact = length <= u64::from(u32::MAX);
        let record_size = if compact {
            size_of::<IndexRecord<u32>>()
        } else {
            size_of::<IndexRecord<u64>>()
        };
        let record_bytes = count
            .checked_mul(record_size)
            .filter(|bytes| *bytes <= isize::MAX as usize)
            .ok_or_else(|| invalid("archive index exceeds addressable memory"))?;
        if path_bytes > isize::MAX as usize {
            return Err(invalid("archive paths exceed addressable memory"));
        }
        let parsing_bytes = remaining.min(64 << 10);
        let capacity = (record_bytes as u64)
            .checked_add(path_bytes as u64)
            .ok_or_else(|| invalid("archive index capacity overflow"))?;
        admit(
            capacity
                .checked_add(parsing_bytes)
                .ok_or_else(|| invalid("archive index capacity overflow"))?,
        )?;
        let input = open(index_offset)?;
        let mut input = BufReader::with_capacity(parsing_bytes as usize, input.take(remaining));
        let mut paths = Vec::new();
        paths
            .try_reserve_exact(path_bytes)
            .map_err(io::Error::other)?;
        paths.resize(path_bytes, 0);
        let mut hash = blake3::Hasher::new();
        hash.update(&header[32..]);
        let (entries, has_block_entries) = if compact {
            let (entries, blocks) = read_records(
                &mut input,
                index_offset,
                count,
                &mut paths,
                &mut hash,
                |n| n as u32,
            )?;
            (Records::Compact(entries), blocks)
        } else {
            let (entries, blocks) = read_records(
                &mut input,
                index_offset,
                count,
                &mut paths,
                &mut hash,
                |n| n,
            )?;
            (Records::Wide(entries), blocks)
        };
        drop(input);
        let index = Self {
            game_id: std::str::from_utf8(&header[32..])
                .map_err(|_| invalid("invalid archive game_id"))?
                .trim_end_matches('\0')
                .into(),
            identity: kind.identity(length, &hash),
            kind,
            entries,
            paths: String::from_utf8(paths).map_err(|_| invalid("archive path is not UTF-8"))?,
            has_block_entries,
        };
        admit(index.capacity_bytes())?;
        Ok(index)
    }
}

fn read_records<Offset: Copy + Into<u64>>(
    input: &mut impl Read,
    index_offset: u64,
    count: usize,
    paths: &mut [u8],
    hash: &mut blake3::Hasher,
    position: impl Fn(u64) -> Offset,
) -> io::Result<(Vec<IndexRecord<Offset>>, bool)> {
    let mut entries = Vec::new();
    entries.try_reserve_exact(count).map_err(io::Error::other)?;
    let mut path_end = 0_usize;
    let mut has_block_entries = false;
    for _ in 0..count {
        let mut fixed = [0; ENTRY_FIXED_LEN as usize];
        input.read_exact(&mut fixed)?;
        let path_len = u32::from_le_bytes(fixed[..4].try_into().unwrap()) as usize;
        let start = path_end;
        path_end = path_end
            .checked_add(path_len)
            .filter(|end| *end <= paths.len())
            .ok_or_else(|| invalid("archive path exceeds index length"))?;
        input.read_exact(&mut paths[start..path_end])?;
        hash.update(&fixed).update(&paths[start..path_end]);
        let path = std::str::from_utf8(&paths[start..path_end])
            .map_err(|_| invalid("archive path is not UTF-8"))?;
        validate_path(path)?;
        let offset = u64::from_le_bytes(fixed[4..12].try_into().unwrap());
        let length = u64::from_le_bytes(fixed[12..20].try_into().unwrap());
        let stored_length = u64::from_le_bytes(fixed[52..60].try_into().unwrap());
        let directory_offset = u64::from_le_bytes(fixed[60..68].try_into().unwrap());
        match u32::from_le_bytes(fixed[68..72].try_into().unwrap()) {
            0 if stored_length == length && directory_offset == 0 => {}
            1 if length != 0 && stored_length != 0 && stored_length <= length => {
                let payload_end = offset.checked_add(stored_length);
                let directory_end = blocks::directory_bytes(length)
                    .and_then(|bytes| directory_offset.checked_add(bytes));
                if payload_end != Some(directory_offset)
                    || directory_end.is_none_or(|end| end > index_offset)
                {
                    return Err(invalid("archive block directory lies outside payload"));
                }
                has_block_entries = true;
            }
            _ => return Err(invalid("invalid archive entry storage")),
        };
        if offset < HEADER_LEN
            || offset
                .checked_add(stored_length)
                .is_none_or(|end| end > index_offset)
        {
            return Err(invalid(format!(
                "archive entry lies outside payload: {path}"
            )));
        }
        entries.push(IndexRecord {
            path: position(start as u64)..position(path_end as u64),
            data: EntryData {
                offset: position(offset),
                length,
                version: fixed[20..52].try_into().unwrap(),
                directory_offset: position(directory_offset),
            },
        });
    }
    if path_end != paths.len() {
        return Err(invalid("unexpected bytes after archive index"));
    }
    // UTF-8 string ordering is byte ordering. Internal comparisons do not
    // need to recheck the already-validated character boundaries per probe.
    entries.sort_unstable_by(|a, b| paths[a.range()].cmp(&paths[b.range()]));
    if entries
        .windows(2)
        .any(|pair| paths[pair[0].range()] == paths[pair[1].range()])
    {
        return Err(invalid("duplicate archive path"));
    }
    Ok((entries, has_block_entries))
}

/// One writer owns a new, empty output. Entries stream through fixed payload
/// scratch space and retain 16-byte block directory records during packaging.
/// Finish writes the sorted index and publishes its location in the header.
pub struct ArchiveWriter<W> {
    output: W,
    kind: ArchiveKind,
    game_id: [u8; crate::distribution::GAME_ID_BYTES],
    entries: BTreeMap<String, EntryData>,
    index_bytes: u64,
    payload_end: Option<u64>,
    scratch: blocks::WriteScratch,
}
impl<W: Write + Seek> ArchiveWriter<W> {
    pub fn new(mut output: W, kind: ArchiveKind) -> io::Result<Self> {
        if output.seek(SeekFrom::End(0))? != 0 {
            return Err(invalid("archive output must be empty"));
        }
        output.write_all(&[0; HEADER_LEN as usize])?;
        Ok(Self {
            output,
            index_bytes: 0,
            payload_end: Some(HEADER_LEN),
            kind,
            game_id: [0; crate::distribution::GAME_ID_BYTES],
            entries: BTreeMap::new(),
            scratch: blocks::WriteScratch::default(),
        })
    }
    /// Bind this archive to the same project as its ASB. Matching resource
    /// volumes can be distributed as patches without re-encoding their entries.
    pub fn with_game_id(mut self, id: &str) -> io::Result<Self> {
        crate::distribution::validate_game_id(id)?;
        self.game_id.fill(0);
        self.game_id[..id.len()].copy_from_slice(id.as_bytes());
        Ok(self)
    }
    /// Create an export writer that encodes independent LZ4 blocks at HC level 9.
    /// The archive uses the same block codec and reader as the fast writer.
    #[cfg(feature = "archive-lz4hc")]
    pub fn new_lz4hc(output: W, kind: ArchiveKind) -> io::Result<Self> {
        let mut writer = Self::new(output, kind)?;
        writer.scratch.high_compression = true;
        Ok(writer)
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    /// Number of trailing index bytes to fetch for a Web mount.
    pub fn index_len(&self) -> u64 {
        self.index_bytes
    }

    fn write_offset(&mut self) -> io::Result<u64> {
        self.payload_end
            .map_or_else(|| self.output.stream_position(), Ok)
    }
    /// Physical file length including the index if finalized now.
    pub fn encoded_len(&mut self) -> io::Result<u64> {
        self.write_offset()?
            .checked_add(self.index_bytes)
            .ok_or_else(|| invalid("archive exceeds format width"))
    }
    /// Exact final size after appending a contiguous payload.
    pub fn raw_len_after(&mut self, path: &str, length: u64) -> io::Result<u64> {
        self.encoded_len()?
            .checked_add(ENTRY_FIXED_LEN + path.len() as u64)
            .and_then(|n| n.checked_add(length))
            .ok_or_else(|| invalid("archive exceeds format width"))
    }
    /// Conservative final size for an automatically compressed entry, including
    /// its main-index record and worst-case block directory. Raw storage and
    /// compression may make the completed archive smaller.
    pub fn encoded_len_after(&mut self, path: &str, length: u64) -> io::Result<u64> {
        self.raw_len_after(path, length)?
            .checked_add(
                blocks::directory_bytes(length)
                    .ok_or_else(|| invalid("archive exceeds format width"))?,
            )
            .ok_or_else(|| invalid("archive exceeds format width"))
    }
    /// Store the two export digests before the next payload. Players only
    /// address the payload itself and keep no per-entry conversion keys.
    pub fn fingerprint(&mut self, key: &[u8; 64]) -> io::Result<()> {
        self.payload_end = None;
        self.output.write_all(key)
    }

    /// Transfer one encoded payload and its relative block directory verbatim.
    pub fn copy_stored(
        &mut self,
        entry: Entry<'_>,
        input: &mut (impl Read + Seek),
    ) -> io::Result<()> {
        self.append(entry.path, |out, offset, _| {
            input.seek(SeekFrom::Start(entry.offset))?;
            let bytes = entry.encoded_bytes();
            if io::copy(&mut input.take(bytes), out)? != bytes {
                return Err(invalid("truncated stored entry"));
            }
            let directory_offset = match entry.storage {
                EntryStorage::Raw => 0,
                EntryStorage::Blocks { .. } => offset + entry.stored_length,
            };
            Ok((
                EntryData {
                    offset,
                    directory_offset,
                    length: entry.length,
                    version: entry.version,
                },
                offset + bytes,
            ))
        })
        .map(drop)
    }

    /// Stream compressible input, keeping incompressible blocks raw.
    pub fn add(&mut self, path: &str, input: &mut impl Read) -> io::Result<Entry<'_>> {
        self.append(path, |out, offset, scratch| {
            let mut hash = blake3::Hasher::new();
            let (length, storage, end) =
                blocks::write(input, out, &mut hash, offset, true, scratch)?;
            let directory_offset = match storage {
                EntryStorage::Raw => 0,
                EntryStorage::Blocks { directory_offset } => directory_offset,
            };
            Ok((
                EntryData {
                    offset,
                    directory_offset,
                    length,
                    version: *hash.finalize().as_bytes(),
                },
                end,
            ))
        })
    }

    /// Write a contiguous payload without compression.
    pub fn add_raw(&mut self, path: &str, input: &mut impl Read) -> io::Result<Entry<'_>> {
        self.stream(path, |out| io::copy(input, out).map(drop))
    }

    /// Feed an encoder directly into the archive while hashing its output.
    pub fn stream(
        &mut self,
        path: &str,
        write: impl FnOnce(&mut dyn Write) -> io::Result<()>,
    ) -> io::Result<Entry<'_>> {
        self.append(path, |out, offset, _| {
            struct Payload<'a>(&'a mut dyn Write, blake3::Hasher);
            impl Write for Payload<'_> {
                fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
                    let n = self.0.write(bytes)?;
                    self.1.update(&bytes[..n]);
                    Ok(n)
                }
                fn flush(&mut self) -> io::Result<()> {
                    self.0.flush()
                }
            }
            let mut payload = Payload(out, blake3::Hasher::new());
            write(&mut payload)?;
            let length = payload.1.count();
            Ok((
                EntryData {
                    offset,
                    directory_offset: 0,
                    length,
                    version: *payload.1.finalize().as_bytes(),
                },
                offset + length,
            ))
        })
    }

    fn append(
        &mut self,
        path: &str,
        write: impl FnOnce(&mut W, u64, &mut blocks::WriteScratch) -> io::Result<(EntryData, u64)>,
    ) -> io::Result<Entry<'_>> {
        validate_path(path)?;
        u32::try_from(path.len()).map_err(|_| invalid("archive path exceeds format width"))?;
        if self.entries.contains_key(path) {
            return Err(invalid(format!("duplicate archive path: {path}")));
        }
        let offset = self.write_offset()?;
        self.payload_end = None;
        let (entry, end) = write(&mut self.output, offset, &mut self.scratch)?;
        self.payload_end = Some(end);
        self.index_bytes += ENTRY_FIXED_LEN + path.len() as u64;
        self.entries.insert(path.into(), entry);
        let (path, entry) = self.entries.get_key_value(path).unwrap();
        Ok(entry.view(path))
    }
    /// Finalize the archive and return the writer with its ASB volume record.
    pub fn finish(mut self) -> io::Result<(W, VolumeId)> {
        let index_offset = self.write_offset()?;
        let mut hash = blake3::Hasher::new();
        hash.update(&self.game_id);
        {
            let mut index = BufWriter::new(&mut self.output);
            for (path, entry) in &self.entries {
                let fixed = entry.view(path).index_record();
                hash.update(&fixed).update(path.as_bytes());
                index.write_all(&fixed)?;
                index.write_all(path.as_bytes())?;
            }
            index.flush()?;
        }
        self.output.seek(SeekFrom::Start(0))?;
        self.output.write_all(&MAGIC)?;
        self.output.write_all(&VERSION.to_le_bytes())?;
        self.output.write_all(&(self.kind as u32).to_le_bytes())?;
        self.output.write_all(&index_offset.to_le_bytes())?;
        self.output
            .write_all(&(self.entries.len() as u64).to_le_bytes())?;
        self.output.write_all(&self.game_id)?;
        self.output.flush()?;
        let length = self.output.seek(SeekFrom::End(0))?;
        Ok((self.output, self.kind.identity(length, &hash)))
    }
}

/// Portable, case-sensitive logical names; never absolute filesystem paths.
pub fn validate_path(path: &str) -> io::Result<()> {
    if path.is_empty()
        || path.contains(['\\', ':', '\0'])
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(invalid(format!("invalid archive logical path: {path:?}")));
    }
    Ok(())
}
fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
