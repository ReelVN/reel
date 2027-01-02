//! Chunked copy-on-write story event log with O(1) structural sharing on clone.
use super::{Outcome, StoryEvent};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{SeqAccess, Visitor},
    ser::SerializeSeq,
};
use std::{
    fmt,
    ops::{Index, IndexMut},
    sync::Arc,
};

/// Number of completed story events stored in each immutable shared chunk.
pub(super) const EVENT_LOG_CHUNK_SIZE: usize = 64;

/// Copy-on-write chunked log of completed [`StoryEvent`] records.
///
/// Full blocks of [`EVENT_LOG_CHUNK_SIZE`] events are stored in immutable
/// `Arc<[StoryEvent; 64]>` chunks, while the trailing `< 64` events live in a
/// small mutable `Vec`. Cloning shares every full chunk via reference count
/// increments without copying historical events.
#[derive(Debug, Default)]
pub(in crate::aside) struct EventLog {
    chunks: Vec<Arc<[StoryEvent; EVENT_LOG_CHUNK_SIZE]>>,
    tail: Vec<StoryEvent>,
}

impl Clone for EventLog {
    fn clone(&self) -> Self {
        Self {
            chunks: self.chunks.clone(),
            tail: self.tail.clone(),
        }
    }
}

impl EventLog {
    pub(in crate::aside) fn new() -> Self {
        Self::default()
    }

    #[inline]
    pub(in crate::aside) fn len(&self) -> usize {
        self.chunks.len() * EVENT_LOG_CHUNK_SIZE + self.tail.len()
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::aside) fn is_empty(&self) -> bool {
        self.chunks.is_empty() && self.tail.is_empty()
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::aside) fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    #[cfg(test)]
    #[inline]
    pub(in crate::aside) fn tail_len(&self) -> usize {
        self.tail.len()
    }

    pub(in crate::aside) fn push(&mut self, event: StoryEvent) {
        self.tail.push(event);
        if self.tail.len() == EVENT_LOG_CHUNK_SIZE {
            let boxed_slice: Box<[StoryEvent]> = std::mem::take(&mut self.tail).into_boxed_slice();
            let boxed_array: Box<[StoryEvent; EVENT_LOG_CHUNK_SIZE]> = boxed_slice
                .try_into()
                .expect("tail flushed at exact chunk boundary");
            self.chunks.push(Arc::from(boxed_array));
        }
    }

    #[inline]
    pub(in crate::aside) fn get(&self, index: usize) -> Option<&StoryEvent> {
        let chunk = index / EVENT_LOG_CHUNK_SIZE;
        let offset = index % EVENT_LOG_CHUNK_SIZE;
        if let Some(block) = self.chunks.get(chunk) {
            Some(&block[offset])
        } else if chunk == self.chunks.len() {
            self.tail.get(offset)
        } else {
            None
        }
    }

    #[inline]
    pub(in crate::aside) fn get_mut(&mut self, index: usize) -> Option<&mut StoryEvent> {
        let chunk = index / EVENT_LOG_CHUNK_SIZE;
        let offset = index % EVENT_LOG_CHUNK_SIZE;
        if chunk < self.chunks.len() {
            Some(&mut Arc::make_mut(&mut self.chunks[chunk])[offset])
        } else if chunk == self.chunks.len() {
            self.tail.get_mut(offset)
        } else {
            None
        }
    }

    /// Truncate the log in-place to at most `new_len` events.
    pub(in crate::aside) fn truncate(&mut self, new_len: usize) {
        if new_len >= self.len() {
            return;
        }
        let chunk = new_len / EVENT_LOG_CHUNK_SIZE;
        let rem = new_len % EVENT_LOG_CHUNK_SIZE;
        if chunk == self.chunks.len() {
            self.tail.truncate(rem);
        } else {
            let tail = if rem == 0 {
                Vec::new()
            } else {
                self.chunks[chunk][..rem].to_vec()
            };
            self.chunks.truncate(chunk);
            self.tail = tail;
        }
    }

    /// Remove all events from the log.
    pub(in crate::aside) fn clear(&mut self) {
        self.chunks.clear();
        self.tail.clear();
    }

    /// Remove and return the last event, unpacking the trailing full chunk if needed.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(in crate::aside) fn pop(&mut self) -> Option<StoryEvent> {
        if let Some(event) = self.tail.pop() {
            return Some(event);
        }
        let last = self.chunks.pop()?;
        let mut unpacked = match Arc::try_unwrap(last) {
            Ok(arr) => Vec::from(arr),
            Err(shared) => shared.as_ref().to_vec(),
        };
        let event = unpacked.pop();
        self.tail = unpacked;
        event
    }

    /// Swap two events in-place, performing copy-on-write on shared chunks if needed.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(in crate::aside) fn swap(&mut self, a: usize, b: usize) {
        assert!(a < self.len() && b < self.len(), "EventLog swap out of bounds");
        if a == b {
            return;
        }
        let ca = a / EVENT_LOG_CHUNK_SIZE;
        let oa = a % EVENT_LOG_CHUNK_SIZE;
        let cb = b / EVENT_LOG_CHUNK_SIZE;
        let ob = b % EVENT_LOG_CHUNK_SIZE;
        if ca == cb {
            if ca < self.chunks.len() {
                Arc::make_mut(&mut self.chunks[ca]).swap(oa, ob);
            } else {
                self.tail.swap(oa, ob);
            }
            return;
        }
        let val_a = self[a].clone();
        let val_b = self[b].clone();
        self[a] = val_b;
        self[b] = val_a;
    }

    /// Return a structural-sharing prefix containing the first `len` events.
    pub(in crate::aside) fn prefix(&self, len: usize) -> Self {
        let len = len.min(self.len());
        let full = len / EVENT_LOG_CHUNK_SIZE;
        let rem = len % EVENT_LOG_CHUNK_SIZE;
        if full == self.chunks.len() {
            Self {
                chunks: self.chunks.clone(),
                tail: self.tail[..rem].to_vec(),
            }
        } else {
            Self {
                chunks: self.chunks[..full].to_vec(),
                tail: if rem == 0 {
                    Vec::new()
                } else {
                    self.chunks[full][..rem].to_vec()
                },
            }
        }
    }

    pub(in crate::aside) fn iter(&self) -> EventLogIter<'_> {
        self.iter_from(0)
    }

    pub(in crate::aside) fn iter_from(&self, start: usize) -> EventLogIter<'_> {
        let len = self.len();
        EventLogIter {
            log: self,
            index: start.min(len),
            len,
        }
    }

    /// Whether `self` and `other` share the exact same `Arc` chunk at `chunk_index`.
    #[cfg(test)]
    pub(in crate::aside) fn shares_chunk_with(&self, other: &Self, chunk_index: usize) -> bool {
        match (self.chunks.get(chunk_index), other.chunks.get(chunk_index)) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }

    /// Check whether the first `prefix_len` events match, short-circuiting on
    /// shared `Arc` chunks in O(1) per 64-event block.
    pub(in crate::aside) fn prefix_matches(&self, other: &Self, prefix_len: usize) -> bool {
        if self.len() < prefix_len || other.len() < prefix_len {
            return false;
        }
        let full = prefix_len / EVENT_LOG_CHUNK_SIZE;
        for chunk_idx in 0..full {
            if Arc::ptr_eq(&self.chunks[chunk_idx], &other.chunks[chunk_idx]) {
                continue;
            }
            for (a, b) in self.chunks[chunk_idx]
                .iter()
                .zip(other.chunks[chunk_idx].iter())
            {
                if !same_story_event(a, b) {
                    return false;
                }
            }
        }
        let start = full * EVENT_LOG_CHUNK_SIZE;
        for index in start..prefix_len {
            if !same_story_event(&self[index], &other[index]) {
                return false;
            }
        }
        true
    }

    /// Backing container memory (excluding dynamic heap fields inside each event).
    pub(in crate::aside) fn backing_bytes(&self) -> usize {
        self.chunks.capacity() * size_of::<Arc<[StoryEvent; EVENT_LOG_CHUNK_SIZE]>>()
            + self.chunks.len() * size_of::<[StoryEvent; EVENT_LOG_CHUNK_SIZE]>()
            + self.tail.capacity() * size_of::<StoryEvent>()
    }
}

fn same_story_event(a: &StoryEvent, b: &StoryEvent) -> bool {
    if a.site != b.site {
        return false;
    }
    let outcome_eq = match (&a.outcome_or_err, &b.outcome_or_err) {
        (Outcome::Advance, Outcome::Advance) => true,
        (Outcome::Selected(x), Outcome::Selected(y)) => x == y,
        (Outcome::Random(x), Outcome::Random(y)) => x == y,
        (Outcome::Returned(x), Outcome::Returned(y)) => {
            Arc::ptr_eq(x, y) || postcard::to_allocvec(x).ok() == postcard::to_allocvec(y).ok()
        }
        (Outcome::Error(kx, dx), Outcome::Error(ky, dy)) => {
            kx == ky
                && (Arc::ptr_eq(dx, dy)
                    || postcard::to_allocvec(dx).ok() == postcard::to_allocvec(dy).ok())
        }
        (Outcome::Operation(Ok(x)), Outcome::Operation(Ok(y)))
        | (Outcome::Operation(Err(x)), Outcome::Operation(Err(y))) => {
            Arc::ptr_eq(x, y) || postcard::to_allocvec(x).ok() == postcard::to_allocvec(y).ok()
        }
        (Outcome::Geometry(x), Outcome::Geometry(y)) => {
            postcard::to_allocvec(x).ok() == postcard::to_allocvec(y).ok()
        }
        _ => false,
    };
    if !outcome_eq {
        return false;
    }
    match (&a.edits, &b.edits) {
        (None, None) => true,
        (Some(x), Some(y)) => postcard::to_allocvec(x).ok() == postcard::to_allocvec(y).ok(),
        _ => false,
    }
}

pub(in crate::aside) struct EventLogIter<'a> {
    log: &'a EventLog,
    index: usize,
    len: usize,
}

impl<'a> Iterator for EventLogIter<'a> {
    type Item = &'a StoryEvent;

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.len {
            return None;
        }
        let item = self.log.get(self.index)?;
        self.index += 1;
        Some(item)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.len.saturating_sub(self.index);
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for EventLogIter<'_> {}

impl<'a> IntoIterator for &'a EventLog {
    type Item = &'a StoryEvent;
    type IntoIter = EventLogIter<'a>;

    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

impl FromIterator<StoryEvent> for EventLog {
    fn from_iter<T: IntoIterator<Item = StoryEvent>>(iter: T) -> Self {
        let mut log = Self::new();
        for event in iter {
            log.push(event);
        }
        log
    }
}

impl Index<usize> for EventLog {
    type Output = StoryEvent;

    #[inline]
    fn index(&self, index: usize) -> &Self::Output {
        self.get(index)
            .unwrap_or_else(|| panic!("EventLog index {index} out of bounds (len {})", self.len()))
    }
}

impl IndexMut<usize> for EventLog {
    #[inline]
    fn index_mut(&mut self, index: usize) -> &mut Self::Output {
        let len = self.len();
        self.get_mut(index)
            .unwrap_or_else(|| panic!("EventLog index {index} out of bounds (len {len})"))
    }
}

impl Serialize for EventLog {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        let mut seq = serializer.serialize_seq(Some(self.len()))?;
        for event in self.iter() {
            seq.serialize_element(event)?;
        }
        seq.end()
    }
}

impl<'de> Deserialize<'de> for EventLog {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct EventLogVisitor;

        impl<'de> Visitor<'de> for EventLogVisitor {
            type Value = EventLog;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a sequence of story events")
            }

            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut log = EventLog::new();
                while let Some(event) = seq.next_element()? {
                    log.push(event);
                }
                Ok(log)
            }
        }

        deserializer.deserialize_seq(EventLogVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aside::story::Site;

    fn sample_event(i: u32) -> StoryEvent {
        StoryEvent {
            site: Site {
                site_id: format!("scene::line_{i}"),
                occurrence: i,
                kind: "dialogue".to_owned(),
                key_or_guard: String::new(),
                state: [i as u8; 32],
            },
            outcome_or_err: if i.is_multiple_of(5) {
                Outcome::Selected(format!("opt_{i}"))
            } else {
                Outcome::Advance
            },
            edits: None,
        }
    }

    #[test]
    fn chunk_boundaries_push_index_and_iter() {
        for count in [0usize, 1, 63, 64, 65, 127, 128, 129, 200] {
            let mut log = EventLog::new();
            for i in 0..count {
                log.push(sample_event(i as u32));
            }
            assert_eq!(log.len(), count);
            assert_eq!(log.is_empty(), count == 0);
            assert_eq!(log.chunk_count(), count / EVENT_LOG_CHUNK_SIZE);
            assert_eq!(log.tail_len(), count % EVENT_LOG_CHUNK_SIZE);
            for i in 0..count {
                assert_eq!(log[i].site.occurrence, i as u32);
                assert_eq!(log.get(i).unwrap().site.occurrence, i as u32);
            }
            assert!(log.get(count).is_none());
            let collected: Vec<u32> = log.iter().map(|e| e.site.occurrence).collect();
            let expected: Vec<u32> = (0..count as u32).collect();
            assert_eq!(collected, expected);
        }
    }

    #[test]
    fn clone_and_prefix_share_full_chunks_and_cow_mutates_cleanly() {
        let mut log = EventLog::new();
        for i in 0..150u32 {
            log.push(sample_event(i));
        }
        assert_eq!(log.chunk_count(), 2);
        assert_eq!(log.tail_len(), 22);

        let cloned = log.clone();
        assert!(log.shares_chunk_with(&cloned, 0));
        assert!(log.shares_chunk_with(&cloned, 1));
        assert!(log.prefix_matches(&cloned, 150));

        // Prefix slicing across boundaries shares all full chunks in the prefix.
        let p64 = log.prefix(64);
        assert_eq!(p64.len(), 64);
        assert_eq!(p64.chunk_count(), 1);
        assert_eq!(p64.tail_len(), 0);
        assert!(log.shares_chunk_with(&p64, 0));

        let p130 = log.prefix(130);
        assert_eq!(p130.len(), 130);
        assert_eq!(p130.chunk_count(), 2);
        assert_eq!(p130.tail_len(), 2);
        assert!(log.shares_chunk_with(&p130, 0));
        assert!(log.shares_chunk_with(&p130, 1));

        let p70 = log.prefix(70);
        assert_eq!(p70.len(), 70);
        assert_eq!(p70.chunk_count(), 1);
        assert_eq!(p70.tail_len(), 6);
        assert!(log.shares_chunk_with(&p70, 0));
        assert_eq!(p70[69].site.occurrence, 69);

        // CoW mutation on chunk 0 only detaches chunk 0; chunk 1 stays shared.
        let mut mutated = log.clone();
        mutated[10].outcome_or_err = Outcome::Selected("diverged".to_owned());
        assert!(!log.shares_chunk_with(&mutated, 0));
        assert!(log.shares_chunk_with(&mutated, 1));
        assert!(matches!(log[10].outcome_or_err, Outcome::Selected(ref s) if s == "opt_10"));
        assert!(!log.prefix_matches(&mutated, 64));
        assert!(log.prefix_matches(&mutated, 10));
    }

    #[test]
    fn truncate_handles_chunk_and_tail_boundaries() {
        let mut log: EventLog = (0..135u32).map(sample_event).collect();
        let original = log.clone();

        // Truncate within tail.
        log.truncate(130);
        assert_eq!(log.len(), 130);
        assert_eq!(log.chunk_count(), 2);
        assert_eq!(log.tail_len(), 2);
        assert!(log.shares_chunk_with(&original, 0));
        assert!(log.shares_chunk_with(&original, 1));

        // Truncate to exact chunk boundary.
        log.truncate(128);
        assert_eq!(log.len(), 128);
        assert_eq!(log.chunk_count(), 2);
        assert_eq!(log.tail_len(), 0);

        // Truncate into middle of chunk 1.
        log.truncate(70);
        assert_eq!(log.len(), 70);
        assert_eq!(log.chunk_count(), 1);
        assert_eq!(log.tail_len(), 6);
        assert!(log.shares_chunk_with(&original, 0));
        assert_eq!(log[69].site.occurrence, 69);

        // Truncate to 0.
        log.truncate(0);
        assert!(log.is_empty());
        assert_eq!(log.chunk_count(), 0);
        assert_eq!(log.tail_len(), 0);
    }

    #[test]
    fn serde_round_trip_preserves_wire_format_and_events() {
        let log: EventLog = (0..130u32).map(sample_event).collect();
        let wire = postcard::to_allocvec(&log).unwrap();
        let decoded: EventLog = postcard::from_bytes(&wire).unwrap();
        assert_eq!(decoded.len(), 130);
        assert_eq!(decoded.chunk_count(), 2);
        assert_eq!(decoded.tail_len(), 2);
        assert!(log.prefix_matches(&decoded, 130));
    }
}
