use reel_package::archive::{
    ArchiveIndex, ArchiveKind, ArchiveWriter, BLOCK_BYTES, Entry, EntryStorage, ReadScratch,
};
use std::io::{self, Cursor, Read, Seek, SeekFrom};

struct Counted<R> {
    inner: R,
    position: u64,
    reads: usize,
    bytes: u64,
    directory: std::ops::Range<u64>,
    directories: usize,
}
impl<R> Counted<R> {
    fn new(inner: R, entry: &Entry<'_>) -> Self {
        let directory = match entry.storage {
            EntryStorage::Raw => 0..0,
            EntryStorage::Blocks { directory_offset } => {
                directory_offset..directory_offset + entry.length.div_ceil(BLOCK_BYTES as u64) * 16
            }
        };
        Self {
            inner,
            position: 0,
            reads: 0,
            bytes: 0,
            directory,
            directories: 0,
        }
    }
}
impl<R: Read> Read for Counted<R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(output)?;
        self.reads += 1;
        self.directories += usize::from(self.directory.contains(&self.position));
        self.position += count as u64;
        self.bytes += count as u64;
        Ok(count)
    }
}
impl<R: Seek> Seek for Counted<R> {
    fn seek(&mut self, from: SeekFrom) -> io::Result<u64> {
        self.position = self.inner.seek(from)?;
        Ok(self.position)
    }
}

#[test]
fn resumable_directory_windows_survive_interleaving_and_validate_cursor_identity() {
    let payload: Vec<u8> = (0..258 * BLOCK_BYTES + 17)
        .map(|i| (i / BLOCK_BYTES % 251) as u8)
        .collect();
    let mut writer = ArchiveWriter::new(Cursor::new(Vec::new()), ArchiveKind::Resources).unwrap();
    writer.add("large", &mut payload.as_slice()).unwrap();
    writer.add("media", &mut &b"music"[..]).unwrap();
    let bytes = writer.finish().unwrap().0.into_inner();
    let index = ArchiveIndex::read(&mut Cursor::new(&bytes)).unwrap();
    let entry = index.get("large").unwrap();
    let media = index.get("media").unwrap();
    let mut input = Counted::new(Cursor::new(&bytes), &entry);
    let mut scratch = ReadScratch::new();
    let mut cursor = entry.read_cursor(0, payload.len()).unwrap();
    let mut result = vec![0; payload.len()];
    for (block, output) in result.chunks_mut(BLOCK_BYTES).enumerate() {
        entry
            .read_range_with_cursor(
                &mut input,
                (block * BLOCK_BYTES) as u64,
                output,
                &mut scratch,
                &mut cursor,
                || false,
            )
            .unwrap();
        // A different reader changes the shared file offset between every block.
        let mut sound = [0; 5];
        media
            .read_range(&mut input, 0, &mut sound, &mut scratch, || false)
            .unwrap();
        assert_eq!(&sound, b"music");
    }
    assert_eq!(result, payload);
    assert_eq!(
        input.directories, 2,
        "259 quanta preserve the original two directory windows"
    );
    let mut wrong = entry;
    wrong.length += 1;
    assert!(
        wrong
            .read_range_with_cursor(
                &mut input,
                0,
                &mut [0; 1],
                &mut scratch,
                &mut cursor,
                || false
            )
            .is_err()
    );
    assert!(
        entry
            .read_range_with_cursor(
                &mut input,
                0,
                &mut [0; 1],
                &mut scratch,
                &mut cursor,
                || true
            )
            .is_err()
    );
    let mut small = entry.read_cursor(31, 100).unwrap();
    assert!(
        entry
            .read_range_with_cursor(
                &mut input,
                30,
                &mut [0; 1],
                &mut scratch,
                &mut small,
                || false
            )
            .is_err()
    );
    entry
        .read_range_with_cursor(
            &mut input,
            31,
            &mut result[..100],
            &mut scratch,
            &mut small,
            || false,
        )
        .unwrap();
    assert_eq!(result[..100], payload[31..131]);
}

#[test]
fn adjacent_payload_windows_reduce_physical_reads_for_independent_media_requests() {
    let payload: Vec<u8> = (0..16 * BLOCK_BYTES)
        .map(|i| (i / BLOCK_BYTES) as u8)
        .collect();
    let mut writer = ArchiveWriter::new(Cursor::new(Vec::new()), ArchiveKind::Resources).unwrap();
    writer.add("stream", &mut payload.as_slice()).unwrap();
    let bytes = writer.finish().unwrap().0.into_inner();
    let index = ArchiveIndex::read(&mut Cursor::new(&bytes)).unwrap();
    let entry = index.get("stream").unwrap();
    let mut results = Vec::new();
    for read_ahead in [false, true] {
        let mut reader = Counted::new(Cursor::new(&bytes), &entry);
        let mut scratch = ReadScratch::new();
        let mut result = vec![0; payload.len()];
        for (block, output) in result.chunks_mut(BLOCK_BYTES).enumerate() {
            let offset = (block * BLOCK_BYTES) as u64;
            let mut cursor = entry.read_cursor(offset, output.len()).unwrap();
            cursor.set_read_ahead(read_ahead);
            entry
                .read_range_with_cursor(
                    &mut reader,
                    offset,
                    output,
                    &mut scratch,
                    &mut cursor,
                    || false,
                )
                .unwrap();
        }
        assert_eq!(result, payload);
        // Cancellation wins even when the requested bytes are already cached.
        let before = reader.reads;
        assert_eq!(
            entry
                .read_range(&mut reader, 0, &mut [0; 1], &mut scratch, || true)
                .unwrap_err()
                .kind(),
            io::ErrorKind::Interrupted
        );
        assert_eq!(reader.reads, before);
        results.push((reader.reads, reader.directories, reader.bytes));
    }
    assert_eq!(results[0].0, 32);
    assert_eq!(results[1].0, 2);
    assert_eq!(results[0].1, 16);
    assert_eq!(results[1].1, 1);
    println!(
        "16 independent 64KiB media reads: no-ahead={:?}, merged={:?}; scratch={}B",
        results[0],
        results[1],
        reel_package::archive::SCRATCH_BYTES
    );
}

#[test]
fn invalid_last_record_stops_read_ahead_without_failing_its_neighbor() {
    let payload = vec![17; 2 * BLOCK_BYTES];
    let mut writer = ArchiveWriter::new(Cursor::new(Vec::new()), ArchiveKind::Resources).unwrap();
    writer.add("stream", &mut payload.as_slice()).unwrap();
    let mut bytes = writer.finish().unwrap().0.into_inner();
    let index = ArchiveIndex::read(&mut Cursor::new(&bytes)).unwrap();
    let entry = index.get("stream").unwrap();
    let EntryStorage::Blocks { directory_offset } = entry.storage else {
        unreachable!()
    };
    // The final compressed block would end one byte short of the directory.
    let directory = directory_offset as usize;
    let length = directory + 24..directory + 28;
    let stored = u32::from_le_bytes(bytes[length.clone()].try_into().unwrap());
    bytes[length].copy_from_slice(&(stored - 1).to_le_bytes());
    let mut reader = Counted::new(Cursor::new(&bytes), &entry);
    let mut scratch = ReadScratch::new();
    let mut output = [0];
    entry
        .read_range(&mut reader, 0, &mut output, &mut scratch, || false)
        .unwrap();
    assert_eq!(output, [17]);
    assert_eq!(reader.bytes, 32 + entry.stored_length - u64::from(stored));
    let error = entry
        .read_range(
            &mut reader,
            BLOCK_BYTES as u64,
            &mut output,
            &mut scratch,
            || false,
        )
        .unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
}
