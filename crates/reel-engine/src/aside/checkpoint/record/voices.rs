//! Sparse line media after the self-delimiting typed graph.
use crate::reading::{HistoryLog, HistoryMedia, PortraitValue};
use serde::{Deserialize, Serialize, Serializer, ser::SerializeSeq};
use std::io::Write;

const LEGACY_TAG: &[u8] = b"VOX1";
const TAG: &[u8] = b"HMD2";
const FIRST_MEDIA_TAG: &[u8] = b"HMD1";

#[derive(Deserialize)]
struct PreviousMedia {
    voices: Vec<String>,
    portrait: Box<[PortraitValue]>,
}

struct Entries<'a> {
    history: &'a HistoryLog,
    count: usize,
}

impl Serialize for Entries<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut entries = serializer.serialize_seq(Some(self.count))?;
        for entry in self.history.media_entries() {
            entries.serialize_element(&entry)?;
        }
        entries.end()
    }
}

pub(super) fn write(
    history: &HistoryLog,
    writer: &mut impl Write,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let count = history.media_entries().count();
    if count != 0 {
        writer.write_all(TAG)?;
        postcard::to_io(&Entries { history, count }, writer)?;
    }
    Ok(())
}

pub(super) fn read(
    history: &mut HistoryLog,
    bytes: &[u8],
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    if let Some(tail) = bytes.strip_prefix(TAG) {
        let (entries, remaining): (Vec<(u64, usize, HistoryMedia)>, _) =
            postcard::take_from_bytes(tail)?;
        if !remaining.is_empty() {
            return Err("unexpected data after checkpoint line media".into());
        }
        for (group, index, media) in entries {
            if !history.restore_media(group, index, media) {
                return Err("media history line missing or repeated".into());
            }
        }
    } else if let Some(tail) = bytes.strip_prefix(FIRST_MEDIA_TAG) {
        let (entries, remaining): (Vec<(u64, usize, PreviousMedia)>, _) =
            postcard::take_from_bytes(tail)?;
        if !remaining.is_empty() {
            return Err("unexpected data after checkpoint line media".into());
        }
        for (group, index, media) in entries {
            if !history.restore_media(
                group,
                index,
                HistoryMedia {
                    voices: media.voices,
                    portrait: media.portrait,
                    notes: Vec::new(),
                },
            ) {
                return Err("media history line missing or repeated".into());
            }
        }
    } else if let Some(tail) = bytes.strip_prefix(LEGACY_TAG) {
        let (entries, remaining): (Vec<(u64, usize, &str)>, _) = postcard::take_from_bytes(tail)?;
        if !remaining.is_empty() {
            return Err("unexpected data after checkpoint voice paths".into());
        }
        for (group, index, path) in entries {
            if !history.restore_voice(group, index, path) {
                return Err("voice history line missing or repeated".into());
            }
        }
    } else {
        return Err("unknown checkpoint extension".into());
    }
    Ok(())
}
