//! Chapter entry, event recording and replay. VM tasks stay in their original heap.
use super::*;
use super::data::DataDocument;
use super::dispatch::{Kind, Route};
use super::results::geometry::Recorded as RecordedGeometry;
use aside_host::ReplayPolicy;
use aside_vm::{Heap, NewFault, bytecode as bc};
use crate::{CompletionOutcome, Interaction};
use serde::{Serialize, Deserialize};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};

mod checkpoint;
mod event_log;
mod jump;
mod session;
pub use checkpoint::{CheckpointConfig, CheckpointStats};
pub(in crate::aside) use event_log::EventLog;
use jump::Jump;

type Data = Arc<DataDocument>;
type Result<T> = std::result::Result<T, AdapterError>;
const STORY_FORMAT: u16 = 2;
const MISMATCH: AdapterError = AdapterError::Input("story event or state mismatch");

/// Strategy used when restoring a [`StorySave`] into a running session.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ReloadPolicy {
    /// Require exact story version, event log, and target site agreement.
    #[default]
    Strict,
    /// Restore the exact target when compatible; otherwise walk back to the
    /// nearest earlier compatible interaction site or restart at chapter entry.
    BestEffortNearestSite,
}

/// Resolution reported after restoring a [`StorySave`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReloadOutcome {
    /// Restored directly to the saved pending interaction.
    ExactSite {
        /// Author site of the restored interaction.
        site: String,
        /// Number of recorded events replayed before the interaction.
        events_replayed: usize,
    },
    /// Fell back to an earlier compatible interaction site in the saved event log.
    NearestSite {
        /// Author site of the earlier compatible interaction.
        site: String,
        /// Number of recorded events replayed before the fallback interaction.
        events_replayed: usize,
        /// Number of later saved events discarded by the fallback.
        dropped_events: usize,
        /// Diagnostic reason why the exact target could not be restored.
        reason: String,
    },
    /// Restarted at the chapter's entry point because no saved site remained compatible.
    ChapterEntry {
        /// Chapter identifier that was restarted.
        chapter_id: String,
        /// Diagnostic reason why replay fell back to chapter entry.
        reason: String,
    },
}

impl std::fmt::Display for ReloadOutcome {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ExactSite {
                site,
                events_replayed,
            } => write!(
                f,
                "reloaded at exact site '{site}' ({events_replayed} events replayed)"
            ),
            Self::NearestSite {
                site,
                events_replayed,
                dropped_events,
                reason,
            } => write!(
                f,
                "reloaded at nearest compatible site '{site}' ({events_replayed} events replayed, {dropped_events} dropped: {reason})"
            ),
            Self::ChapterEntry { chapter_id, reason } => {
                write!(f, "reloaded at chapter entry '{chapter_id}' ({reason})")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Site {
    site_id: String,
    occurrence: u32,
    kind: String,
    key_or_guard: String,
    state: [u8; 32],
}

impl Site {
    fn matches_without_state(&self, other: &Self) -> bool {
        self.site_id == other.site_id
            && self.occurrence == other.occurrence
            && self.kind == other.kind
            && self.key_or_guard == other.key_or_guard
    }

    fn mismatch(&self, index: usize, expected: Option<&Self>) -> AdapterError {
        let detail = match expected {
            Some(saved) if self.site_id != saved.site_id || self.kind != saved.kind
                || self.occurrence != saved.occurrence =>
            {
                format!("expected {} {} #{}", saved.site_id, saved.kind, saved.occurrence)
            }
            Some(saved) if self.key_or_guard != saved.key_or_guard => "key or choices changed".into(),
            Some(_) => "chapter state changed".into(),
            None => "unexpected event".into(),
        };
        AdapterError::Replay(format!(
            "story event {} at {} {} #{}: {detail}",
            index + 1, self.site_id, self.kind, self.occurrence
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum Outcome {
    Advance,
    Selected(String),
    Returned(Data),
    Error(FaultKind, Data),
    Random(u64),
    Operation(std::result::Result<Data, Data>),
    Geometry(RecordedGeometry),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(in crate::aside) struct StoryEvent {
    site: Site,
    outcome_or_err: Outcome,
    edits: Option<data::Edit>,
}

/// Portable chapter data. The slot codec stores the optional WebP thumbnail alongside this log.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorySave {
    /// Author identity of the game.
    pub game_id: String,
    /// Event format number, independent of author changes.
    pub format_ver: u16,
    /// Author version of the narrative calculations.
    pub story_ver: i64,
    /// Stable chapter name used by story.play.
    pub chapter_id: String,
    entry_state: Data,
    pub(in crate::aside) events: EventLog,
    pending_target: Site,
    pending_edits: Option<data::Edit>,
    chapter_start: u64,
    reading_presentation: Vec<usize>,
    positions: Vec<media::MediaPosition>,
    history_prefix: crate::reading::HistoryLog,
}

impl StorySave {
    /// Retained plain data for storage queue admission, including allocated histories.
    pub fn retained_bytes(&self) -> u64 {
        let edit = |v: &Option<data::Edit>| v.as_ref().map_or(0, data::Edit::bytes);
        let site = |s: &Site| s.site_id.capacity() + s.kind.capacity() + s.key_or_guard.capacity();
        let mut bytes = edit(&self.pending_edits)
            + site(&self.pending_target)
            + size_of::<Self>()
            + self.game_id.capacity()
            + self.chapter_id.capacity()
            + self.events.backing_bytes()
            + self.reading_presentation.capacity() * size_of::<usize>()
            + self.positions.capacity() * size_of::<media::MediaPosition>()
            + self
                .positions
                .iter()
                .map(|p| p.source.capacity())
                .sum::<usize>()
            + self.history_prefix.retained_bytes()
            + self.entry_state.retained_bytes() as usize;
        for event in &self.events {
            bytes += edit(&event.edits) + site(&event.site);
            bytes += match &event.outcome_or_err {
                Outcome::Returned(d)
                | Outcome::Error(_, d)
                | Outcome::Operation(Ok(d) | Err(d)) => d.retained_bytes() as usize,
                Outcome::Selected(key) => key.capacity(),
                Outcome::Geometry(RecordedGeometry::Measured(_)) => size_of::<NodeGeometry>(),
                _ => 0,
            };
        }
        bytes as u64
    }
    /// Number of completed events before the pending interaction.
    pub fn event_count(&self) -> usize {
        self.events.len()
    }
    /// Author site of the next input.
    pub fn pending_site(&self) -> &str {
        &self.pending_target.site_id
    }
    /// Number of retained history groups.
    pub fn history_len(&self) -> usize {
        self.history_prefix.len()
    }
    #[cfg(test)]
    pub(super) fn corrupt_target_state(&mut self) {
        self.pending_target.state[0] ^= 0xff;
    }
    /// Encode plain chapter data for the storage lane.
    pub fn write_to(
        &self,
        writer: impl std::io::Write,
    ) -> std::result::Result<(), postcard::Error> {
        postcard::to_io(self, writer).map(drop)
    }
    /// Decode an entire slot body and validate the detached data graphs once.
    pub fn decode(
        bytes: &[u8],
    ) -> std::result::Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let (save, tail): (Self, _) = postcard::take_from_bytes(bytes)?;
        if save.format_ver != STORY_FORMAT || !tail.is_empty() {
            return Err("invalid story save format".into());
        }
        Ok(save)
    }
}

#[derive(Clone)]
enum Parent {
    Caller { task: TaskId, wait: WaitId },
    Resume(FunctionId),
}

#[derive(Clone)]
struct Play {
    parent: Parent,
    function: FunctionId,
    context: Option<FunctionId>,
    game_id: String,
    chapter_id: String,
    story_ver: i64,
}
struct Chapter {
    play: Play,
    entry: Data,
    state: RootToken,
    setup_task: Option<TaskId>,
    original: Option<data::StateIndex>,
    events: EventLog,
    cursor: usize,
    playback_counts: [u32; crate::audio::AudioGroup::ALL.len() + 1],
    future: Option<(std::ops::Range<u64>, Option<Site>)>,
    occurrences: HashMap<(String, String), u32>,
    next_site: Option<String>,
    pending: Option<Site>,
    issuing: Option<(WaitId, Site)>,
    recording: Option<(aside_vm::executor::FrameId, Site)>,
    operations: Vec<(usize, RootToken)>,
    allow_save: bool,
    allow_rollback: bool,
    history: VecDeque<(u64, usize)>,
    chapter_start: u64,
    #[cfg(test)]
    state_hashes: usize,
}

#[derive(Clone)]
struct StoryConfig {
    game_id: String,
    story_ver: i64,
    context: Option<FunctionId>,
    resume: Option<FunctionId>,
}

#[derive(Default)]
pub(super) struct StoryRunner {
    config: Option<StoryConfig>,
    jump: Option<Box<Jump>>,
    checkpoints: checkpoint::CheckpointStore,
    last_jump_replayed_events: usize,
}

impl StoryRunner {
    pub(super) fn jump_in_progress(&self) -> bool {
        self.jump.is_some()
    }
    #[cfg(test)]
    pub(super) fn set_rollback(&mut self, rollback: bool) {
        self.jump.as_mut().unwrap().rollback = rollback;
    }
}

#[derive(Clone)]
struct ChapterSnapshot {
    play: Play,
    entry: Data,
    state: RootToken,
    events: EventLog,
    cursor: usize,
    playback_counts: [u32; crate::audio::AudioGroup::ALL.len() + 1],
    future: Option<(std::ops::Range<u64>, Option<Site>)>,
    occurrences: HashMap<(String, String), u32>,
    next_site: Option<String>,
    pending: Option<Site>,
    allow_save: bool,
    allow_rollback: bool,
    history: VecDeque<(u64, usize)>,
    chapter_start: u64,
}

#[derive(Clone)]
pub(super) struct StoryForegroundSnapshot {
    active: Option<ChapterSnapshot>,
    track_history: bool,
}

#[derive(Default)]
pub(super) struct StoryForeground {
    active: Option<Chapter>,
    track_history: bool,
}

impl StoryForeground {
    pub(super) fn snapshot_if_clean(&self) -> Option<StoryForegroundSnapshot> {
        let active = match &self.active {
            None => None,
            Some(c) => {
                if c.setup_task.is_some()
                    || c.recording.is_some()
                    || c.issuing.is_some()
                    || !c.operations.is_empty()
                {
                    return None;
                }
                Some(ChapterSnapshot {
                    play: c.play.clone(),
                    entry: c.entry.clone(),
                    state: c.state,
                    events: c.events.clone(),
                    cursor: c.cursor,
                    playback_counts: c.playback_counts,
                    future: c.future.clone(),
                    occurrences: c.occurrences.clone(),
                    next_site: c.next_site.clone(),
                    pending: c.pending.clone(),
                    allow_save: c.allow_save,
                    allow_rollback: c.allow_rollback,
                    history: c.history.clone(),
                    chapter_start: c.chapter_start,
                })
            }
        };
        Some(StoryForegroundSnapshot {
            active,
            track_history: self.track_history,
        })
    }

    pub(super) fn restore_snapshot(
        snapshot: &StoryForegroundSnapshot,
        heap: &Heap,
    ) -> Result<Self> {
        let active = match &snapshot.active {
            None => None,
            Some(c) => Some(Chapter {
                play: c.play.clone(),
                entry: c.entry.clone(),
                state: c.state,
                setup_task: None,
                original: Some(data::StateIndex::capture(heap, c.state)?),
                events: c.events.clone(),
                cursor: c.cursor,
                playback_counts: c.playback_counts,
                future: c.future.clone(),
                occurrences: c.occurrences.clone(),
                next_site: c.next_site.clone(),
                pending: c.pending.clone(),
                issuing: None,
                recording: None,
                operations: Vec::new(),
                allow_save: c.allow_save,
                allow_rollback: c.allow_rollback,
                history: c.history.clone(),
                chapter_start: c.chapter_start,
                #[cfg(test)]
                state_hashes: 0,
            }),
        };
        Ok(Self {
            active,
            track_history: snapshot.track_history,
        })
    }

    #[cfg(test)]
    pub(super) fn state_hash_count(&self) -> usize {
        self.active.as_ref().map_or(0, |c| c.state_hashes)
    }
    pub(super) fn event_index(&self) -> usize {
        self.active.as_ref().map_or(0, |c| c.cursor)
    }
    // One unsigned slot field identifies the event and the start within it.
    // Voices omitted during replay cannot renumber music, effects or movies.
    pub(super) fn next_playback(&mut self, group: Option<crate::audio::AudioGroup>) -> Option<u64> {
        let c = self.active.as_mut()?;
        let tracks = c.playback_counts.len();
        let lane = group.map_or(tracks - 1, |group| group as usize);
        let index = c.playback_counts[lane] as u64 * tracks as u64 + lane as u64;
        c.playback_counts[lane] += 1;
        Some((c.cursor as u64) << 32 | index)
    }
    pub(super) fn replaying_past(&self, jumping: bool) -> bool {
        matches!(
            &self.active,
            Some(c) if jumping && c.setup_task.is_none() && c.cursor < c.events.len()
        )
    }

    pub(super) fn record_completion(
        &mut self,
        heap: &Heap,
        wait: WaitId,
        result: &VmCompletion,
    ) -> Result<()> {
        if let Some(c) = &mut self.active
            && c.issuing.as_ref().is_some_and(|(id, _)| *id == wait)
        {
            let (_, site) = c.issuing.take().unwrap();
            let outcome_or_err = match *result {
                VmCompletion::Ready(value) => {
                    Outcome::Returned(DataDocument::capture(heap, value)?)
                }
                VmCompletion::Error(error) => {
                    Outcome::Error(error.code.kind, DataDocument::capture(heap, error.value)?)
                }
                _ => unreachable!(),
            };
            c.push(site, outcome_or_err, None);
        }
        Ok(())
    }
    pub(super) fn cancel_pending(&mut self, id: InteractionId) {
        if let Some(c) = &mut self.active {
            c.pending = None;
            if c.history.back().is_some_and(|p| p.0 == id.generation()) {
                c.history.pop_back();
            }
        }
    }
    pub(super) fn track_history(&mut self, enabled: bool) {
        self.track_history = enabled;
        if !enabled && let Some(c) = &mut self.active {
            c.history.clear();
        }
    }

    pub(super) fn can_save(&self, jumping: bool) -> bool {
        !jumping
            && self.active.as_ref().is_some_and(|c| {
                c.setup_task.is_none()
                    && c.allow_save
                    && c.pending.is_some()
                    && c.recording.is_none()
                    && c.operations.is_empty()
            })
    }

    pub(super) fn can_jump(&self, jumping: bool, group: u64) -> bool {
        !jumping
            && self.active.as_ref().is_some_and(|c| {
                c.setup_task.is_none()
                    && c.allow_rollback
                    && c.recording.is_none()
                    && c.history.iter().any(|p| p.0 == group)
            })
    }

    pub(super) fn completed(
        &mut self,
        jumping: bool,
        heap: &Heap,
        session: &mut Reading,
        outcome: &CompletionOutcome,
    ) -> Result<()> {
        if let Some(c) = self.active.as_mut()
            && let Some(site) = c.pending.take()
        {
            if jumping {
                c.advance();
                return Ok(());
            }
            let outcome_or_err = match outcome {
                CompletionOutcome::Advanced => Outcome::Advance,
                CompletionOutcome::Selected(key) => {
                    if let Some((range, _)) = c.future.take() {
                        c.events.truncate(c.cursor);
                        c.history.retain(|(id, _)| !range.contains(id));
                        session.fg.reading_data.history.remove_range(range);
                    }
                    Outcome::Selected(key.clone())
                }
                _ => return Ok(()),
            };
            let edits = c.edits(heap, &site)?;
            c.push(site, outcome_or_err, edits);
            c.trim(session);
        }
        Ok(())
    }

    // Capture the accepted numbers before they become typed, read-only host
    // records. Requests from UI tasks have no corresponding chapter operation.
    pub(super) fn accept_geometry(
        &mut self,
        heap: &Heap,
        request: Value,
        geometry: NodeGeometry,
    ) -> Result<()> {
        if let Some(c) = &mut self.active {
            for &(index, root) in &c.operations {
                if heap.root_value(root)?.same_bits(request) {
                    c.events[index].outcome_or_err =
                        Outcome::Geometry(RecordedGeometry::Measured(Arc::new(geometry)));
                    break;
                }
            }
        }
        Ok(())
    }

    pub(super) fn settle(&mut self, heap: &mut Heap) -> Result<()> {
        let Some(c) = &mut self.active else {
            return Ok(());
        };
        for i in (0..c.operations.len()).rev() {
            let (index, root) = c.operations[i];
            let request = heap.root_value(root)?;
            let Some(done) = results::response(heap, request)? else {
                continue;
            };
            let outcome = &mut c.events[index].outcome_or_err;
            match done {
                VmCompletion::Ready(_) if matches!(outcome, Outcome::Geometry(_)) => {}
                VmCompletion::Ready(value) => {
                    *outcome = Outcome::Operation(Ok(DataDocument::capture(heap, value)?));
                }
                VmCompletion::Error(error)
                    if results::kind(heap, request)? == results::Kind::Presentation =>
                {
                    *outcome = Outcome::Geometry(if error.code.kind == FaultKind::Cancelled {
                        RecordedGeometry::Cancelled
                    } else {
                        RecordedGeometry::Unavailable
                    });
                }
                VmCompletion::Error(error) => {
                    *outcome = Outcome::Operation(Err(DataDocument::capture(heap, error.value)?));
                }
                _ => unreachable!(),
            }
            heap.release_root(root)?;
            c.operations.swap_remove(i);
        }
        Ok(())
    }
}

impl Chapter {
    fn advance(&mut self) {
        self.cursor += 1;
        self.playback_counts.fill(0);
    }

    fn push(&mut self, site: Site, outcome_or_err: Outcome, edits: Option<data::Edit>) {
        let event = StoryEvent {
            site,
            outcome_or_err,
            edits,
        };
        if self.cursor == self.events.len() {
            self.events.push(event);
        } else {
            self.events[self.cursor] = event;
        }
        self.advance();
    }

    fn edits(&self, heap: &Heap, site: &Site) -> Result<Option<data::Edit>> {
        data::Edit::capture(
            heap,
            self.state,
            self.original.as_ref().ok_or(MISMATCH)?,
            site.state,
        )
    }

    fn trim(&mut self, session: &Reading) {
        let history = &session.fg.reading_data.history;
        while self.history.front().is_some_and(|(id, _)| {
            history
                .first()
                .is_none_or(|g| g.interaction_id().generation() > *id)
        }) {
            self.history.pop_front();
        }
    }

    fn site(
        &mut self,
        vm: &Vm,
        ticket: HostTicket,
        kind: &str,
        key: &str,
        skip_state_hash: bool,
    ) -> Result<Site> {
        let site_id = self.next_site.take().unwrap_or_else(|| {
            let p = vm.program().package();
            let f = &p.functions[ticket.location.code.function.index()];
            format!(
                "{}::{}",
                p.symbols[p.modules[f.module.index()].path.index()],
                p.symbols[f.name.index()]
            )
        });
        let kind = kind.to_owned();
        let count = self
            .occurrences
            .entry((site_id.clone(), kind.clone()))
            .or_default();
        *count += 1;
        let state = if skip_state_hash {
            [0; 32]
        } else {
            match &self.original {
                Some(index) if index.unchanged(vm.heap()) && index.digest.is_some() => {
                    index.digest.unwrap()
                }
                _ => {
                    #[cfg(test)]
                    {
                        self.state_hashes += 1;
                    }
                    self.original
                        .insert(data::StateIndex::capture(vm.heap(), self.state)?)
                        .digest
                        .unwrap()
                }
            }
        };
        Ok(Site {
            site_id,
            occurrence: *count,
            kind,
            key_or_guard: key.to_owned(),
            state,
        })
    }

    fn save(&self, heap: &Heap, session: &Reading, target: Option<u64>) -> Result<StorySave> {
        let (count, pending_target, mut history_prefix, reading_presentation) =
            if let Some(group) = target {
                let &(_, index) = self.history.iter().find(|p| p.0 == group).ok_or(MISMATCH)?;
                let site = if index == self.cursor {
                    self.pending.as_ref()
                } else {
                    self.events
                        .get(index)
                        .map(|e| &e.site)
                        .or_else(|| self.future.as_ref()?.1.as_ref())
                }
                .ok_or(MISMATCH)?;
                (
                    index,
                    site,
                    session
                        .fg.reading_data
                        .history
                        .prefix_through(group)
                        .ok_or(MISMATCH)?,
                    vec![],
                )
            } else {
                let revealed = match &session.fg.reading_data.active {
                    Some(Interaction::Dialogue(d)) => {
                        d.lines().iter().map(|l| l.revealed_count).collect()
                    }
                    _ => vec![],
                };
                let mut prefix = session.fg.reading_data.history.clone();
                if let Some((range, _)) = &self.future {
                    prefix.remove_range(range.clone());
                }
                (
                    self.cursor,
                    self.pending.as_ref().ok_or(MISMATCH)?,
                    prefix,
                    revealed,
                )
            };
        history_prefix.enforce_limits(session.history_limits());
        let pending_edits = if target.is_none() {
            self.edits(heap, pending_target)?
        } else {
            None
        };
        Ok(StorySave {
            positions: vec![],
            pending_edits,
            chapter_start: self.chapter_start,
            game_id: self.play.game_id.clone(),
            format_ver: STORY_FORMAT,
            story_ver: self.play.story_ver,
            chapter_id: self.play.chapter_id.clone(),
            entry_state: self.entry.clone(),
            events: self.events.prefix(count),
            pending_target: pending_target.clone(),
            history_prefix,
            reading_presentation,
        })
    }
}

fn validate_unary_handler(
    program: &VerifiedProgram,
    id: FunctionId,
    role: &'static str,
) -> Result<()> {
    let p = program.package();
    let f = &p.functions[id.index()];
    let sig = &p.signatures[f.signature.index()];
    if f.kind != bc::FunctionKind::Plain
        || f.context != Context::Ordinary
        || !f.captures.is_empty()
        || sig.parameters.len() != 1
        || sig.rest.is_some()
    {
        return Err(AdapterError::Input(match role {
            "story context builder" => {
                "story context builder requires a top-level function taking one state argument"
            }
            _ => "story resume handler requires a top-level function taking one result argument",
        }));
    }
    Ok(())
}

pub(super) fn chapter_module(path: &str, name: &str) -> bool {
    path == name || path.strip_prefix("game::") == Some(name)
}

/// Validate the entry and its reachable declarations before starting the chapter.
fn chapter_function(
    vm: &mut Vm,
    name: &str,
    context: Option<FunctionId>,
    state: &DataDocument,
) -> Result<(FunctionId, Vec<Value>)> {
    let program = vm.program();
    let p = program.package();
    let (path, fn_name) = name.rsplit_once("::").ok_or(MISMATCH)?;
    let target_module = p
        .modules
        .iter()
        .position(|m| chapter_module(&p.symbols[m.path.index()], path))
        .map(|i| bc::ModuleId(i as u32))
        .ok_or(AdapterError::Input("unknown chapter module"))?;
    let mut entries = p.functions.iter().enumerate().filter(|(_, f)| {
        f.module == target_module
            && f.kind == bc::FunctionKind::Plain
            && f.context == Context::Ordinary
            && f.captures.is_empty()
            && p.symbols[f.name.index()] == fn_name
    });
    let Some((index, f)) = entries.next() else {
        return Err(AdapterError::Input("unknown chapter function"));
    };
    let expected_params = if context.is_some() { 2 } else { 1 };
    let signature = &p.signatures[f.signature.index()];
    if entries.next().is_some()
        || signature.parameters.len() != expected_params
        || signature.rest.is_some()
    {
        return Err(AdapterError::Input(if context.is_some() {
            "chapter requires a unique function taking (state, context)"
        } else {
            "chapter requires a unique function taking one state argument"
        }));
    }
    let entry = FunctionId(index as u32);
    let mut seen = std::collections::HashSet::new();
    let mut functions = vec![entry];
    functions.extend(context);
    let mut statics = Vec::new();
    let mut objects = Vec::new();
    let mut visited = std::collections::HashSet::new();
    let mut inspect = |value: Value, functions: &mut Vec<FunctionId>, objects: &mut Vec<Value>| {
        use aside_vm::ObjectKind::*;
        let heap = vm.heap();
        if value.tag() == aside_vm::ValueTag::Object {
            match heap.info(value)?.kind {
                String | Bytes | BigInt => (),
                Host if heap.is_immutable_host(value)? => (),
                Class | Instance => {
                    if visited.insert(heap.handle(value)?) {
                        objects.push(value);
                    }
                }
                Closure => functions.push(vm.unbound_function(value)?),
                Dict | Array | Tuple if !heap.is_model_dict(value)? => {
                    if !heap.collection_is_readonly(value)? && visited.insert(heap.handle(value)?) {
                        objects.push(value);
                    }
                }
                _ => return Err(AdapterError::Input("chapter requires immutable module data")),
            }
        }
        Ok(())
    };
    // Walk one binding at a time so a bad nested value can be attributed
    // without storing a second provenance graph beside the shared tables.
    let mut shared = |root: Value, functions: &mut Vec<FunctionId>| -> Result<()> {
        let mut next = objects.len();
        inspect(root, functions, &mut objects)?;
        while next < objects.len() {
            let object = objects[next];
            next += 1;
            let info = vm.heap().info(object)?;
            if info.kind == aside_vm::ObjectKind::Instance {
                let heap = vm.heap();
                let (class, fields) = heap.instance_data(object)?;
                inspect(class, functions, &mut objects)?;
                for i in 0..fields {
                    if heap.instance_field_contract(object, i)?.mutable {
                        return Err(AdapterError::Input(
                            "a shared chapter instance must have immutable fields",
                        ));
                    }
                    inspect(heap.instance_field_value(object, i)?, functions, &mut objects)?;
                }
                continue;
            }
            if info.kind == aside_vm::ObjectKind::Class {
                let heap = vm.heap();
                heap.class_dependencies(object, functions, &mut statics)?;
                for cell in statics.drain(..) {
                    if heap.cell_info(cell)?.contract.mutable {
                        return Err(AdapterError::Input(
                            "chapter cannot access mutable static fields",
                        ));
                    }
                    inspect(heap.cell_read(cell)?, functions, &mut objects)?;
                }
                continue;
            }
            for i in 0..info.len {
                let value = if info.kind == aside_vm::ObjectKind::Dict {
                    vm.heap().dict_entry(object, i)?.1
                } else {
                    vm.heap().sequence_get(object, i)?
                };
                inspect(value, functions, &mut objects)?;
            }
        }
        Ok(())
    };
    // Calls on data supplied by the caller use dynamic dispatch. The chapter
    // bytecode need not name the class, even for a direct state.method() call.
    for class in state.classes() {
        if let Some(value) = vm.class_by_name(class) {
            shared(value, &mut functions)?;
        }
    }
    while let Some(id) = functions.pop() {
        if !seen.insert(id) {
            continue;
        }
        for reference in program.references(id) {
            match reference {
                bc::Reference::Global(module, global) => {
                    let invalid = |message: &str| {
                        let m = &p.modules[module.index()];
                        let name = match m.globals.get(global.index()) {
                            Some(def) => def.name,
                            None => m.imports[global.index() - m.globals.len()].name,
                        };
                        AdapterError::ChapterBinding(format!(
                            "{message} ({}::{})", p.symbols[m.path.index()], p.symbols[name.index()]
                        ))
                    };
                    if program.global_binding(module, global).map_err(|_| MISMATCH)?.mutable {
                        return Err(invalid("chapter cannot access external mutable data"));
                    }
                    shared(vm.global_value(module, global)?, &mut functions).map_err(|e| match e {
                        AdapterError::Input(message) => invalid(message),
                        other => other,
                    })?;
                }
                bc::Reference::Closure(f) | bc::Reference::Call(f) => functions.push(f),
            }
        }
    }
    // No alias changes until the reachable graph has passed admission. Frozen
    // collections are shared directly on later visits, including through cycles.
    let mut frozen = Vec::new();
    for object in objects {
        if !matches!(
            vm.heap().info(object)?.kind,
            aside_vm::ObjectKind::Class | aside_vm::ObjectKind::Instance
        ) {
            if let Err(error) = vm.heap_mut().freeze_collection(object) {
                let _ = unfreeze_collections(vm.heap_mut(), &frozen);
                return Err(error.into());
            }
            frozen.push(object);
        }
    }
    Ok((entry, frozen))
}

fn unfreeze_collections(heap: &mut Heap, collections: &[Value]) -> Result<()> {
    for &collection in collections {
        heap.unfreeze_collection(collection)?;
    }
    Ok(())
}
