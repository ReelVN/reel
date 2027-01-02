use super::{ArchiveKind, ArchiveWriter, Entry, EntryData, EntryStorage, invalid};
use std::io::{self, Read, Seek, SeekFrom, Write};

impl<W: Write + Seek> ArchiveWriter<W> {
    /// Store ordinary data as one LZ4 block when it saves space.
    pub fn add_data(&mut self, path: &str, data: &[u8]) -> io::Result<Entry<'_>> {
        if self.kind == ArchiveKind::Text {
            return self.add_raw(path, &mut &data[..]);
        }
        self.append(path, |out, offset| {
            let compressed = lz4_flex::block::compress(data);
            let payload = if compressed.len() < data.len() {
                &compressed[..]
            } else {
                data
            };
            out.write_all(payload)?;
            Ok(EntryData {
                offset,
                length: data.len() as u64,
                stored_length: payload.len() as u64,
                version: *blake3::hash(data).as_bytes(),
            })
        })
    }
}

impl Entry<'_> {
    /// Temporary bytes required by a read. Whole entries decode directly into the output.
    pub fn scratch_len(&self, len: usize) -> io::Result<usize> {
        if self.storage == EntryStorage::Raw || len == 0 {
            return Ok(0);
        }
        let decoded = if len as u64 == self.length {
            0
        } else {
            self.length
        };
        self.stored_length
            .checked_add(decoded)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| invalid("archive read exceeds addressable memory"))
    }

    /// Read the stored LZ4 block into caller-owned scratch memory.
    pub fn read_compressed(
        &self,
        input: &mut (impl Read + Seek),
        scratch: &mut [u8],
    ) -> io::Result<()> {
        if self.storage != EntryStorage::Lz4 {
            return Err(invalid("archive entry is not LZ4-compressed"));
        }
        let encoded = scratch
            .get_mut(..self.stored_length as usize)
            .ok_or_else(|| invalid("archive read requires more workspace"))?;
        input.seek(SeekFrom::Start(self.offset))?;
        input.read_exact(encoded)
    }

    /// Decompress a previously read LZ4 block from scratch memory into the requested logical range.
    pub fn decompress_range(
        &self,
        start: u64,
        output: &mut [u8],
        scratch: &mut [u8],
    ) -> io::Result<()> {
        if start
            .checked_add(output.len() as u64)
            .is_none_or(|end| end > self.length)
        {
            return Err(invalid("archive read exceeds entry length"));
        }
        if output.is_empty() {
            return Ok(());
        }
        if self.storage != EntryStorage::Lz4 {
            return Err(invalid("archive entry is not LZ4-compressed"));
        }
        let scratch = scratch
            .get_mut(..self.scratch_len(output.len())?)
            .ok_or_else(|| invalid("archive read requires more workspace"))?;
        let (encoded, full) = scratch.split_at_mut(self.stored_length as usize);
        let dest = if full.is_empty() {
            &mut output[..]
        } else {
            &mut full[..]
        };
        let n = lz4_flex::block::decompress_into(encoded, dest).map_err(io::Error::other)?;
        if n as u64 != self.length {
            return Err(invalid("LZ4 entry has wrong length"));
        }
        if !full.is_empty() {
            let start = start as usize;
            output.copy_from_slice(&full[start..start + output.len()]);
        }
        Ok(())
    }

    /// Read a logical range with caller-owned temporary storage.
    pub fn read_range(
        &self,
        input: &mut (impl Read + Seek),
        start: u64,
        output: &mut [u8],
        scratch: &mut [u8],
    ) -> io::Result<()> {
        if start
            .checked_add(output.len() as u64)
            .is_none_or(|end| end > self.length)
        {
            return Err(invalid("archive read exceeds entry length"));
        }
        if output.is_empty() {
            return Ok(());
        }
        if self.storage == EntryStorage::Raw {
            input.seek(SeekFrom::Start(self.offset + start))?;
            return input.read_exact(output);
        }
        let scratch = scratch
            .get_mut(..self.scratch_len(output.len())?)
            .ok_or_else(|| invalid("archive read requires more workspace"))?;
        self.read_compressed(input, scratch)?;
        self.decompress_range(start, output, scratch)
    }
}
