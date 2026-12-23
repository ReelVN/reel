use super::{Entry, EntryStorage, invalid};
use std::io::{self, Read, Seek, SeekFrom, Write};

/// Maximum logical size of an independently decoded archive block.
pub const BLOCK_BYTES: usize = 64 << 10;
/// Heap payload capacity of one range-read workspace. Reserve this amount before
/// constructing [`ReadScratch`] and release that reservation after dropping it.
pub const SCRATCH_BYTES: usize = BLOCK_BYTES * 2;
const RECORD_BYTES: usize = 16;
const DIRECTORY_BYTES: usize = 4096;
const MAX_RECORDS: usize = DIRECTORY_BYTES / RECORD_BYTES;

/// Reusable workspace for archive range reads. Decoding allocates no additional
/// block buffers; raw entries and complete compressed blocks write directly into
/// the destination. The last partially requested decoded block remains available,
/// identified by the immutable logical content version, length, and block index.
#[derive(Debug)]
pub struct ReadScratch {
    bytes: Box<[u8]>,
    cached: Option<DecodedBlock>,
    encoded: Option<EncodedWindow>,
    prefetch_records: usize,
}

// A directory and its encoded bytes belong to the same physical representation.
// A decoded block can be reused by logical content across paths and archives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Storage {
    version: [u8; 32],
    offset: u64,
    length: u64,
    stored_length: u64,
    kind: EntryStorage,
}

#[derive(Clone, Copy, Debug)]
struct EncodedWindow {
    entry: Storage,
    position: u64,
    length: usize,
    first: u64,
    records: usize,
}
impl EncodedWindow {
    fn contains(&self, entry: &Storage, record: Record) -> Option<usize> {
        if self.entry != *entry {
            return None;
        }
        let start = usize::try_from(record.position.checked_sub(self.position)?).ok()?;
        (start.checked_add(record.stored)? <= self.length).then_some(start)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DecodedBlock {
    version: [u8; 32],
    length: u64,
    block: u64,
}

#[derive(Clone, Copy)]
struct Record {
    position: u64,
    stored: usize,
    logical: usize,
}
impl Record {
    // Apply the same format rules to a requested block and a possible neighbor.
    // A bad neighbor ends an optional read; only a requested error is reported.
    fn parse(entry: &Storage, block: u64, bytes: &[u8]) -> Option<Self> {
        let relative = u64::from_le_bytes(bytes[..8].try_into().unwrap());
        let stored = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        let codec = u32::from_le_bytes(bytes[12..16].try_into().unwrap());
        let remaining = entry.length - block * BLOCK_BYTES as u64;
        let logical = remaining.min(BLOCK_BYTES as u64) as usize;
        match codec {
            0 if stored == logical => {}
            1 if stored > 0 && stored < logical => {}
            _ => return None,
        }
        let end = relative.checked_add(stored as u64)?;
        if end > entry.stored_length
            || (block == 0 && relative != 0)
            || (remaining <= BLOCK_BYTES as u64 && end != entry.stored_length)
        {
            return None;
        }
        let position = entry.offset.checked_add(relative)?;
        position.checked_add(stored as u64)?;
        Some(Self {
            position,
            stored,
            logical,
        })
    }

    fn compressed(self) -> bool {
        self.stored < self.logical
    }
}

/// Directory state for one bounded, resumable logical read. Charge
/// `size_of::<ReadCursor>()` when retaining it between worker quanta. The cursor
/// owns no payload bytes and may be interleaved with other readers of the file.
pub struct ReadCursor {
    records: [u8; DIRECTORY_BYTES],
    first: u64,
    count: usize,
    entry: Storage,
    range: std::ops::Range<u64>,
    read_ahead: bool,
}
impl ReadCursor {
    /// Permit bounded adjacent compressed payloads to share the existing encoded
    /// scratch. Disable when another admitted request approaches its deadline.
    pub fn set_read_ahead(&mut self, enabled: bool) {
        self.read_ahead = enabled;
    }

    fn load_directory(
        &mut self,
        reader: &mut Reader<'_, impl Read + Seek, impl FnMut() -> bool>,
        directory: u64,
        block: u64,
        scratch: &ReadScratch,
    ) -> io::Result<()> {
        if (self.first..self.first + self.count as u64).contains(&block) {
            return Ok(());
        }
        if let Some(window) = &scratch.encoded
            && window.entry == self.entry
            && (window.first..window.first + window.records as u64).contains(&block)
        {
            // A new cursor can reuse the directory tail stored after the payload.
            let bytes = window.records * RECORD_BYTES;
            self.records[..bytes].copy_from_slice(&scratch.bytes[BLOCK_BYTES - bytes..BLOCK_BYTES]);
            self.first = window.first;
            self.count = window.records;
            return Ok(());
        }
        let position = block
            .checked_mul(RECORD_BYTES as u64)
            .and_then(|offset| directory.checked_add(offset))
            .ok_or_else(|| invalid("archive block record offset overflow"))?;
        let (end, limit) = if self.read_ahead {
            (self.entry.length, scratch.prefetch_records)
        } else {
            (self.range.end, MAX_RECORDS)
        };
        let count = (end.div_ceil(BLOCK_BYTES as u64) - block).min(limit as u64) as usize;
        // An interrupted read may already have overwritten the old directory.
        self.count = 0;
        reader.read_at(position, &mut self.records[..count * RECORD_BYTES])?;
        self.first = block;
        self.count = count;
        Ok(())
    }

    fn records_from(&self, block: u64) -> &[u8] {
        let index = (block - self.first) as usize;
        &self.records[index * RECORD_BYTES..self.count * RECORD_BYTES]
    }

    fn encoded_window(&self, block: u64, record: Record) -> EncodedWindow {
        let mut window = EncodedWindow {
            entry: self.entry,
            position: record.position,
            length: record.stored,
            first: block,
            records: usize::from(record.stored + RECORD_BYTES <= BLOCK_BYTES),
        };
        if self.read_ahead {
            let (records, _) = self.records_from(block).as_chunks::<RECORD_BYTES>();
            for (index, bytes) in records.iter().enumerate().skip(1) {
                let Some(next) = Record::parse(&self.entry, block + index as u64, bytes) else {
                    break;
                };
                if !next.compressed()
                    || next.position != window.position + window.length as u64
                    || next.stored + (window.records + 1) * RECORD_BYTES
                        > BLOCK_BYTES - window.length
                {
                    break;
                }
                window.length += next.stored;
                window.records += 1;
            }
        }
        window
    }
}

impl ReadScratch {
    /// Retire encoded bytes before changing the underlying archive file. Decoded
    /// content remains reusable by its content digest across archives.
    pub fn clear_encoded(&mut self) {
        self.encoded = None;
        self.prefetch_records = MAX_RECORDS;
    }
    /// Allocates exactly [`SCRATCH_BYTES`] bytes of reusable payload storage.
    pub fn new() -> Self {
        Self {
            bytes: vec![0; SCRATCH_BYTES].into_boxed_slice(),
            cached: None,
            encoded: None,
            prefetch_records: MAX_RECORDS,
        }
    }

    fn encoded_start(
        &mut self,
        reader: &mut Reader<'_, impl Read + Seek, impl FnMut() -> bool>,
        cursor: &ReadCursor,
        block: u64,
        record: Record,
    ) -> io::Result<usize> {
        if let Some(start) = self
            .encoded
            .as_ref()
            .and_then(|window| window.contains(&cursor.entry, record))
        {
            return Ok(start);
        }
        let window = cursor.encoded_window(block, record);
        self.encoded = None;
        reader.read_at(window.position, &mut self.bytes[..window.length])?;
        let bytes = window.records * RECORD_BYTES;
        self.bytes[BLOCK_BYTES - bytes..BLOCK_BYTES]
            .copy_from_slice(&cursor.records_from(block)[..bytes]);
        self.encoded = Some(window);
        Ok(0)
    }

    fn read_block(
        &mut self,
        reader: &mut Reader<'_, impl Read + Seek, impl FnMut() -> bool>,
        cursor: &mut ReadCursor,
        directory: u64,
        offset: u64,
        output: &mut [u8],
    ) -> io::Result<()> {
        let block = offset / BLOCK_BYTES as u64;
        let within = (offset % BLOCK_BYTES as u64) as usize;
        let part = within..within + output.len();
        let key = DecodedBlock {
            version: cursor.entry.version,
            length: cursor.entry.length,
            block,
        };
        if self.cached == Some(key) {
            output.copy_from_slice(&self.bytes[BLOCK_BYTES..][part]);
            return Ok(());
        }

        cursor.load_directory(reader, directory, block, self)?;
        let record = Record::parse(&cursor.entry, block, cursor.records_from(block))
            .ok_or_else(|| invalid("invalid archive block record"))?;
        self.prefetch_records =
            (BLOCK_BYTES / (record.stored + RECORD_BYTES)).clamp(1, MAX_RECORDS);
        if !record.compressed() {
            return reader.read_at(record.position + within as u64, output);
        }
        let start = self.encoded_start(reader, cursor, block, record)?;
        reader.check_cancelled()?;
        let (encoded, decoded) = self.bytes.split_at_mut(BLOCK_BYTES);
        let direct = output.len() == record.logical;
        let destination = if direct {
            &mut *output
        } else {
            // A failed decode may mutate scratch; retire its old identity first.
            self.cached = None;
            &mut decoded[..record.logical]
        };
        let written =
            lz4_flex::block::decompress_into(&encoded[start..start + record.stored], destination)
                .map_err(|error| invalid(format!("invalid archive LZ4 block: {error}")))?;
        if written != record.logical {
            return Err(invalid("archive block decoded length mismatch"));
        }
        if !direct {
            self.cached = Some(key);
            output.copy_from_slice(&decoded[part]);
        }
        Ok(())
    }
}

impl Default for ReadScratch {
    fn default() -> Self {
        Self::new()
    }
}

pub(super) fn directory_bytes(length: u64) -> Option<u64> {
    length
        .div_ceil(BLOCK_BYTES as u64)
        .checked_mul(RECORD_BYTES as u64)
}

impl Entry<'_> {
    fn storage_identity(&self) -> Storage {
        Storage {
            version: self.version,
            offset: self.offset,
            length: self.length,
            stored_length: self.stored_length,
            kind: self.storage,
        }
    }

    /// Prepare one logical range without reading payload or directory bytes.
    /// Retaining this cursor avoids rereading directory windows across quanta.
    pub fn read_cursor(&self, offset: u64, length: usize) -> io::Result<ReadCursor> {
        let end = offset
            .checked_add(length as u64)
            .filter(|end| *end <= self.length)
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "archive read lies outside logical entry",
                )
            })?;
        Ok(ReadCursor {
            records: [0; DIRECTORY_BYTES],
            first: 0,
            count: 0,
            entry: self.storage_identity(),
            range: offset..end,
            read_ahead: true,
        })
    }

    /// Reads exactly `output.len()` logical bytes beginning at `offset`.
    /// Directory records use 4 KiB of stack storage. Adjacent compressed payloads
    /// may prefetch into the existing 64 KiB encoded workspace, reusable by later
    /// requests for the same immutable entry. Logical output ownership is unchanged.
    /// Cancellation returns [`io::ErrorKind::Interrupted`] and may leave a written
    /// prefix in `output`; callers publish their result only after success.
    /// Content digests identify bytes at packaging time; range reads validate
    /// storage structure and codec output, without hashing the whole entry.
    pub fn read_range(
        &self,
        input: &mut (impl Read + Seek),
        offset: u64,
        output: &mut [u8],
        scratch: &mut ReadScratch,
        cancelled: impl FnMut() -> bool,
    ) -> io::Result<()> {
        let mut cursor = self.read_cursor(offset, output.len())?;
        self.read_range_with_cursor(input, offset, output, scratch, &mut cursor, cancelled)
    }

    /// Fill a subrange of the cursor's original range. A caller must preserve
    /// the same immutable entry and output ownership until its final quantum.
    /// File position is reestablished on each call, so other reads may intervene.
    pub fn read_range_with_cursor(
        &self,
        input: &mut (impl Read + Seek),
        mut offset: u64,
        mut output: &mut [u8],
        scratch: &mut ReadScratch,
        cursor: &mut ReadCursor,
        cancelled: impl FnMut() -> bool,
    ) -> io::Result<()> {
        if self.storage_identity() != cursor.entry
            || offset < cursor.range.start
            || offset
                .checked_add(output.len() as u64)
                .is_none_or(|end| end > cursor.range.end)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "archive read lies outside logical entry",
            ));
        }
        let mut reader = Reader {
            input,
            cancelled,
            next_position: None,
        };
        while !output.is_empty() {
            reader.check_cancelled()?;
            let size = match self.storage {
                EntryStorage::Raw => {
                    let size = output.len().min(BLOCK_BYTES);
                    let position = self
                        .offset
                        .checked_add(offset)
                        .ok_or_else(|| invalid("archive raw offset overflow"))?;
                    reader.read_at(position, &mut output[..size])?;
                    size
                }
                EntryStorage::Blocks { directory_offset } => {
                    let until_boundary = BLOCK_BYTES - (offset % BLOCK_BYTES as u64) as usize;
                    let size = output.len().min(until_boundary);
                    scratch.read_block(
                        &mut reader,
                        cursor,
                        directory_offset,
                        offset,
                        &mut output[..size],
                    )?;
                    size
                }
            };
            offset += size as u64;
            output = &mut output[size..];
        }
        reader.check_cancelled()
    }
}

// Position is local to one read call. Another request can move the shared
// descriptor before this cursor resumes, even when the directory is still hot.
struct Reader<'a, R, C> {
    input: &'a mut R,
    cancelled: C,
    next_position: Option<u64>,
}

impl<R: Read + Seek, C: FnMut() -> bool> Reader<'_, R, C> {
    fn check_cancelled(&mut self) -> io::Result<()> {
        if (self.cancelled)() {
            Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "archive read cancelled",
            ))
        } else {
            Ok(())
        }
    }

    fn read_at(&mut self, position: u64, mut output: &mut [u8]) -> io::Result<()> {
        let end = position
            .checked_add(output.len() as u64)
            .ok_or_else(|| invalid("archive read offset overflow"))?;
        if self.next_position != Some(position) {
            self.input.seek(SeekFrom::Start(position))?;
        }
        while !output.is_empty() {
            self.check_cancelled()?;
            match self.input.read(output) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "truncated archive data",
                    ));
                }
                Ok(size) => output = &mut output[size..],
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        self.next_position = Some(end);
        Ok(())
    }
}

/// Reusable input and compression buffers for one archive writer.
#[derive(Default)]
pub(super) struct WriteScratch {
    raw: Vec<u8>,
    encoded: Vec<u8>,
    #[cfg(feature = "archive-lz4hc")]
    pub(super) high_compression: bool,
}

impl WriteScratch {
    fn compress(&mut self, size: usize) -> io::Result<usize> {
        let bytes = &self.raw[..size];
        #[cfg(feature = "archive-lz4hc")]
        if self.high_compression {
            return lz4::block::compress_to_buffer(
                bytes,
                Some(lz4::block::CompressionMode::HIGHCOMPRESSION(9)),
                false,
                &mut self.encoded,
            );
        }
        lz4_flex::block::compress_into(bytes, &mut self.encoded).map_err(io::Error::other)
    }
}

/// Packaging retains directory records, never logical file content. Runtime
/// directory reads use a fixed stack batch and do not retain this list.
pub(super) fn write(
    input: &mut impl Read,
    output: &mut impl Write,
    hash: &mut blake3::Hasher,
    offset: u64,
    compress: bool,
    scratch: &mut WriteScratch,
) -> io::Result<(u64, EntryStorage, u64)> {
    scratch.raw.resize(BLOCK_BYTES, 0);
    if compress {
        scratch
            .encoded
            .resize(lz4_flex::block::get_maximum_output_size(BLOCK_BYTES), 0);
    }
    let mut records = Vec::new();
    let mut length = 0u64;
    let mut stored_length = 0u64;
    let mut has_compressed = false;
    loop {
        // Fill an independent logical block despite short reads from the source.
        let mut size = 0;
        while size < scratch.raw.len() {
            match input.read(&mut scratch.raw[size..]) {
                Ok(0) => break,
                Ok(read) => size += read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
        }
        if size == 0 {
            break;
        }
        hash.update(&scratch.raw[..size]);
        length = length
            .checked_add(size as u64)
            .ok_or_else(|| invalid("archive entry exceeds format width"))?;
        let encoded_length = if compress {
            scratch.compress(size)?
        } else {
            size
        };
        let (payload, codec) = if encoded_length < size {
            has_compressed = true;
            (&scratch.encoded[..encoded_length], 1u32)
        } else {
            (&scratch.raw[..size], 0u32)
        };
        if compress {
            let mut record = [0; RECORD_BYTES];
            record[..8].copy_from_slice(&stored_length.to_le_bytes());
            record[8..12].copy_from_slice(&(payload.len() as u32).to_le_bytes());
            record[12..].copy_from_slice(&codec.to_le_bytes());
            records.try_reserve(1).map_err(io::Error::other)?;
            records.push(record);
        }
        output.write_all(payload)?;
        stored_length = stored_length
            .checked_add(payload.len() as u64)
            .ok_or_else(|| invalid("archive payload exceeds format width"))?;
    }
    let payload_end = offset
        .checked_add(stored_length)
        .ok_or_else(|| invalid("archive payload offset overflow"))?;
    let (storage, end) = if has_compressed {
        let directory = records.as_flattened();
        let end = payload_end
            .checked_add(directory.len() as u64)
            .ok_or_else(|| invalid("archive block directory exceeds format width"))?;
        output.write_all(directory)?;
        (
            EntryStorage::Blocks {
                directory_offset: payload_end,
            },
            end,
        )
    } else {
        (EntryStorage::Raw, payload_end)
    };
    Ok((length, storage, end))
}
