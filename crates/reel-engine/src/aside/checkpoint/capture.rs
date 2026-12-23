//! Frozen, budgeted capture of the business values shared by a continuation.
use super::context::{ContextSlots, MemberName, Source};
use super::{CheckpointBinding, CheckpointRecord};
use crate::aside::{
    NativeBudget, SessionVm,
    data::{TypedCapture, TypedDataError},
    media::MediaCapture,
    stage::resources::SceneCapture,
};
use crate::{Session, reading::checkpoint::ReadingCapture};
use aside_vm::{
    HeapBudgetUsage, HeapError, HeapReservation, RootKind, RootOwner, RootToken,
    SharedHeapReservation, Value,
    resume::{CaptureProgress, ResumeCaptureCursor, ResumeError, RootKey},
};

/// Failure before a detached business continuation can be published.
#[derive(Debug)]
pub enum CheckpointError {
    Vm(crate::aside::VmError),
    Resume(ResumeError),
    Data(TypedDataError),
    Heap(HeapError),
    /// The candidate still requires more capacity after garbage collection.
    ResourceBlocked(aside_vm::executor::ResourceBlocked),
    Contract(&'static str),
}
impl From<crate::aside::VmError> for CheckpointError {
    fn from(error: crate::aside::VmError) -> Self {
        Self::Vm(error)
    }
}
impl From<ResumeError> for CheckpointError {
    fn from(e: ResumeError) -> Self {
        Self::Resume(e)
    }
}
impl From<TypedDataError> for CheckpointError {
    fn from(e: TypedDataError) -> Self {
        Self::Data(e)
    }
}
impl From<HeapError> for CheckpointError {
    fn from(e: HeapError) -> Self {
        Self::Heap(e)
    }
}
impl From<crate::aside::AdapterError> for CheckpointError {
    fn from(error: crate::aside::AdapterError) -> Self {
        Self::Data(error.into())
    }
}
impl From<crate::SessionError> for CheckpointError {
    fn from(error: crate::SessionError) -> Self {
        Self::from(crate::aside::AdapterError::from(error))
    }
}
impl std::fmt::Display for CheckpointError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Vm(e) => write!(f, "{e:?}"),
            Self::Resume(e) => write!(f, "{e}"),
            Self::Data(e) => write!(f, "{e}"),
            Self::Heap(e) => write!(f, "{e}"),
            Self::ResourceBlocked(blocked) => write!(
                f,
                "checkpoint resource {:?}: used {}, requires {} after garbage collection",
                blocked.resource, blocked.current, blocked.required
            ),
            Self::Contract(e) => f.write_str(e),
        }
    }
}
impl std::error::Error for CheckpointError {}

/// A detached record and the reservations for its data and metadata.
/// The complete owner can move to a storage worker without retaining the VM.
pub struct CapturedCheckpoint(Box<OwnedCheckpoint>);

struct OwnedCheckpoint {
    record: CheckpointRecord,
    graph: SharedHeapReservation,
    metadata: SharedHeapReservation,
}
impl CapturedCheckpoint {
    /// Borrow the detached record while retaining its memory accounting.
    pub fn record(&self) -> &CheckpointRecord {
        &self.0.record
    }
    /// Bytes held after capture scratch space and VM roots have been released.
    pub fn retained_bytes(&self) -> u64 {
        self.0.graph.bytes() + self.0.metadata.bytes()
    }
    /// A replacement session takes both charges together or neither.
    pub(in crate::aside) fn transfer_to(
        &mut self,
        target: &HeapBudgetUsage,
    ) -> Result<(), HeapError> {
        let graph = target.reserve_shared(self.0.graph.bytes())?;
        let metadata = target.reserve_shared(self.0.metadata.bytes())?;
        self.0.graph = graph;
        self.0.metadata = metadata;
        Ok(())
    }
}

/// Movable cursor over one frozen session. The owner keeps business execution
/// paused and supplies the same session to each step, finish or cancellation.
pub struct CheckpointCapture {
    owner: RootOwner,
    root: RootKey,
    cursor: ResumeCaptureCursor,
    keys: Vec<Vec<CheckpointBinding>>,
    wrapper: RootToken,
    graph: Option<TypedCapture>,
    reading: ReadingCapture,
    reading_bytes: u64,
    metadata: HeapReservation,
    complete: bool,
    failed: bool,
    media: Option<MediaCapture>,
    voices: Value,
    context: Option<ContextSlots>,
    member: Option<MemberBinding>,
}
struct MemberBinding {
    frame: usize,
    key: aside_vm::resume::BindingKey,
    name: MemberName,
    charge: HeapReservation,
}
impl SessionVm {
    /// Freeze an actual registered waiting task and capture its live business
    /// bindings together, preserving aliases between parent and child activations.
    pub fn capture_checkpoint_begin(
        &mut self,
        session: &Session,
    ) -> Result<CheckpointCapture, CheckpointError> {
        self.begin_checkpoint(session, true)
    }

    /// Capture a dialogue boundary for the in-memory history window. The
    /// transcript is reattached by group identity if the player jumps back.
    pub(in crate::aside) fn capture_history_begin(
        &mut self,
        session: &Session,
    ) -> Result<CheckpointCapture, CheckpointError> {
        self.begin_checkpoint(session, false)
    }

    fn begin_checkpoint(
        &mut self,
        session: &Session,
        include_history: bool,
    ) -> Result<CheckpointCapture, CheckpointError> {
        self.live(session)?;
        let active = self
            .flow
            .active
            .as_ref()
            .ok_or(CheckpointError::Contract("no active business flow"))?;
        let root = self.resume.table().root.as_ref().unwrap().key.clone();
        let state = self.vm.heap().root_value(active.root_state)?;
        let context =
            ContextSlots::new(self.vm.heap(), self.vm.heap().root_value(active.context)?)?;
        let cursor = self
            .vm
            .capture_resume_cursor(&self.resume, active.task, active.boundary)?;
        let keys = vec![Vec::new(); cursor.descriptor().frames.len()];
        let reading_bytes = ReadingCapture::INITIAL_BYTES;
        let metadata_bytes = size_of::<OwnedCheckpoint>()
            + reading_bytes
            + root.0.capacity()
            + keys.capacity() * size_of::<Vec<CheckpointBinding>>();
        let metadata = self
            .vm
            .heap()
            .budget_usage()
            .reserve(metadata_bytes as u64)?;
        let media = self.media.capture_logical(self.vm.heap())?;
        let voices = self.dialogue_voices()?;
        let array = self.vm.heap_mut().alloc_array(&[state])?;
        let wrapper = self
            .vm
            .heap_mut()
            .add_root(self.root_owner, RootKind::Host, array)?;
        Ok(CheckpointCapture {
            owner: self.root_owner,
            root,
            cursor,
            keys,
            wrapper,
            graph: None,
            reading: ReadingCapture::with_history(
                session,
                self.checkpoint_display(),
                include_history,
            ),
            reading_bytes: reading_bytes as u64,
            metadata,
            complete: false,
            failed: false,
            media: Some(media),
            voices,
            context: Some(context),
            member: None,
        })
    }
}
impl CheckpointCapture {
    /// Minimum native work required by the current operation descriptor.
    pub fn required_work(&self) -> u32 {
        self.next_media_work().unwrap_or(1)
    }
    /// Work needed to encode the next frozen media description, or `None` when
    /// the next slice can traverse story state. An insufficient grant leaves it pending.
    pub fn next_media_work(&self) -> Option<u32> {
        self.media.as_ref().and_then(MediaCapture::required_work)
    }
    /// Detached payload and temporary metadata retained while the source is frozen.
    pub fn retained_bytes(&self) -> u64 {
        self.metadata.bytes()
            + self.cursor.retained_bytes()
            + self.graph.as_ref().map_or(0, TypedCapture::retained_bytes)
            + self.media.as_ref().map_or(0, MediaCapture::retained_bytes)
            + self
                .context
                .as_ref()
                .map_or(0, ContextSlots::retained_bytes)
            + self.member.as_ref().map_or(0, |member| {
                member.name.retained_bytes() + member.charge.bytes()
            })
    }
    /// Consume at most `work` continuation/graph units. `chunk` bounds each copied
    /// string or byte segment. A failed capture cannot produce a record.
    pub fn step(
        &mut self,
        source: &mut SessionVm,
        session: &Session,
        budget: NativeBudget,
        chunk: usize,
    ) -> Result<bool, CheckpointError> {
        if self.failed {
            return Err(CheckpointError::Contract("continuation capture failed"));
        }
        source.live(session)?;
        let result = self.advance(source, session, budget, chunk);
        if result.is_err() {
            self.failed = true;
        }
        result
    }
    fn advance(
        &mut self,
        source: &mut SessionVm,
        session: &Session,
        budget: NativeBudget,
        chunk: usize,
    ) -> Result<bool, CheckpointError> {
        if let Some(media) = &mut self.media
            && !media.prepare(budget)?
        {
            return Ok(false);
        }
        let mut remaining = budget.with_minimum(1);
        while self.graph.is_none() && remaining != 0 {
            remaining -= 1;
            if let Some(context) = &mut self.context
                && !context.complete()
            {
                context.step(source.vm.heap())?;
                continue;
            }
            if let Some(member) = &mut self.member {
                if member.name.step(source.vm.heap(), chunk)? {
                    let member = self.member.take().unwrap();
                    self.push_binding(
                        member.frame,
                        CheckpointBinding::CurrentContextMember {
                            key: member.key,
                            member: member.name.finish(),
                        },
                    )?;
                }
                continue;
            }
            match self.cursor.step(&source.vm, 1)? {
                CaptureProgress::Binding(binding) => {
                    let frame = binding.frame;
                    let key = binding.key.clone();
                    let value = binding.value;
                    match self
                        .context
                        .as_ref()
                        .unwrap()
                        .source(source.vm.heap(), value)?
                    {
                        Source::Root => {
                            self.push_binding(frame, CheckpointBinding::CurrentContext(key))?
                        }
                        Source::Member(index) => {
                            self.member = Some(MemberBinding {
                                frame,
                                charge: source.vm.heap().budget_usage().reserve(
                                    (size_of::<MemberBinding>() + key.0.capacity()) as u64,
                                )?,
                                key,
                                name: self
                                    .context
                                    .as_ref()
                                    .unwrap()
                                    .copy_name(source.vm.heap(), index)?,
                            });
                        }
                        Source::Data => {
                            self.push_binding(frame, CheckpointBinding::Data(key))?;
                            let heap = source.vm.heap_mut();
                            let array = heap.root_value(self.wrapper)?;
                            heap.array_push(array, value)?;
                        }
                    }
                }
                CaptureProgress::BudgetYield => {}
                CaptureProgress::Complete => {
                    self.context = None;
                    let heap = source.vm.heap_mut();
                    let array = heap.root_value(self.wrapper)?;
                    if !self.voices.same_bits(Value::NULL) && heap.sequence_len(self.voices)? != 0 {
                        heap.array_push(array, self.voices)?;
                    }
                    self.graph = Some(TypedCapture::new(heap, self.owner, array)?);
                }
            }
        }
        // The graph borrows the same frozen scene for the whole grant. Only
        // unused units may pass on to the reading snapshot.
        if remaining != 0
            && let Some(media) = &self.media
        {
            let task = source.flow.active.as_ref().unwrap().task;
            let references = SceneCapture {
                stage: &source.stage,
                activities: &source.activities,
                media,
                default_owner: source.default_activity_owner(task)?,
                reading: session.reading_id,
            };
            let (done, used) = self.graph.as_mut().unwrap().step(
                source.vm.heap(),
                source.flow.registry.as_ref().unwrap(),
                &references,
                remaining,
                chunk,
            )?;
            if !done {
                return Ok(false);
            }
            remaining -= used;
            self.media = None;
        }
        for _ in 0..remaining {
            if self.complete {
                break;
            }
            self.complete = self
                .reading
                .step(session, source.checkpoint_display(), 1, chunk)?;
            let bytes = self.reading.retained_bytes();
            if bytes != self.reading_bytes {
                self.metadata
                    .resize(self.metadata.bytes() - self.reading_bytes + bytes)?;
                self.reading_bytes = bytes;
            }
        }
        Ok(self.complete)
    }
    fn push_binding(
        &mut self,
        frame: usize,
        binding: CheckpointBinding,
    ) -> Result<(), CheckpointError> {
        let before = self.keys[frame].capacity();
        let key_bytes = binding.string_bytes();
        self.keys[frame].push(binding);
        let added =
            (self.keys[frame].capacity() - before) * size_of::<CheckpointBinding>() + key_bytes;
        self.metadata.resize(self.metadata.bytes() + added as u64)?;
        Ok(())
    }
    /// Finish only after all shared values have been detached from the source heap.
    pub fn finish(self, source: &mut SessionVm) -> Result<CapturedCheckpoint, CheckpointError> {
        if !self.complete || self.failed {
            self.cancel(source)?;
            return Err(CheckpointError::Contract("continuation capture incomplete"));
        }
        let result = self.graph.unwrap().finish(source.vm.heap_mut());
        source.vm.heap_mut().release_root(self.wrapper)?;
        let (values, graph) = result?;
        let descriptor = self.cursor.into_descriptor();
        let mut metadata = self.metadata;
        metadata.resize(metadata.bytes() + descriptor.allocated_bytes() as u64)?;
        let record = CheckpointRecord::new(self.root, descriptor, self.keys, values)
            .map_err(CheckpointError::Contract)?
            .with_reading(self.reading.finish()?);
        Ok(CapturedCheckpoint(Box::new(OwnedCheckpoint {
            record,
            graph: graph.into_shared()?,
            metadata: metadata.into_shared()?,
        })))
    }
    /// Release the temporary graph and source roots before resuming the live session.
    pub fn cancel(self, source: &mut SessionVm) -> Result<(), CheckpointError> {
        if let Some(graph) = self.graph {
            graph.cancel(source.vm.heap_mut())?;
        }
        source.vm.heap_mut().release_root(self.wrapper)?;
        Ok(())
    }
}
