//! Bounded MP4 container header pre-scan before handing untrusted streams to `mp4`.
use mp4::Mp4Reader;
use std::io::{Read, Seek, SeekFrom};

/// Maximum admitted `moov` box size in bytes.
pub(crate) const MAX_MOOV_BYTES: u64 = 16 << 20;
/// Maximum admitted entry count for any single sample or edit table box.
pub(crate) const MAX_STBL_ENTRIES: u32 = 1_000_000;
/// Maximum aggregate entry count across all sample and edit tables in one MP4.
pub(crate) const MAX_TOTAL_TABLE_ENTRIES: u64 = 4_000_000;
const MAX_BOX_DEPTH: usize = 16;
const MAX_BOXES: usize = 4096;

struct BoxHeader {
    fourcc: [u8; 4],
    size: u64,
    payload_start: u64,
    end: u64,
}

struct ScanState {
    boxes: usize,
    total_entries: u64,
}

/// Pre-scan top-level `moov` size and nested `stbl`/`edts` entry counts against
/// strict bounds before calling [`Mp4Reader::read_header`].
pub(crate) fn read_bounded_mp4_header<R: Read + Seek>(
    mut reader: R,
    size: u64,
) -> Result<Mp4Reader<R>, String> {
    scan_mp4_bounds(&mut reader, size)?;
    reader
        .seek(SeekFrom::Start(0))
        .map_err(|error| error.to_string())?;
    Mp4Reader::read_header(reader, size).map_err(|error| error.to_string())
}

pub(crate) fn scan_mp4_bounds<R: Read + Seek>(reader: &mut R, size: u64) -> Result<(), String> {
    let mut state = ScanState {
        boxes: 0,
        total_entries: 0,
    };
    let mut offset = 0_u64;
    while offset < size {
        let header = read_box_header(reader, offset, size, &mut state)?;
        if &header.fourcc == b"moov" {
            if header.size > MAX_MOOV_BYTES {
                return Err(format!(
                    "MP4 moov box size {} exceeds limit of {MAX_MOOV_BYTES} bytes",
                    header.size
                ));
            }
            scan_container(reader, header.payload_start, header.end, 1, &mut state)?;
        }
        offset = header.end;
    }
    Ok(())
}

fn scan_container<R: Read + Seek>(
    reader: &mut R,
    start: u64,
    end: u64,
    depth: usize,
    state: &mut ScanState,
) -> Result<(), String> {
    if depth > MAX_BOX_DEPTH {
        return Err("MP4 box nesting exceeds maximum depth".into());
    }
    let mut offset = start;
    while offset < end {
        let header = read_box_header(reader, offset, end, state)?;
        match &header.fourcc {
            b"trak" | b"mdia" | b"minf" | b"stbl" | b"edts" | b"mvex" => {
                scan_container(reader, header.payload_start, header.end, depth + 1, state)?;
            }
            b"stts" | b"ctts" => {
                check_fullbox_table(reader, &header, 8, state)?;
            }
            b"stss" | b"stco" => {
                check_fullbox_table(reader, &header, 4, state)?;
            }
            b"stsc" => {
                check_fullbox_table(reader, &header, 12, state)?;
            }
            b"co64" => {
                check_fullbox_table(reader, &header, 8, state)?;
            }
            b"stsd" => {
                check_fullbox_table(reader, &header, 8, state)?;
            }
            b"elst" => {
                check_elst_table(reader, &header, state)?;
            }
            b"stsz" => {
                check_stsz_table(reader, &header, state)?;
            }
            _ => {}
        }
        offset = header.end;
    }
    Ok(())
}

fn read_box_header<R: Read + Seek>(
    reader: &mut R,
    offset: u64,
    limit: u64,
    state: &mut ScanState,
) -> Result<BoxHeader, String> {
    state.boxes = state
        .boxes
        .checked_add(1)
        .filter(|&count| count <= MAX_BOXES)
        .ok_or("MP4 box count exceeds maximum limit")?;
    if limit.saturating_sub(offset) < 8 {
        return Err("truncated MP4 box header".into());
    }
    reader
        .seek(SeekFrom::Start(offset))
        .map_err(|error| error.to_string())?;
    let mut head = [0_u8; 8];
    reader
        .read_exact(&mut head)
        .map_err(|error| error.to_string())?;
    let size32 = u32::from_be_bytes([head[0], head[1], head[2], head[3]]);
    let fourcc = [head[4], head[5], head[6], head[7]];
    let (size, header_len) = match size32 {
        0 => (limit - offset, 8_u64),
        1 => {
            if limit.saturating_sub(offset) < 16 {
                return Err("truncated MP4 extended box header".into());
            }
            let mut ext = [0_u8; 8];
            reader
                .read_exact(&mut ext)
                .map_err(|error| error.to_string())?;
            let size64 = u64::from_be_bytes(ext);
            if size64 < 16 {
                return Err("invalid MP4 extended box size".into());
            }
            (size64, 16_u64)
        }
        2..=7 => return Err("invalid MP4 box size".into()),
        n => (u64::from(n), 8_u64),
    };
    let end = offset
        .checked_add(size)
        .filter(|&box_end| box_end <= limit)
        .ok_or("MP4 box extends past container boundary")?;
    let payload_start = offset + header_len;
    Ok(BoxHeader {
        fourcc,
        size,
        payload_start,
        end,
    })
}

fn record_entries(
    fourcc: [u8; 4],
    count: u32,
    entry_bytes: u64,
    remaining_payload: u64,
    state: &mut ScanState,
) -> Result<(), String> {
    if count > MAX_STBL_ENTRIES {
        let name = std::str::from_utf8(&fourcc).unwrap_or("box");
        return Err(format!(
            "MP4 {name} entry count {count} exceeds limit of {MAX_STBL_ENTRIES}"
        ));
    }
    let required = u64::from(count)
        .checked_mul(entry_bytes)
        .ok_or("MP4 sample table size overflow")?;
    if required > remaining_payload {
        let name = std::str::from_utf8(&fourcc).unwrap_or("box");
        return Err(format!(
            "MP4 {name} entry count {count} exceeds box payload"
        ));
    }
    state.total_entries = state
        .total_entries
        .checked_add(u64::from(count))
        .filter(|&total| total <= MAX_TOTAL_TABLE_ENTRIES)
        .ok_or_else(|| {
            format!("MP4 aggregate sample table entries exceed limit of {MAX_TOTAL_TABLE_ENTRIES}")
        })?;
    Ok(())
}

fn check_fullbox_table<R: Read + Seek>(
    reader: &mut R,
    header: &BoxHeader,
    entry_bytes: u64,
    state: &mut ScanState,
) -> Result<(), String> {
    let payload_len = header.end - header.payload_start;
    if payload_len < 8 {
        return Err("truncated MP4 sample table box".into());
    }
    reader
        .seek(SeekFrom::Start(header.payload_start))
        .map_err(|error| error.to_string())?;
    let mut prefix = [0_u8; 8];
    reader
        .read_exact(&mut prefix)
        .map_err(|error| error.to_string())?;
    let count = u32::from_be_bytes([prefix[4], prefix[5], prefix[6], prefix[7]]);
    record_entries(header.fourcc, count, entry_bytes, payload_len - 8, state)
}

fn check_elst_table<R: Read + Seek>(
    reader: &mut R,
    header: &BoxHeader,
    state: &mut ScanState,
) -> Result<(), String> {
    let payload_len = header.end - header.payload_start;
    if payload_len < 8 {
        return Err("truncated MP4 edit list box".into());
    }
    reader
        .seek(SeekFrom::Start(header.payload_start))
        .map_err(|error| error.to_string())?;
    let mut prefix = [0_u8; 8];
    reader
        .read_exact(&mut prefix)
        .map_err(|error| error.to_string())?;
    let version = prefix[0];
    let entry_bytes = if version == 1 { 20 } else { 12 };
    let count = u32::from_be_bytes([prefix[4], prefix[5], prefix[6], prefix[7]]);
    record_entries(header.fourcc, count, entry_bytes, payload_len - 8, state)
}

fn check_stsz_table<R: Read + Seek>(
    reader: &mut R,
    header: &BoxHeader,
    state: &mut ScanState,
) -> Result<(), String> {
    let payload_len = header.end - header.payload_start;
    if payload_len < 12 {
        return Err("truncated MP4 stsz box".into());
    }
    reader
        .seek(SeekFrom::Start(header.payload_start))
        .map_err(|error| error.to_string())?;
    let mut prefix = [0_u8; 12];
    reader
        .read_exact(&mut prefix)
        .map_err(|error| error.to_string())?;
    let sample_size = u32::from_be_bytes([prefix[4], prefix[5], prefix[6], prefix[7]]);
    let sample_count = u32::from_be_bytes([prefix[8], prefix[9], prefix[10], prefix[11]]);
    if sample_size == 0 {
        record_entries(header.fourcc, sample_count, 4, payload_len - 12, state)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn box_bytes(fourcc: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let len = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(len as usize);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(fourcc);
        out.extend_from_slice(payload);
        out
    }

    fn wrap_stbl(leaf: Vec<u8>) -> Vec<u8> {
        let stbl = box_bytes(b"stbl", &leaf);
        let minf = box_bytes(b"minf", &stbl);
        let mdia = box_bytes(b"mdia", &minf);
        let trak = box_bytes(b"trak", &mdia);
        box_bytes(b"moov", &trak)
    }

    #[test]
    fn rejects_forged_stbl_entry_count_before_header_parse() {
        // Forged stts box claiming 0x7FFF_FFFF entries in a tiny 16-byte box.
        let mut payload = vec![0_u8; 8];
        payload[4..8].copy_from_slice(&0x7FFF_FFFF_u32.to_be_bytes());
        let mp4 = wrap_stbl(box_bytes(b"stts", &payload));
        let err = read_bounded_mp4_header(Cursor::new(&mp4), mp4.len() as u64).unwrap_err();
        assert!(
            err.contains("stts") && err.contains("exceeds"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_forged_stsz_entry_count_when_sample_size_is_zero() {
        let mut payload = vec![0_u8; 12];
        // sample_size = 0, sample_count = 500_000 (no actual sample bytes follow)
        payload[8..12].copy_from_slice(&500_000_u32.to_be_bytes());
        let mp4 = wrap_stbl(box_bytes(b"stsz", &payload));
        let err = scan_mp4_bounds(&mut Cursor::new(&mp4), mp4.len() as u64).unwrap_err();
        assert!(
            err.contains("stsz") && err.contains("exceeds"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn rejects_oversized_moov_box_using_extended_64bit_size() {
        let forged_size = MAX_MOOV_BYTES + 1;
        let mut buf = Vec::new();
        buf.extend_from_slice(&1_u32.to_be_bytes());
        buf.extend_from_slice(b"moov");
        buf.extend_from_slice(&forged_size.to_be_bytes());
        // Pass forged_size as stream size so boundary check passes and moov cap trips.
        let err = scan_mp4_bounds(&mut Cursor::new(&buf), forged_size).unwrap_err();
        assert!(
            err.contains("moov") && err.contains("exceeds"),
            "unexpected error: {err}"
        );
    }

    #[test]
    fn handles_extended_64bit_and_open_ended_boxes() {
        // Extended 64-bit ftyp box followed by open-ended (size == 0) moov box with valid empty stts.
        let mut stream = Vec::new();
        let ftyp_payload = b"isom\0\0\0\0isom";
        let ftyp_size = (16 + ftyp_payload.len()) as u64;
        stream.extend_from_slice(&1_u32.to_be_bytes());
        stream.extend_from_slice(b"ftyp");
        stream.extend_from_slice(&ftyp_size.to_be_bytes());
        stream.extend_from_slice(ftyp_payload);

        // Open-ended moov (size == 0) containing trak -> mdia -> minf -> stbl -> stts(0 entries).
        let stts = box_bytes(b"stts", &[0_u8; 8]);
        let stbl = box_bytes(b"stbl", &stts);
        let minf = box_bytes(b"minf", &stbl);
        let mdia = box_bytes(b"mdia", &minf);
        let trak = box_bytes(b"trak", &mdia);
        stream.extend_from_slice(&0_u32.to_be_bytes());
        stream.extend_from_slice(b"moov");
        stream.extend_from_slice(&trak);

        assert_eq!(
            scan_mp4_bounds(&mut Cursor::new(&stream), stream.len() as u64),
            Ok(())
        );
    }
}
