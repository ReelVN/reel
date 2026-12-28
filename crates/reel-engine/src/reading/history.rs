//! The transcript shares immutable pages with detached story records.
use crate::{HistoryGroup, HistoryLimits, HistoryLine, reading::HistoryMedia};
use serde::de::{SeqAccess, Visitor};
use serde::ser::SerializeSeq;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{collections::VecDeque, ops::Index, sync::Arc};

const PAGE_ROWS: usize = 32;

#[derive(Debug, Default)]
struct Page {
    rows: Vec<HistoryGroup>,
    payload_bytes: usize,
    line_count: usize,
}

impl Clone for Page {
    fn clone(&self) -> Self {
        let rows = self.rows.clone();
        let payload_bytes = rows.iter().map(group_bytes).sum();
        let line_count = rows.iter().map(|group| group.lines.len().max(1)).sum();
        Self {
            rows,
            payload_bytes,
            line_count,
        }
    }
}

/// Recent history groups in reading order, bounded by both lines and allocated bytes.
#[derive(Debug, Clone, Default)]
pub struct HistoryLog {
    pages: VecDeque<Arc<Page>>,
    len: usize,
}

impl HistoryLog {
    /// Retain the same suffix regardless of where replay entered the chapter.
    /// The usual overflow is one line at the front of the first page.
    pub(super) fn keep_lines(&mut self, limit: usize) {
        if limit == 0 {
            *self = Self::default();
            return;
        }
        let count: usize = self.pages.iter().map(|page| page.line_count).sum();
        if count <= limit {
            return;
        }
        let mut excess = count - limit;
        let mut first = 0;
        while excess > 0 {
            let lines = self[first].lines.len().max(1);
            if lines > excess {
                self.edit(first, |group| {
                    group.lines.drain(..excess);
                    group.lines.shrink_to_fit();
                });
                break;
            }
            first += 1;
            excess -= lines;
        }
        if first != 0 {
            self.retain_from(first);
        }
    }

    pub(crate) fn enforce_limits(&mut self, limits: HistoryLimits) {
        self.keep_lines(limits.max_lines);
        if self.retained_bytes() <= limits.max_bytes {
            return;
        }
        // Charge actual allocations, including pages shared with a detached save.
        let byte_limit = limits.max_bytes;
        let mut retained_any = false;
        let mut retained_bytes = 0;
        let mut first_group = self.len;
        let mut first_line = 0;
        'groups: for index in (0..self.len).rev() {
            let group = &self[index];
            let overhead = size_of::<HistoryGroup>() + group.page_locale.capacity();
            let mut first = true;
            for line in (0..group.lines.len().max(1)).rev() {
                let added = if group.lines.is_empty() {
                    0
                } else {
                    size_of::<HistoryLine>() + line_bytes(&group.lines[line])
                } + if first { overhead } else { 0 };
                if retained_any && retained_bytes + added > byte_limit {
                    break 'groups;
                }
                retained_any = true;
                retained_bytes += added;
                first_group = index;
                first_line = line;
                first = false;
            }
        }
        if first_line != 0 {
            self.edit(first_group, |group| {
                group.lines.drain(..first_line);
                group.lines.shrink_to_fit();
            });
        }
        self.retain_from(first_group);
        while self.retained_bytes() > limits.max_bytes {
            self.retain_from(1);
        }
    }

    /// Number of groups in the transcript.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether the transcript has any groups.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// All groups in reading order.
    pub fn iter(&self) -> impl Iterator<Item = &HistoryGroup> {
        self.pages.iter().flat_map(|page| page.rows.iter())
    }

    pub(crate) fn edit_last_line_media(
        &mut self,
        index: usize,
        edit: impl FnOnce(&mut HistoryMedia),
    ) {
        self.edit(index, |group| {
            let line = group.lines.last_mut().expect("retained group has a line");
            let media = line.media.get_or_insert_with(Default::default);
            edit(Arc::make_mut(media));
        });
    }

    /// Read one group by its zero-based position.
    pub fn get(&self, index: usize) -> Option<&HistoryGroup> {
        let (page, row) = self.locate(index)?;
        Some(&self.pages[page].rows[row])
    }

    /// Read the most recent group.
    pub fn last(&self) -> Option<&HistoryGroup> {
        self.get(self.len.checked_sub(1)?)
    }

    /// Read the earliest group.
    pub fn first(&self) -> Option<&HistoryGroup> {
        self.get(0)
    }

    fn locate(&self, index: usize) -> Option<(usize, usize)> {
        if index >= self.len {
            return None;
        }
        let first = self.pages.front()?.rows.len();
        if index < first {
            Some((0, index))
        } else {
            let tail = index - first;
            Some((1 + tail / PAGE_ROWS, tail % PAGE_ROWS))
        }
    }

    pub(crate) fn remove_range(&mut self, range: std::ops::Range<u64>) {
        let old = std::mem::take(self);
        for group in old
            .iter()
            .filter(|g| !range.contains(&g.interaction_id.generation))
        {
            self.reserve_append()
                .expect("rebuilding a smaller transcript");
            self.push(group.clone());
        }
    }

    pub(crate) fn edit(&mut self, index: usize, edit: impl FnOnce(&mut HistoryGroup)) {
        let (page, row) = self.locate(index).unwrap();
        let page = Arc::make_mut(&mut self.pages[page]);
        page.payload_bytes -= group_bytes(&page.rows[row]);
        page.line_count -= page.rows[row].lines.len().max(1);
        edit(&mut page.rows[row]);
        page.payload_bytes += group_bytes(&page.rows[row]);
        page.line_count += page.rows[row].lines.len().max(1);
    }

    pub(crate) fn find_interaction(&self, generation: u64) -> Option<usize> {
        let mut low = 0;
        let mut high = self.len;
        while low < high {
            let mid = low + (high - low) / 2;
            match self[mid].interaction_id.generation.cmp(&generation) {
                std::cmp::Ordering::Less => low = mid + 1,
                std::cmp::Ordering::Greater => high = mid,
                std::cmp::Ordering::Equal => return Some(mid),
            }
        }
        None
    }

    pub(crate) fn reserve_append(&mut self) -> Result<(), std::collections::TryReserveError> {
        if self
            .pages
            .back()
            .is_none_or(|page| page.rows.len() == PAGE_ROWS)
        {
            let mut page = Page::default();
            page.rows.try_reserve_exact(PAGE_ROWS)?;
            self.pages.try_reserve(1)?;
            self.pages.push_back(Arc::new(page));
        }
        let tail = Arc::make_mut(self.pages.back_mut().unwrap());
        tail.rows.try_reserve_exact(PAGE_ROWS - tail.rows.len())
    }

    pub(crate) fn push(&mut self, group: HistoryGroup) {
        let tail = Arc::make_mut(self.pages.back_mut().unwrap());
        tail.payload_bytes += group_bytes(&group);
        tail.line_count += group.lines.len().max(1);
        tail.rows.push(group);
        self.len += 1;
    }

    pub(crate) fn retain_from(&mut self, index: usize) {
        let Some((page, row)) = self.locate(index) else {
            *self = Self::default();
            return;
        };
        self.pages.drain(..page);
        if row > 0 {
            let first = Arc::make_mut(self.pages.front_mut().unwrap());
            first.payload_bytes -= first.rows[..row].iter().map(group_bytes).sum::<usize>();
            first.line_count -= first.rows[..row]
                .iter()
                .map(|group| group.lines.len().max(1))
                .sum::<usize>();
            first.rows.drain(..row);
            first.rows.shrink_to_fit();
        }
        self.pages.shrink_to_fit();
        self.len -= index;
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.pages.iter().map(|page| page.rows.capacity()).sum()
    }

    pub(crate) fn retained_bytes(&self) -> usize {
        self.pages
            .iter()
            .map(|page| page_bytes(page))
            .sum::<usize>()
            + self.pages.capacity() * size_of::<Arc<Page>>()
    }

    pub(crate) fn prefix_through(&self, generation: u64) -> Option<Self> {
        let index = self.find_interaction(generation)?;
        let (page, row) = self.locate(index)?;
        let mut prefix = Self {
            pages: self.pages.iter().take(page + 1).cloned().collect(),
            len: index + 1,
        };
        let tail = prefix.pages.back_mut().unwrap();
        if row + 1 < tail.rows.len() {
            let tail = Arc::make_mut(tail);
            tail.payload_bytes -= tail.rows[row + 1..].iter().map(group_bytes).sum::<usize>();
            tail.line_count -= tail.rows[row + 1..]
                .iter()
                .map(|group| group.lines.len().max(1))
                .sum::<usize>();
            tail.rows.truncate(row + 1);
        }
        Some(prefix)
    }
}

impl Index<usize> for HistoryLog {
    type Output = HistoryGroup;

    fn index(&self, index: usize) -> &Self::Output {
        self.get(index).expect("history group index")
    }
}

fn group_bytes(group: &HistoryGroup) -> usize {
    group.page_locale.capacity()
        + group.lines.capacity() * size_of::<HistoryLine>()
        + group.lines.iter().map(line_bytes).sum::<usize>()
}

fn line_bytes(line: &HistoryLine) -> usize {
    line.speaker_id.as_ref().map_or(0, String::capacity)
        + line.speaker_name.capacity()
        + line.content.id.capacity()
        + line.content.fallback.storage_bytes()
        + line.media.as_deref().map_or(0, HistoryMedia::bytes)
}

fn page_bytes(page: &Page) -> usize {
    size_of::<Page>() + page.rows.capacity() * size_of::<HistoryGroup>() + page.payload_bytes
}

// Store groups in reading order, independent of how live pages are shared.
impl Serialize for HistoryLog {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut sequence = serializer.serialize_seq(Some(self.len))?;
        for group in self.iter() {
            sequence.serialize_element(group)?;
        }
        sequence.end()
    }
}

impl<'de> Deserialize<'de> for HistoryLog {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Groups;
        impl<'de> Visitor<'de> for Groups {
            type Value = HistoryLog;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a sequence of history groups")
            }

            fn visit_seq<S: SeqAccess<'de>>(
                self,
                mut sequence: S,
            ) -> Result<Self::Value, S::Error> {
                let mut history = HistoryLog::default();
                while let Some(group) = sequence.next_element()? {
                    history.reserve_append().map_err(serde::de::Error::custom)?;
                    history.push(group);
                }
                Ok(history)
            }
        }
        deserializer.deserialize_seq(Groups)
    }
}
