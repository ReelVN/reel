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

mod jump;
use jump::Jump;

type Data = Arc<DataDocument>;
type Result<T> = std::result::Result<T, AdapterError>;
const STORY_FORMAT: u16 = 2;
const MISMATCH: AdapterError = AdapterError::Input("story event or state mismatch");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Site {
    site_id: String,
    occurrence: u32,
    kind: String,
    key_or_guard: String,
    state: [u8; 32],
}

impl Site {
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
    pub(in crate::aside) events: Vec<StoryEvent>,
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
            + self.events.capacity() * size_of::<StoryEvent>()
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
    events: Vec<StoryEvent>,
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
    active: Option<Chapter>,
    jump: Option<Box<Jump>>,
    track_history: bool,
}

impl StoryRunner {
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
    pub(super) fn jump_in_progress(&self) -> bool {
        self.jump.is_some()
    }
    pub(super) fn replaying_past(&self) -> bool {
        matches!(
            &self.active,
            Some(c) if self.jump.is_some() && c.setup_task.is_none() && c.cursor < c.events.len()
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

    pub(super) fn can_save(&self) -> bool {
        self.jump.is_none()
            && self.active.as_ref().is_some_and(|c| {
                c.setup_task.is_none()
                    && c.allow_save
                    && c.pending.is_some()
                    && c.recording.is_none()
                    && c.operations.is_empty()
            })
    }

    pub(super) fn can_jump(&self, group: u64) -> bool {
        self.jump.is_none()
            && self.active.as_ref().is_some_and(|c| {
                c.setup_task.is_none()
                    && c.allow_rollback
                    && c.recording.is_none()
                    && c.history.iter().any(|p| p.0 == group)
            })
    }

    pub(super) fn completed(
        &mut self,
        heap: &Heap,
        session: &mut Reading,
        outcome: &CompletionOutcome,
    ) -> Result<()> {
        if let Some(c) = self.active.as_mut()
            && let Some(site) = c.pending.take()
        {
            if self.jump.is_some() {
                c.advance();
                return Ok(());
            }
            let outcome_or_err = match outcome {
                CompletionOutcome::Advanced => Outcome::Advance,
                CompletionOutcome::Selected(key) => {
                    if let Some((range, _)) = c.future.take() {
                        c.events.truncate(c.cursor);
                        c.history.retain(|(id, _)| !range.contains(id));
                        session.reading_data.history.remove_range(range);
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
        let history = &session.reading_data.history;
        while self.history.front().is_some_and(|(id, _)| {
            history
                .first()
                .is_none_or(|g| g.interaction_id().generation() > *id)
        }) {
            self.history.pop_front();
        }
    }

    fn site(&mut self, vm: &Vm, ticket: HostTicket, kind: &str, key: &str) -> Result<Site> {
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
        let state = match &self.original {
            Some(index) if index.unchanged(vm.heap()) => index.digest,
            _ => {
                self.original
                    .insert(data::StateIndex::capture(vm.heap(), self.state)?)
                    .digest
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
                        .reading_data
                        .history
                        .prefix_through(group)
                        .ok_or(MISMATCH)?,
                    vec![],
                )
            } else {
                let revealed = match &session.reading_data.active {
                    Some(Interaction::Dialogue(d)) => {
                        d.lines().iter().map(|l| l.revealed_count).collect()
                    }
                    _ => vec![],
                };
                let mut prefix = session.reading_data.history.clone();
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
            events: self.events[..count].to_vec(),
            pending_target: pending_target.clone(),
            history_prefix,
            reading_presentation,
        })
    }
}

impl Session {
    /// Capture a pending story interaction without saving the caller or retaining VM handles.
    pub fn story_save(&mut self, devices: &MediaOutput) -> Result<StorySave> {
        self.live()?;
        self.story.settle(self.vm.heap_mut())?;
        if !self.story.can_save() {
            return Err(AdapterError::Input("story is not at a saveable input"));
        }
        let mut save =
            self.story
                .active
                .as_ref()
                .unwrap()
                .save(self.vm.heap(), &self.reading, None)?;
        save.positions = self.media.positions(devices);
        Ok(save)
    }

    /// Return to a retained history group using its completed event prefix.
    pub fn history_jump(&mut self, devices: &mut MediaOutput, group: u64) -> Result<()> {
        if !self.story.can_jump(group) {
            return Err(AdapterError::Input("rollback is unavailable"));
        }
        let save = self.story.active.as_ref().unwrap().save(
            self.vm.heap(),
            &mut self.reading,
            Some(group),
        )?;
        self.begin_jump(devices, save)?;
        self.story.jump.as_mut().unwrap().rollback = true;
        Ok(())
    }

    fn start_chapter(
        &mut self,
        play: Play,
        entry: Data,
        owner: RootOwner,
    ) -> Result<(Chapter, TaskId)> {
        let value = entry.materialize(&mut self.vm, owner, true, HashMap::new())?;
        let state = self.vm.heap_mut().add_root(owner, RootKind::Host, value)?;
        let target_fn = play.context.unwrap_or(play.function);
        let task = match self.vm.start(
            target_fn,
            &[value],
            RootOwner(self.owner.owner_id().0),
            Context::Ordinary,
        ) {
            Ok(task) => task,
            Err(err) => {
                self.vm.heap_mut().release_root(state)?;
                return Err(err.into());
            }
        };
        let setup_task = play.context.map(|_| task);
        let chapter = Chapter {
            play,
            entry,
            state,
            setup_task,
            original: None,
            events: vec![],
            cursor: 0,
            playback_counts: Default::default(),
            future: None,
            occurrences: HashMap::new(),
            next_site: None,
            pending: None,
            issuing: None,
            recording: None,
            operations: vec![],
            allow_save: true,
            allow_rollback: true,
            history: VecDeque::new(),
            chapter_start: 0,
        };
        Ok((chapter, task))
    }
    pub(super) fn dispatch_story(
        &mut self,
        ticket: HostTicket,
        kind: Kind,
    ) -> Result<NativeDispatch> {
        if self.task() != Some(ticket.task) {
            return Err(AdapterError::Input(
                "story commands require the foreground task",
            ));
        }
        let args = self.vm.host_arguments(ticket)?;
        match kind {
            Kind::StoryConfigure => {
                if self.story.active.is_some() {
                    return Err(AdapterError::Input(
                        "story.configure must be called outside an active chapter",
                    ));
                }
                let module = self.vm.program().package().functions
                    [ticket.location.code.function.index()]
                .module;
                let game_id = if args[0].same_bits(Value::NULL) {
                    let p = self.vm.program().package();
                    p.symbols[p.modules[module.index()].path.index()].clone()
                } else {
                    text::read_string(self.vm.heap(), args[0])?
                };
                let story_ver = self
                    .vm
                    .heap()
                    .as_int(args[1])
                    .ok_or(AdapterError::Input("expected an integer story version"))?;
                let context = if args[2].same_bits(Value::NULL) {
                    None
                } else {
                    let f = self.vm.unbound_function(args[2])?;
                    validate_unary_handler(self.vm.program(), f, "story context builder")?;
                    Some(f)
                };
                let resume = if args[3].same_bits(Value::NULL) {
                    None
                } else {
                    let f = self.vm.unbound_function(args[3])?;
                    validate_unary_handler(self.vm.program(), f, "story resume handler")?;
                    Some(f)
                };
                self.story.config = Some(StoryConfig {
                    game_id,
                    story_ver,
                    context,
                    resume,
                });
                self.respond_ready(ticket, Value::NULL)?;
            }
            Kind::StoryPlay => {
                Self::check_wait_context(ticket)?;
                if self.story.active.is_some() {
                    return Err(AdapterError::Input("a chapter is already active"));
                }
                let name = text::read_string(self.vm.heap(), args[0])?;
                let story_ver = if args[2].same_bits(Value::NULL) {
                    self.story.config.as_ref().map_or(1, |c| c.story_ver)
                } else {
                    self.vm
                        .heap()
                        .as_int(args[2])
                        .ok_or(AdapterError::Input("expected an integer story version"))?
                };
                let module = self.vm.program().package().functions
                    [ticket.location.code.function.index()]
                .module;
                let game_id = if args[3].same_bits(Value::NULL) {
                    if let Some(cfg) = &self.story.config {
                        cfg.game_id.clone()
                    } else {
                        let p = self.vm.program().package();
                        p.symbols[p.modules[module.index()].path.index()].clone()
                    }
                } else {
                    text::read_string(self.vm.heap(), args[3])?
                };
                let context = self.story.config.as_ref().and_then(|c| c.context);
                let chapter_id = if name.contains("::") {
                    name
                } else {
                    let p = self.vm.program().package();
                    format!(
                        "{}::{name}",
                        p.symbols[p.modules[module.index()].path.index()]
                    )
                };
                let entry = DataDocument::capture(self.vm.heap(), args[1])?;
                let function = chapter_function(&mut self.vm, &chapter_id, context, &entry)?;
                let wait = ticket.wait_id();
                let play = Play {
                    parent: Parent::Caller {
                        task: ticket.task,
                        wait,
                    },
                    function,
                    context,
                    game_id,
                    story_ver,
                    chapter_id,
                };
                self.respond(ticket, HostResponse::Pending(wait))?;
                match self.start_chapter(play, entry, self.root_owner) {
                    Ok((mut chapter, task)) => {
                        chapter.chapter_start = self.reading.next_interaction.unwrap_or(u64::MAX);
                        self.scheduler.set_main(Some(task));
                        self.story.active = Some(chapter);
                    }
                    Err(error) => {
                        let value = self.vm.heap_mut().alloc_string(&format!("{error:?}"))?;
                        self.vm
                            .complete(wait, VmCompletion::Error(NewFault::thrown(value)))?;
                    }
                }
            }
            Kind::StoryRecord => {
                self.dispatch_scope(ticket, "reel::story::record")?
            }
            _ => {
                let c = self.story.active.as_mut().ok_or(MISMATCH)?;
                if c.recording.is_some() || c.setup_task.is_some() {
                    return Err(AdapterError::Input(
                        "chapter directives are unavailable inside story.record or context setup",
                    ));
                }
                match kind {
                    Kind::AllowSave => c.allow_save = args[0].as_bool().unwrap(),
                    Kind::AllowRollback => c.allow_rollback = args[0].as_bool().unwrap(),
                    Kind::StorySite => {
                        c.next_site = Some(text::read_string(self.vm.heap(), args[0])?)
                    }
                    _ => unreachable!(),
                }
                self.respond_ready(ticket, Value::NULL)?;
            }
        }
        Ok(NativeDispatch::Ready { work: 1 })
    }

    pub(super) fn return_chapter(&mut self, delivery: DeliveryId) -> Result<bool> {
        let Some(mut chapter) = self.story.active.take() else {
            return Ok(false);
        };
        let fault = self.vm.delivery_fault(delivery)?;
        if chapter.setup_task == Some(delivery.task()) && fault.is_none() {
            let ctx = self.vm.delivery_value(delivery)?;
            let state = self.vm.heap().root_value(chapter.state)?;
            let task = match self.vm.start(
                chapter.play.function,
                &[state, ctx],
                RootOwner(self.owner.owner_id().0),
                Context::Ordinary,
            ) {
                Ok(task) => task,
                Err(error) => {
                    self.story.active = Some(chapter);
                    return Err(error.into());
                }
            };
            self.vm.discard_delivery(delivery)?;
            chapter.setup_task = None;
            self.scheduler.set_main(Some(task));
            self.story.active = Some(chapter);
            return Ok(true);
        }
        if self.story.jump.is_some() {
            self.story.active = Some(chapter);
            return Err(match fault {
                Some(fault) => AdapterError::Replay(self.describe_fault(fault)?),
                None => AdapterError::Input("chapter ended before reaching the saved interaction"),
            });
        }
        match chapter.play.parent {
            Parent::Caller { task, wait } => {
                let result = if let Some(fault) = fault {
                    // The parked native owns neither the setup nor the chapter
                    // task's fault. Preserve it as the cause at the call site.
                    VmCompletion::Error(NewFault {
                        value: self.vm.heap().fault_value(fault.id)?,
                        code: fault.code,
                        cause: Some(fault.id),
                    })
                } else {
                    VmCompletion::Ready(self.vm.delivery_value(delivery)?)
                };
                self.vm.complete(wait, result)?;
                self.vm.discard_delivery(delivery)?;
                self.scheduler.set_main(Some(task));
                self.release_chapter(chapter)?;
                Ok(true)
            }
            Parent::Resume(resume_fn) => {
                if fault.is_some() {
                    self.release_chapter(chapter)?;
                    return Ok(false);
                }
                let value = self.vm.delivery_value(delivery)?;
                let task = self.vm.start(
                    resume_fn,
                    &[value],
                    RootOwner(self.owner.owner_id().0),
                    Context::Ordinary,
                )?;
                self.vm.discard_delivery(delivery)?;
                self.scheduler.set_main(Some(task));
                self.release_chapter(chapter)?;
                Ok(true)
            }
        }
    }

    fn release_chapter(&mut self, chapter: Chapter) -> Result<()> {
        self.vm.heap_mut().release_root(chapter.state)?;
        for (_, root) in chapter.operations {
            self.vm.heap_mut().release_root(root)?;
        }
        Ok(())
    }
    pub(super) fn gate_story_call(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
        binding: &registry::Binding,
    ) -> Result<bool> {
        let foreground = self.task() == Some(ticket.task);
        let Some(c) = &mut self.story.active else {
            return Ok(false);
        };
        let is_seeking = self.story.jump.is_some();
        let symbol = binding.contract.symbol.as_str();
        let args = self.vm.host_arguments(ticket)?;
        let arg = args.first().copied();
        let op = match binding.invoke {
            Route::Native(kind) => Some(kind),
            _ => None,
        };
        // A speed override belongs to the line being replayed. All other
        // game settings affect the live host and remain forbidden.
        if let Some(jump) = &mut self.story.jump
            && matches!(op, Some(Kind::GameConfigure))
            && args.iter().enumerate().all(|(i, v)| i == 4 || v.same_bits(Value::NULL))
        {
            if !args[4].same_bits(Value::NULL) {
                jump.text_speed = game::text_speed(self.vm.heap(), args[4])?;
            }
            self.respond_ready(ticket, Value::NULL)?;
            return Ok(true);
        }
        if c.setup_task.is_some() {
            // Storage handles read-only setup requests in dispatch_save.
            // Window, locale and mixer settings belong to the live session.
            if is_seeking
                && ((matches!(binding.replay, ReplayPolicy::Forbidden)
                    && !matches!(op, Some(Kind::Save)))
                    || (matches!(op, Some(Kind::AudioGroupVolume))
                        && !args[1].same_bits(Value::NULL)))
            {
                return Err(AdapterError::Replay(format!(
                    "{}: {symbol} is forbidden during story setup",
                    self.location_text(ticket.location)
                )));
            }
            return Ok(false);
        }
        if !is_seeking && (!foreground || c.recording.is_some()) {
            return Ok(false);
        }
        match binding.replay {
            ReplayPolicy::Pure => return Ok(false),
            ReplayPolicy::Forbidden if is_seeking => {
                return Err(AdapterError::Replay(format!(
                    "{}: {symbol} is forbidden during story replay",
                    self.location_text(ticket.location)
                )));
            }
            ReplayPolicy::LiveOnly if is_seeking => {
                let value = match op {
                    Some(Kind::Activity(_) | Kind::Speech(_)) => return Ok(false),
                    Some(Kind::Transition) => {
                        self.apply_change(ticket)?;
                        return Ok(true);
                    }
                    Some(Kind::Result(results::Command::Presented)) => {
                        self.replay_presentation(None)?
                    }
                    _ => Value::NULL,
                };
                self.respond_ready(ticket, value)?;
                return Ok(true);
            }
            ReplayPolicy::Recorded if !matches!(op, Some(Kind::Choose)) => (),
            _ => return Ok(false),
        }
        if !foreground {
            // Background tasks wait on their own draft sources, outside the log.
            return if matches!(
                op,
                Some(Kind::ClockNext | Kind::Playback(media::PlaybackCall::Await))
            ) {
                Ok(false)
            } else {
                Err(AdapterError::Replay(format!(
                    "{}: background call to {symbol} during story replay",
                    self.location_text(ticket.location)
                )))
            };
        }
        if ticket.input != NativeInput::Entry || c.issuing.is_some() {
            return Ok(false);
        }
        let key = if matches!(
            op,
            Some(Kind::StoryRecord | Kind::Persistent | Kind::AssetRead)
        ) {
            text::read_string(self.vm.heap(), args[0])?
        } else {
            String::new()
        };
        let site = c.site(&self.vm, ticket, symbol, &key)?;
        if is_seeking {
            let event = c.events.get(c.cursor);
            let Some(event) = event.filter(|e| e.site == site) else {
                return Err(site.mismatch(c.cursor, event.map(|e| &e.site)));
            };
            let owner = self.root_owner;
            let response = match &event.outcome_or_err {
                Outcome::Returned(data) => {
                    HostResponse::Ready(data.restore(&mut self.vm, owner)?)
                }
                Outcome::Random(seed) => HostResponse::Ready(aside_std::allocate_random_resource(
                    self.vm.heap_mut(),
                    *seed,
                )?),
                Outcome::Error(kind, data) => HostResponse::Error(NewFault {
                    value: data.restore(&mut self.vm, owner)?,
                    code: aside_vm::FaultCode::core(*kind),
                    cause: None,
                }),
                Outcome::Geometry(result) if matches!(op, Some(Kind::Geometry)) => {
                    let result = result.clone();
                    HostResponse::Ready(self.replay_presentation(Some(&result))?)
                }
                Outcome::Operation(result) => {
                    let value = match result {
                        Ok(data) => Ok(data.restore(&mut self.vm, owner)?),
                        Err(data) => Err(data.restore(&mut self.vm, owner)?),
                    };
                    HostResponse::Ready(self.completed_operation(value)?)
                }
                _ => return Err(MISMATCH),
            };
            if let (Some(Kind::ClockNext), HostResponse::Ready(ticks)) = (op, &response) {
                self.activities
                    .replay_tick(self.vm.heap_mut(), arg.unwrap(), *ticks)?;
            }
            if matches!(op, Some(Kind::Playback(media::PlaybackCall::Await))) {
                self.media
                    .consumed(devices, self.vm.heap_mut(), arg.unwrap(), &response)?;
            }
            self.respond(ticket, response)?;
            self.story.active.as_mut().unwrap().advance();
            return Ok(true);
        }
        if matches!(op, Some(Kind::StoryRecord)) {
            c.recording = Some((ticket.frame, site));
        } else {
            c.issuing = Some((ticket.wait_id(), site));
        }
        Ok(false)
    }

    pub(super) fn record_response(
        &mut self,
        ticket: HostTicket,
        response: &mut HostResponse<'_>,
    ) -> Result<()> {
        if self.story.jump.is_some() || self.task() != Some(ticket.task) {
            return Ok(());
        }
        let Some(c) = &mut self.story.active else {
            return Ok(());
        };
        if c.setup_task.is_some() {
            return Ok(());
        }
        if matches!(
            response,
            HostResponse::CallScript { .. } | HostResponse::Continue(_) | HostResponse::Pending(_)
        ) {
            return Ok(());
        }
        let binding = self.natives.binding(ticket);
        let record = matches!(binding.invoke, Route::Native(Kind::StoryRecord));
        let Some(site) = (if record {
            c.recording
                .take_if(|(frame, _)| *frame == ticket.frame)
                .map(|p| p.1)
        } else {
            c.issuing.take().map(|p| p.1)
        }) else {
            return Ok(());
        };
        if record && c.edits(self.vm.heap(), &site)?.is_some() {
            return Err(AdapterError::Input(
                "change chapter state after story.record returns",
            ));
        }
        let heap = self.vm.heap_mut();
        let outcome_or_err = match *response {
            HostResponse::Ready(v) if binding.contract.symbol == "std::random" => {
                Outcome::Random(aside_std::random_resource_state(heap, v)?)
            }
            HostResponse::Ready(v) if !record && results::kind(heap, v).is_ok() => {
                let root = heap.add_root(self.root_owner, RootKind::Host, v)?;
                c.operations.push((c.cursor, root));
                Outcome::Advance
            }
            HostResponse::Ready(v) => Outcome::Returned(DataDocument::capture(heap, v)?),
            HostResponse::Error(e) => {
                Outcome::Error(e.code.kind, DataDocument::capture(heap, e.value)?)
            }
            HostResponse::ForwardFault(id) => Outcome::Error(
                heap.fault_info(id)?.kind,
                DataDocument::capture(heap, heap.fault_value(id)?)?,
            ),
            _ => unreachable!(),
        };
        // A callback can return (or throw) an alias of live chapter data.
        // Give the caller the same detached result it will see after a load.
        if record {
            match &outcome_or_err {
                Outcome::Returned(data) if matches!(response, HostResponse::Ready(v)
                    if v.tag() == aside_vm::ValueTag::Object) =>
                {
                    *response = HostResponse::Ready(data.restore(&mut self.vm, self.root_owner)?);
                }
                Outcome::Error(kind, data) => {
                    *response = HostResponse::Error(NewFault {
                        value: data.restore(&mut self.vm, self.root_owner)?,
                        code: aside_vm::FaultCode::core(*kind),
                        cause: None,
                    });
                }
                _ => (),
            }
        }
        c.push(site, outcome_or_err, None);
        Ok(())
    }

    pub(super) fn mark_input(
        &mut self,
        ticket: HostTicket,
        interaction: InteractionId,
        input: &story_wait::StoryInput,
    ) -> Result<()> {
        let Some(c) = &mut self.story.active else {
            return Ok(());
        };
        if c.recording.is_some() || c.setup_task.is_some() {
            return Ok(());
        }
        let key = match input {
            story_wait::StoryInput::Advance(_) => String::new(),
            story_wait::StoryInput::Choice(keys) => {
                let mut ids = keys.entries.iter().map(|e| &e.key).collect::<Vec<_>>();
                ids.sort_unstable();
                format!("{ids:?}")
            }
        };
        let site = c.site(
            &self.vm,
            ticket,
            &self.natives.binding(ticket).contract.symbol,
            &key,
        )?;
        if self.story.track_history && matches!(input, story_wait::StoryInput::Advance(_)) {
            c.history.push_back((interaction.generation(), c.cursor));
        }
        c.pending = Some(site);
        Ok(())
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
) -> Result<FunctionId> {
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
    for object in objects {
        if !matches!(vm.heap().info(object)?.kind,
            aside_vm::ObjectKind::Class | aside_vm::ObjectKind::Instance)
        {
            vm.heap_mut().freeze_collection(object)?;
        }
    }
    Ok(entry)
}
