use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Extra line content is shared by the transcript and its detached checkpoints.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct HistoryMedia {
    pub voices: Vec<String>,
    pub portrait: Box<[PortraitValue]>,
    pub notes: Vec<Arc<[PortraitValue]>>,
}

impl HistoryMedia {
    pub(super) fn bytes(&self) -> usize {
        size_of::<Self>()
            + self.voices.capacity() * size_of::<String>()
            + self.voices.iter().map(String::capacity).sum::<usize>()
            + self.portrait.len() * size_of::<PortraitValue>()
            + self
                .portrait
                .iter()
                .map(PortraitValue::text_bytes)
                .sum::<usize>()
            + self.notes.capacity() * size_of::<Arc<[PortraitValue]>>()
            + self
                .notes
                .iter()
                .map(|note| {
                    note.len() * size_of::<PortraitValue>()
                        + note.iter().map(PortraitValue::text_bytes).sum::<usize>()
                })
                .sum::<usize>()
    }
}

/// Preorder storage keeps checkpoint decoding independent of tree depth.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) enum PortraitValue {
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Array(u32),
    Table(u32),
}

impl PortraitValue {
    fn text_bytes(&self) -> usize {
        match self {
            Self::Text(text) => text.capacity(),
            _ => 0,
        }
    }
}
