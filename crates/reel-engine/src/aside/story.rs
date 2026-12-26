//! Chapter entry, event recording and replay. VM tasks stay in their original heap.
use super::*;
use super::data::DataDocument;
use super::dispatch::{Kind, Route};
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
const MISMATCH: AdapterError = AdapterError::Input("story event, state or version mismatch");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Site {
    site_id: String,
    occurrence: u32,
    kind: String,
    key_or_guard: String,
    state: [u8; 32],
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum Outcome {
    Advance,
    Selected(String),
    Returned(Data),
    Error(FaultKind, Data),
    Random(u64),
    Operation(std::result::Result<Data, Data>),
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
        if save.format_ver != 2 || !tail.is_empty() {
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
    original: data::ObjectIds,
    events: Vec<StoryEvent>,
    cursor: usize,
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
    module: bc::ModuleId,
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
                c.cursor += 1;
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

    pub(super) fn settle(&mut self, heap: &mut Heap) -> Result<()> {
        let Some(c) = &mut self.active else {
            return Ok(());
        };
        for i in (0..c.operations.len()).rev() {
            let (index, root) = c.operations[i];
            let Some(done) = results::response(heap, heap.root_value(root)?)? else {
                continue;
            };
            let data = match done {
                VmCompletion::Ready(value) => Ok(DataDocument::capture(heap, value)?),
                VmCompletion::Error(error) => Err(DataDocument::capture(heap, error.value)?),
                _ => unreachable!(),
            };
            c.events[index].outcome_or_err = Outcome::Operation(data);
            heap.release_root(root)?;
            c.operations.swap_remove(i);
        }
        Ok(())
    }
}

impl Chapter {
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
        self.cursor += 1;
    }

    fn edits(&self, heap: &Heap, site: &Site) -> Result<Option<data::Edit>> {
        data::Edit::capture(heap, self.state, &self.original, site.state)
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
        let (state, ids) = DataDocument::indexed(vm.heap(), vm.heap().root_value(self.state)?)?;
        self.original = ids;
        Ok(Site {
            site_id,
            occurrence: *count,
            kind,
            key_or_guard: key.to_owned(),
            state: state.digest()?,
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
            format_ver: 2,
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
            original: HashMap::new(),
            events: vec![],
            cursor: 0,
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
                    module,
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
                let chapter_id = text::read_string(self.vm.heap(), args[0])?;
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
                let function =
                    chapter_function(&self.vm, module, &chapter_id, context.is_some())?;
                let entry = DataDocument::capture(self.vm.heap(), args[1])?;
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
            Kind::StoryRecord if self.story.active.is_some() => {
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
        if chapter.setup_task == Some(delivery.task()) {
            if let Some(fault) = self.vm.delivery_fault(delivery)? {
                if self.story.jump.is_some() {
                    self.story.active = Some(chapter);
                    return Err(MISMATCH);
                }
                return match chapter.play.parent {
                    Parent::Caller { task, wait } => {
                        self.vm
                            .complete(wait, VmCompletion::ForwardFault(fault.id))?;
                        self.vm.discard_delivery(delivery)?;
                        self.scheduler.set_main(Some(task));
                        self.release_chapter(chapter)?;
                        Ok(true)
                    }
                    Parent::Resume(_) => {
                        self.release_chapter(chapter)?;
                        Ok(false)
                    }
                };
            }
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
            return Err(MISMATCH);
        }
        let fault = self.vm.delivery_fault(delivery)?;
        match chapter.play.parent {
            Parent::Caller { task, wait } => {
                let result = if let Some(fault) = fault {
                    VmCompletion::ForwardFault(fault.id)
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
        if c.setup_task.is_some() {
            return Ok(false);
        }
        let is_seeking = self.story.jump.is_some();
        let symbol = binding.contract.symbol.as_str();
        let args = self.vm.host_arguments(ticket)?;
        let arg = args.first().copied();
        let op = match binding.invoke {
            Route::Native(kind) => Some(kind),
            _ => None,
        };
        if !is_seeking && (!foreground || c.recording.is_some()) {
            return Ok(false);
        }
        match binding.replay {
            ReplayPolicy::Pure => return Ok(false),
            ReplayPolicy::Forbidden if is_seeking => {
                return Err(AdapterError::Input(
                    "operation forbidden during story replay",
                ));
            }
            ReplayPolicy::LiveOnly if is_seeking => {
                let value = match op {
                    Some(Kind::Activity(_)) => return Ok(false),
                    Some(Kind::Transition) => {
                        self.apply_change(ticket)?;
                        return Ok(true);
                    }
                    Some(Kind::AudioDuck) => args[0],
                    Some(Kind::Result(results::Command::Presented)) => {
                        self.completed_operation(Ok(Value::NULL))?
                    }
                    Some(Kind::Speech(_)) => Value::bool(true),
                    _ => Value::NULL,
                };
                self.respond_ready(ticket, value)?;
                return Ok(true);
            }
            ReplayPolicy::Recorded if !matches!(op, Some(Kind::Choose)) => (),
            _ => return Ok(false),
        }
        if !foreground {
            return Err(MISMATCH);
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
            let event = c
                .events
                .get(c.cursor)
                .filter(|e| e.site == site)
                .ok_or(MISMATCH)?;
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
                Outcome::Operation(result) => {
                    let value = match result {
                        Ok(data) => Ok(data.restore(&mut self.vm, owner)?),
                        Err(data) => Err(data.restore(&mut self.vm, owner)?),
                    };
                    HostResponse::Ready(self.completed_operation(value)?)
                }
                _ => return Err(MISMATCH),
            };
            if matches!(op, Some(Kind::Playback(media::PlaybackCall::Await))) {
                self.media
                    .consumed(devices, self.vm.heap_mut(), arg.unwrap(), &response)?;
            }
            self.respond(ticket, response)?;
            self.story.active.as_mut().unwrap().cursor += 1;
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
        response: &HostResponse<'_>,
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
            HostResponse::Ready(v) if results::kind(heap, v).is_ok() => {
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

fn is_pure_immutable(heap: &Heap, value: Value) -> bool {
    match value.tag() {
        aside_vm::ValueTag::Null
        | aside_vm::ValueTag::Bool
        | aside_vm::ValueTag::Int
        | aside_vm::ValueTag::Float => true,
        aside_vm::ValueTag::Object => {
            let Ok(info) = heap.info(value) else {
                return false;
            };
            match info.kind {
                aside_vm::ObjectKind::String | aside_vm::ObjectKind::Bytes => true,
                aside_vm::ObjectKind::Tuple => (0..info.len).all(|i| {
                    heap.sequence_get(value, i)
                        .is_ok_and(|item| is_pure_immutable(heap, item))
                }),
                _ => false,
            }
        }
    }
}

/// Evaluate the reachable bytecode declarations before executing a chapter.
/// The state argument is detached. Immutable scalars, functions and pure classes may cross.
fn chapter_function(
    vm: &aside_vm::executor::Vm,
    module: bc::ModuleId,
    name: &str,
    has_context: bool,
) -> Result<FunctionId> {
    let program = vm.program();
    let p = program.package();
    let mut entries = p.functions.iter().enumerate().filter(|(_, f)| {
        f.module == module
            && f.kind == bc::FunctionKind::Plain
            && f.context == Context::Ordinary
            && f.captures.is_empty()
            && p.symbols[f.name.index()] == name
    });
    let Some((index, f)) = entries.next() else {
        return Err(AdapterError::Input("unknown chapter function"));
    };
    let expected_params = if has_context { 2 } else { 1 };
    let signature = &p.signatures[f.signature.index()];
    if entries.next().is_some()
        || signature.parameters.len() != expected_params
        || signature.rest.is_some()
    {
        return Err(AdapterError::Input(if has_context {
            "chapter requires a unique function taking (state, context)"
        } else {
            "chapter requires a unique function taking one state argument"
        }));
    }
    let entry = FunctionId(index as u32);
    let mut seen = std::collections::HashSet::new();
    let mut todo = vec![entry];
    while let Some(id) = todo.pop() {
        if !seen.insert(id) {
            continue;
        }
        for reference in program.references(id) {
            match reference {
                bc::Reference::Global(module, global) => {
                    let binding = program
                        .global_binding(module, global)
                        .map_err(|_| MISMATCH)?;
                    if binding.mutable {
                        return Err(AdapterError::Input(
                            "chapter cannot access external mutable data",
                        ));
                    }
                    let (m, g) = p
                        .modules
                        .iter()
                        .flat_map(|m| m.globals.iter().map(move |g| (m, g)))
                        .nth(binding.offset as usize)
                        .ok_or(MISMATCH)?;
                    if let Some(function) = g.linked_function.or_else(|| {
                        let index = p.functions.iter().position(|f| {
                            p.modules[f.module.index()].path == m.path
                                && f.name == g.name
                                && f.kind == bc::FunctionKind::Plain
                                && f.captures.is_empty()
                        })?;
                        Some(FunctionId(index as u32))
                    }) {
                        todo.push(function);
                        continue;
                    }
                    let value = vm
                        .global_value(module, global)
                        .map_err(|_| AdapterError::Input("chapter cannot capture a module value"))?;
                    if value.tag() == aside_vm::ValueTag::Object
                        && vm.heap().info(value).is_ok_and(|i| i.kind == aside_vm::ObjectKind::Class)
                    {
                        for method in vm.heap().class_functions(value)? {
                            todo.push(method);
                        }
                        continue;
                    }
                    if !is_pure_immutable(vm.heap(), value) {
                        return Err(AdapterError::Input("chapter cannot capture a module value"));
                    }
                }
                bc::Reference::Closure(function) | bc::Reference::Call(function) => {
                    todo.push(function)
                }
            }
        }
    }
    Ok(entry)
}
