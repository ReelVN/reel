//! Dialogue checkpoints belong to the session that can answer a jump request.
use super::{NativeBudget, SessionVm};
use crate::aside::queue::ChargedQueue;
use crate::{
    InteractionId, InteractionView, Session, SessionIdentity,
    aside::checkpoint::{CapturedCheckpoint, CheckpointRecord},
};
use aside_vm::Heap;

// Detached payload storage and work at a synchronous timeline switch have
// different bounds. Even very small points require lookup, transfer and drop.
const MAX_BYTES: u64 = 2 * 1024 * 1024;
const MAX_POINTS: usize = 64;

/// Proof that a specific source session supplied a jump checkpoint.
/// Drop this together with a failed candidate, leaving the source unchanged.
pub struct HistoryJump {
    source: SessionIdentity,
    group: u64,
}

#[derive(Default)]
pub(super) struct HistoryWindow {
    attempted: Option<u64>,
    records: ChargedQueue<Point>,
    bytes: u64,
}

struct Point {
    group: u64,
    checkpoint: CapturedCheckpoint,
}

impl HistoryWindow {
    pub(super) fn record(&self, group: u64) -> Option<&CheckpointRecord> {
        let index = self
            .records
            .items()
            .binary_search_by_key(&group, |point| point.group)
            .ok()?;
        Some(self.records[index].checkpoint.record())
    }

    fn begin(&mut self, group: u64) -> bool {
        if self.attempted == Some(group) {
            return false;
        }
        self.attempted = Some(group);
        // A parked parent can become current again. All later generations
        // belonged to the nested reading that has just left the foreground.
        while self
            .records
            .items()
            .back()
            .is_some_and(|point| point.group > group)
        {
            let removed = self.records.pop_back().unwrap();
            self.bytes -= removed.checkpoint.retained_bytes();
        }
        self.records
            .items()
            .back()
            .is_none_or(|point| point.group != group)
    }

    fn insert(&mut self, heap: &Heap, group: u64, checkpoint: CapturedCheckpoint) {
        let bytes = checkpoint.retained_bytes();
        if bytes > MAX_BYTES {
            return;
        }
        while self.records.len() >= MAX_POINTS || self.bytes + bytes > MAX_BYTES {
            let removed = self.records.pop_front().unwrap();
            self.bytes -= removed.checkpoint.retained_bytes();
        }
        if self.records.reserve_one(heap).is_err() {
            return;
        }
        self.bytes += bytes;
        self.records.push_reserved(Point { group, checkpoint });
    }

    fn transfer(mut self, heap: &Heap, session: &Session, through: u64) -> Self {
        let history = session.view().history;
        self.records.retain(|point| {
            point.group <= through && history.find_interaction(point.group).is_some()
        });
        if self.records.is_empty() {
            return Self::default();
        }
        // Keep the existing deque allocation. Admit it and then the newest
        // reachable points against the replacement VM before releasing charges.
        let usage = heap.budget_usage();
        if self.records.transfer_to(&usage).is_err() {
            return Self::default();
        }
        self.attempted = Some(through);
        self.bytes = 0;
        let mut discard = self.records.len();
        for point in self.records.iter_mut().rev() {
            if point.checkpoint.transfer_to(&usage).is_err() {
                break;
            }
            self.bytes += point.checkpoint.retained_bytes();
            discard -= 1;
        }
        if discard == self.records.len() {
            return Self::default();
        }
        for _ in 0..discard {
            self.records.pop_front();
        }
        self
    }
}

impl SessionVm {
    /// Whether the live story has enabled history jumps.
    pub fn tracks_history(&self) -> bool {
        self.phase.active() && self.saves.history.is_some()
    }

    /// Report the complete dialogue in the accepted frame. The host keeps the
    /// session frozen and supplies the deadline test for each bounded slice.
    /// A missed deadline or insufficient memory leaves the dialogue readable.
    pub fn remember_dialogue(
        &mut self,
        session: &Session,
        interaction: InteractionId,
        before_deadline: impl FnMut() -> bool,
    ) {
        if !self.phase.active() || session.identity() != self.owner.identity {
            return;
        }
        let Some(window) = &mut self.saves.history else {
            return;
        };
        let view = session.view();
        let Some(InteractionView::Dialogue(dialogue)) = view.interaction else {
            return;
        };
        if dialogue.id() != interaction
            || !dialogue.awaiting_advance()
            || view
                .history
                .last()
                .is_none_or(|row| row.interaction_id() != interaction)
        {
            return;
        }
        let group = interaction.generation();
        if !window.begin(group) {
            return;
        }
        if let Some(checkpoint) = self.capture_dialogue(session, before_deadline) {
            let window = self
                .saves
                .history
                .as_mut()
                .expect("capture keeps tracking enabled");
            window.insert(self.vm.heap(), group, checkpoint);
        }
    }

    fn capture_dialogue(
        &mut self,
        session: &Session,
        mut before_deadline: impl FnMut() -> bool,
    ) -> Option<CapturedCheckpoint> {
        let _timing = reel_core::profile::Scope::new(reel_core::profile::Phase::HistoryCapture);
        const SLICE_WORK: u32 = 256;
        const MAX_STORY_WORK: u32 = 2048;
        // Media charges bytes for both sampling and encoding. A queued track
        // can cost more than a thousand units even for a tiny story graph.
        const MAX_MEDIA_WORK: u32 = 16 * 1024;
        if !before_deadline() {
            return None;
        }
        let mut capture = self.capture_history_begin(session).ok()?;
        let mut story_left = MAX_STORY_WORK;
        let mut media_left = MAX_MEDIA_WORK;
        while story_left != 0 && before_deadline() {
            let work = if let Some(work) = capture.next_media_work() {
                if work > media_left {
                    break;
                }
                media_left -= work;
                work
            } else {
                let work = SLICE_WORK.min(story_left);
                story_left -= work;
                work
            };
            match capture.step(self, session, NativeBudget::Exact(work), 1024) {
                Ok(true) => return capture.finish(self).ok(),
                Ok(false) => {}
                Err(_) => break,
            }
        }
        let _ = capture.cancel(self);
        None
    }

    /// Resolve a claimed history jump against the active reading. Keep the
    /// returned token with the candidate until it is accepted or discarded.
    pub fn history_jump(
        &self,
        session: &Session,
        group: u64,
    ) -> Option<(CheckpointRecord, HistoryJump)> {
        self.live(session).ok()?;
        let checkpoint = self.saves.history.as_ref()?.record(group)?;
        let record = checkpoint.history_jump(session, group)?;
        Some((
            record,
            HistoryJump {
                source: self.owner.identity,
                group,
            },
        ))
    }

    /// Adopt reachable points after this candidate is ready and the original
    /// VM has been revoked. Ordinary slot loads start with an empty window.
    pub fn adopt_history_jump(
        &mut self,
        session: &Session,
        previous: &mut SessionVm,
        jump: HistoryJump,
    ) {
        if self.saves.history.is_none()
            || self.live(session).is_err()
            || !previous.phase.revoked()
            || previous.owner.identity != jump.source
            || self.owner.identity.session_id != jump.source.session_id
            || self.owner.identity.epoch.0 <= jump.source.epoch.0
        {
            return;
        }
        let Some(InteractionView::Dialogue(dialogue)) = session.view().interaction else {
            return;
        };
        if dialogue.id().generation() != jump.group {
            return;
        }
        if let Some(window) = previous.saves.history.take() {
            self.saves.history = Some(window.transfer(self.vm.heap(), session, jump.group));
        }
    }
}
