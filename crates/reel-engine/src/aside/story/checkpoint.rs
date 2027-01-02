//! Two-tier off-heap checkpoint store for fast story rollback and chapter jumps.
//!
//! - **Hot ring**: retains the most recent `hot_capacity` interaction checkpoints
//!   so short rollbacks restore directly with zero or minimal event replay.
//! - **Coarse ring**: retains periodic checkpoints every `coarse_interval`
//!   interactions (bounded by `coarse_capacity`) so long jumps across a chapter
//!   replay only the delta from the nearest coarse checkpoint.
//! - **Memory bound**: both rings are additionally bounded by `max_bytes`.
use super::*;
use aside_vm::executor::VmSnapshot;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

/// Configuration for the two-tier off-heap story checkpoint store.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CheckpointConfig {
    /// Maximum number of recent interaction checkpoints retained in the hot ring.
    pub hot_capacity: usize,
    /// Interaction interval between coarse-ring checkpoints. Zero disables the coarse ring.
    pub coarse_interval: usize,
    /// Maximum number of checkpoints retained in the coarse ring.
    pub coarse_capacity: usize,
    /// Maximum total estimated off-heap bytes retained across both rings.
    pub max_bytes: u64,
}

impl Default for CheckpointConfig {
    fn default() -> Self {
        Self {
            hot_capacity: 6,
            coarse_interval: 128,
            coarse_capacity: 16,
            max_bytes: 64 * 1024 * 1024,
        }
    }
}

/// Summary of the current checkpoint store occupancy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CheckpointStats {
    /// Number of checkpoints currently held in the hot ring.
    pub hot_len: usize,
    /// Number of checkpoints currently held in the coarse ring.
    pub coarse_len: usize,
    /// Unique checkpoints across both rings (a checkpoint at a coarse boundary may appear in both).
    pub unique_len: usize,
    /// Total estimated off-heap bytes retained by unique checkpoints.
    pub retained_bytes: u64,
}

pub(super) struct Checkpoint {
    sequence: u64,
    pub(super) game_id: String,
    pub(super) story_ver: i64,
    pub(super) chapter_id: String,
    pub(super) chapter_start: u64,
    pub(super) entry_state: Data,
    pub(super) cursor: usize,
    pub(super) events: EventLog,
    pub(super) vm: VmSnapshot,
    pub(super) fg: foreground::ForegroundSnapshot,
    pub(super) reading: crate::ReadingForeground,
    pub(super) text_speed: f64,
    pub(super) estimated_bytes: u64,
}

impl Checkpoint {
    fn same_entry_state(&self, other: &Data) -> bool {
        if Arc::ptr_eq(&self.entry_state, other) {
            return true;
        }
        match (
            postcard::to_allocvec(&*self.entry_state),
            postcard::to_allocvec(&**other),
        ) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        }
    }

    fn matches_save(&self, save: &StorySave) -> bool {
        self.cursor <= save.events.len()
            && self.game_id == save.game_id
            && self.story_ver == save.story_ver
            && self.chapter_id == save.chapter_id
            && self.chapter_start == save.chapter_start
            && self.same_entry_state(&save.entry_state)
            && save.events.prefix_matches(&self.events, self.cursor)
    }
}

pub(super) struct CheckpointStore {
    config: CheckpointConfig,
    next_sequence: u64,
    hot: VecDeque<Rc<Checkpoint>>,
    coarse: VecDeque<Rc<Checkpoint>>,
}

impl Default for CheckpointStore {
    fn default() -> Self {
        Self::new(CheckpointConfig::default())
    }
}

impl CheckpointStore {
    pub(super) fn new(config: CheckpointConfig) -> Self {
        Self {
            config,
            next_sequence: 1,
            hot: VecDeque::new(),
            coarse: VecDeque::new(),
        }
    }

    pub(super) fn config(&self) -> CheckpointConfig {
        self.config
    }

    pub(super) fn set_config(&mut self, config: CheckpointConfig) {
        self.config = config;
        while self.hot.len() > self.config.hot_capacity {
            self.hot.pop_front();
        }
        while self.coarse.len() > self.config.coarse_capacity {
            self.coarse.pop_front();
        }
        if self.config.coarse_interval == 0 {
            self.coarse.clear();
        }
        self.enforce_byte_limit();
    }

    pub(super) fn clear(&mut self) {
        self.hot.clear();
        self.coarse.clear();
    }

    pub(super) fn stats(&self) -> CheckpointStats {
        let mut unique_len = 0usize;
        let mut retained_bytes = 0u64;
        for cp in &self.hot {
            unique_len += 1;
            retained_bytes = retained_bytes.saturating_add(cp.estimated_bytes);
        }
        for cp in &self.coarse {
            if !self.hot.iter().any(|h| Rc::ptr_eq(h, cp)) {
                unique_len += 1;
                retained_bytes = retained_bytes.saturating_add(cp.estimated_bytes);
            }
        }
        CheckpointStats {
            hot_len: self.hot.len(),
            coarse_len: self.coarse.len(),
            unique_len,
            retained_bytes,
        }
    }

    pub(super) fn should_capture(&self, cursor: usize) -> bool {
        if self.config.max_bytes == 0 {
            return false;
        }
        self.config.hot_capacity > 0
            || (self.config.coarse_capacity > 0
                && self.config.coarse_interval > 0
                && cursor.is_multiple_of(self.config.coarse_interval))
    }

    pub(super) fn record(&mut self, mut checkpoint: Checkpoint) {
        if !self.should_capture(checkpoint.cursor) {
            return;
        }
        if checkpoint.estimated_bytes > self.config.max_bytes {
            return;
        }
        checkpoint.sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.wrapping_add(1);
        let cp = Rc::new(checkpoint);

        if self.config.hot_capacity > 0 {
            if self
                .hot
                .back()
                .is_some_and(|last| last.cursor == cp.cursor && last.chapter_id == cp.chapter_id)
            {
                self.hot.pop_back();
            }
            self.hot.push_back(cp.clone());
            while self.hot.len() > self.config.hot_capacity {
                self.hot.pop_front();
            }
        }

        if self.config.coarse_capacity > 0
            && self.config.coarse_interval > 0
            && cp.cursor.is_multiple_of(self.config.coarse_interval)
        {
            if self
                .coarse
                .back()
                .is_some_and(|last| last.cursor == cp.cursor && last.chapter_id == cp.chapter_id)
            {
                self.coarse.pop_back();
            }
            self.coarse.push_back(cp);
            while self.coarse.len() > self.config.coarse_capacity {
                self.coarse.pop_front();
            }
        }

        self.enforce_byte_limit();
    }

    /// Find the checkpoint with the largest `cursor <= save.events.len()` whose
    /// chapter identity, entry state, and event prefix match `save`.
    pub(super) fn find_nearest(&self, save: &StorySave) -> Option<Rc<Checkpoint>> {
        let mut best: Option<Rc<Checkpoint>> = None;
        for cp in self.hot.iter().rev().chain(self.coarse.iter().rev()) {
            if best.as_ref().is_some_and(|b| cp.cursor <= b.cursor) {
                continue;
            }
            if cp.matches_save(save) {
                best = Some(cp.clone());
                if cp.cursor == save.events.len() {
                    break;
                }
            }
        }
        best
    }

    fn enforce_byte_limit(&mut self) {
        while self.stats().retained_bytes > self.config.max_bytes {
            let pop_hot = match (self.hot.front(), self.coarse.front()) {
                (Some(h), Some(c)) => h.sequence <= c.sequence,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            if pop_hot {
                if let Some(evicted) = self.hot.pop_front()
                    && self
                        .coarse
                        .front()
                        .is_some_and(|c| Rc::ptr_eq(c, &evicted))
                {
                    self.coarse.pop_front();
                }
            } else if let Some(evicted) = self.coarse.pop_front()
                && self.hot.front().is_some_and(|h| Rc::ptr_eq(h, &evicted))
            {
                self.hot.pop_front();
            }
        }
    }
}

impl Session {
    /// Inspect the active checkpoint store configuration.
    pub fn checkpoint_config(&self) -> CheckpointConfig {
        self.story.checkpoints.config()
    }

    /// Update the two-tier checkpoint store configuration, evicting excess entries immediately.
    pub fn set_checkpoint_config(&mut self, config: CheckpointConfig) {
        self.story.checkpoints.set_config(config);
    }

    /// Inspect current checkpoint ring occupancy and retained off-heap bytes.
    pub fn checkpoint_stats(&self) -> CheckpointStats {
        self.story.checkpoints.stats()
    }

    /// Number of story events replayed during the most recent jump.
    pub fn last_jump_replayed_events(&self) -> usize {
        self.story.last_jump_replayed_events
    }

    pub(in crate::aside) fn maybe_capture_checkpoint(&mut self) {
        if self.jumping() {
            return;
        }
        let Some(c) = &self.fg.story.active else {
            return;
        };
        if c.setup_task.is_some()
            || c.recording.is_some()
            || c.issuing.is_some()
            || !c.operations.is_empty()
            || c.pending.is_none()
            || !self.story.checkpoints.should_capture(c.cursor)
        {
            return;
        }
        let Some(fg_snapshot) = self.fg.snapshot_if_clean() else {
            return;
        };
        let Ok(vm_snapshot) = self.vm.snapshot() else {
            return;
        };
        let reading = self.reading.fg.clone();
        let estimated_bytes = vm_snapshot
            .retained_bytes()
            .saturating_add(reading.reading_data.history.retained_bytes() as u64)
            .saturating_add(c.events.backing_bytes() as u64);
        let checkpoint = Checkpoint {
            sequence: 0,
            game_id: c.play.game_id.clone(),
            story_ver: c.play.story_ver,
            chapter_id: c.play.chapter_id.clone(),
            chapter_start: c.chapter_start,
            entry_state: c.entry.clone(),
            cursor: c.cursor,
            events: c.events.clone(),
            vm: vm_snapshot,
            fg: fg_snapshot,
            reading,
            text_speed: self.game.text_speed,
            estimated_bytes,
        };
        self.story.checkpoints.record(checkpoint);
    }
}
