//! Only unresolved editor work enters this charged, node-owned intent queue.
use super::*;
use crate::aside::{CallbackTarget, SessionVm};
use aside_vm::{HeapReservation, bytecode::Context, executor::TaskId};
use reel_core::{
    budget::{BudgetCategory, BudgetPool, BudgetTicket, QueueLimits},
    result::{RejectCode, RejectReason},
};
use reel_ui::widgets::{
    TextInputEditingLimits, TextInputIntent, TextInputReplay, TextInputReplayId,
};
use std::collections::VecDeque;

const REPLAY_OVERHEAD: usize = size_of::<TextInputIntent>()
    + size_of::<TextInputReplay>()
    + size_of::<BudgetTicket>()
    + size_of::<[usize; 8]>();

struct ActiveEdit {
    task: TaskId,
    replay: Option<TextInputReplayId>,
}

pub(super) struct Queue {
    active: Option<ActiveEdit>,
    original_revision: u64,
    next_sequence: u64,
    entries: VecDeque<Arc<TextInputReplay>>,
    limits: TextInputEditingLimits,
    text_bytes: usize,
    pool: BudgetPool,
    charge: HeapReservation,
}

impl Queue {
    fn new(
        heap: &Heap,
        limits: TextInputEditingLimits,
        revision: u64,
    ) -> Result<Box<Self>, AdapterError> {
        let charge = heap.budget_usage().reserve(size_of::<Self>() as u64)?;
        Ok(Box::new(Self {
            active: None,
            original_revision: revision,
            next_sequence: 1,
            entries: VecDeque::new(),
            limits,
            text_bytes: 0,
            pool: Self::pool(limits),
            charge,
        }))
    }

    fn pool(limits: TextInputEditingLimits) -> BudgetPool {
        // Remapped selections can coexist with replays retained by an older frame.
        let replay_slots = (limits.max_events as u64).saturating_mul(2);
        BudgetPool::new(
            BudgetCategory::CpuInput,
            QueueLimits {
                max_requests: u32::try_from(replay_slots).unwrap_or(u32::MAX),
                max_bytes: (limits.max_text_bytes as u64)
                    .saturating_add((REPLAY_OVERHEAD as u64).saturating_mul(replay_slots)),
            },
        )
    }
    fn configure(&mut self, limits: TextInputEditingLimits) {
        if self.limits != limits && !self.pending() {
            self.pool = Self::pool(limits);
            self.limits = limits;
        }
    }

    pub(super) fn pending(&self) -> bool {
        self.active.is_some() || !self.entries.is_empty()
    }

    pub(super) fn remap_work(&self) -> u64 {
        self.entries.len() as u64 * 8
    }

    fn push(
        &mut self,
        intent: Arc<TextInputIntent>,
        requested: u64,
        current: u64,
    ) -> Result<(), AdapterError> {
        if requested < self.original_revision || requested > current {
            return Err(AdapterError::Input(
                "editing intent belongs to a replaced selection revision",
            ));
        }
        let text_bytes = intent.text_bytes();
        if self.entries.len() >= self.limits.max_events
            || text_bytes > self.limits.max_text_bytes.saturating_sub(self.text_bytes)
        {
            return Err(AdapterError::InputQueue(RejectReason::new(
                RejectCode::Busy,
                "asynchronous text editing queue is full",
            )));
        }
        let bytes = text_bytes + REPLAY_OVERHEAD;
        let ticket = self
            .pool
            .reserve(bytes as u64)
            .map_err(AdapterError::InputQueue)?;
        if self.entries.len() == self.entries.capacity() {
            let capacity = (self.entries.capacity() * 2)
                .max(4)
                .min(self.limits.max_events);
            self.charge.resize(
                (size_of::<Self>() + capacity * size_of::<Arc<TextInputReplay>>()) as u64,
            )?;
            self.entries
                .try_reserve_exact(capacity - self.entries.len())
                .map_err(|_| AdapterError::Allocation)?;
            self.charge.resize(
                (size_of::<Self>() + self.entries.capacity() * size_of::<Arc<TextInputReplay>>())
                    as u64,
            )?;
        }
        let sequence = self.next_sequence;
        self.next_sequence = self
            .next_sequence
            .checked_add(1)
            .ok_or(HeapError::IdentityExhausted)?;
        self.text_bytes += text_bytes;
        self.entries.push_back(Arc::new(TextInputReplay::new(
            TextInputReplayId {
                generation: self.original_revision,
                sequence,
            },
            intent,
            Arc::new(ticket),
        )));
        Ok(())
    }

    fn complete(&mut self, id: TextInputReplayId) -> bool {
        if self
            .active
            .as_ref()
            .is_some_and(|edit| edit.replay == Some(id))
        {
            return false;
        }
        if self.entries.front().is_some_and(|e| e.id == id) {
            let entry = self.entries.pop_front().unwrap();
            self.text_bytes -= entry.intent.text_bytes();
            true
        } else {
            false
        }
    }

    fn cancel_composition(&mut self) -> bool {
        let count = self.entries.len();
        self.entries.retain(|entry| {
            let keep = !matches!(entry.intent.as_ref(), TextInputIntent::Preedit { .. });
            if !keep {
                self.text_bytes -= entry.intent.text_bytes();
            }
            keep
        });
        count != self.entries.len()
    }

    /// Explicit byte selections refer to the text actually shown when they were accepted.
    /// Relative keyboard intentions remain unresolved and use the post-edit cursor.
    pub(super) fn prepare_remap(
        &self,
        heap: &Heap,
        start: usize,
        old: usize,
        new: usize,
    ) -> Result<Remap, AdapterError> {
        let count = self
            .entries
            .iter()
            .filter(|e| matches!(e.intent.as_ref(), TextInputIntent::Selection { .. }))
            .count();
        let charge = heap
            .budget_usage()
            .reserve((count * size_of::<(usize, Arc<TextInputReplay>)>()) as u64)?;
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(count)
            .map_err(|_| AdapterError::Allocation)?;
        let map = |offset: usize| {
            if offset <= start {
                offset
            } else if offset >= start + old {
                offset - old + new
            } else {
                start + (offset - start).min(new)
            }
        };
        for (index, entry) in self.entries.iter().enumerate() {
            if let TextInputIntent::Selection { selection } = entry.intent.as_ref() {
                let selection = TextSelection {
                    anchor: map(selection.anchor),
                    focus: map(selection.focus),
                };
                let ticket = self
                    .pool
                    .reserve(REPLAY_OVERHEAD as u64)
                    .map_err(AdapterError::InputQueue)?;
                entries.push((
                    index,
                    Arc::new(TextInputReplay::new(
                        entry.id,
                        Arc::new(TextInputIntent::Selection { selection }),
                        Arc::new(ticket),
                    )),
                ));
            }
        }
        Ok(Remap {
            entries,
            _charge: charge,
        })
    }
    fn retire(&mut self, task: TaskId, remap: Option<Remap>) -> bool {
        let Some(edit) = self.active.take_if(|edit| edit.task == task) else {
            return false;
        };
        if let Some(remap) = remap {
            for (index, entry) in remap.entries {
                self.entries[index] = entry;
            }
        }
        if let Some(id) = edit.replay {
            self.complete(id);
        }
        true
    }
}

pub(super) struct Remap {
    entries: Vec<(usize, Arc<TextInputReplay>)>,
    _charge: HeapReservation,
}

pub(super) fn project(history: Option<&History>, kind: &mut NodeKind) {
    if let NodeKind::TextInput { options, .. } = kind {
        let queue = history.and_then(|h| h.queue.as_ref());
        options.pending_edit = queue.is_some_and(|q| q.pending());
        options.replay = queue
            .filter(|q| q.active.is_none())
            .and_then(|q| q.entries.front().cloned());
    }
}

impl StageBinding {
    fn text_queue(&self, node: NodeId) -> Option<&Queue> {
        self.handles
            .get(&node)?
            .text_history
            .as_ref()?
            .queue
            .as_deref()
    }

    #[cfg(test)]
    pub(in crate::aside) fn text_queue_budget(&self, node: NodeId) -> Option<BudgetPool> {
        Some(self.text_queue(node)?.pool.clone())
    }

    fn text_queue_mut(&mut self, node: NodeId) -> Option<&mut Queue> {
        self.handles
            .get_mut(&node)?
            .text_history
            .as_mut()?
            .queue
            .as_deref_mut()
    }

    fn ensure_text_queue(&mut self, heap: &Heap, node: NodeId) -> Result<&mut Queue, AdapterError> {
        let binding = self
            .handles
            .get_mut(&node)
            .ok_or(AdapterError::Input("retired stage node"))?;
        if binding.text_history.is_none() {
            binding.text_history = Some(History::new(heap)?);
        }
        let history = binding.text_history.as_mut().unwrap();
        if history.queue.is_none() {
            history.queue = Some(Queue::new(
                heap,
                self.editing_limits,
                revision(heap, heap.import_handle(binding.handle)?)?,
            )?);
        }
        let queue = history.queue.as_deref_mut().unwrap();
        queue.configure(self.editing_limits);
        Ok(queue)
    }

    pub(super) fn queue_text_intent(
        &mut self,
        heap: &Heap,
        node: NodeId,
        intent: &Arc<TextInputIntent>,
        requested: u64,
        current: u64,
    ) -> Result<InputAction, AdapterError> {
        if matches!(intent.as_ref(), TextInputIntent::Selection { .. }) && requested != current {
            return Ok(InputAction::Ignored);
        }
        self.ensure_text_queue(heap, node)?
            .push(intent.clone(), requested, current)?;
        self.invalidate_projection(node);
        Ok(InputAction::Applied)
    }

    pub(super) fn text_replay_current(&self, node: NodeId, id: TextInputReplayId) -> bool {
        self.text_queue(node).is_some_and(|queue| {
            queue.active.is_none() && queue.entries.front().is_some_and(|entry| entry.id == id)
        })
    }

    pub(super) fn complete_text_replay(&mut self, node: NodeId, id: TextInputReplayId) {
        if self
            .text_queue_mut(node)
            .is_some_and(|queue| queue.complete(id))
        {
            self.invalidate_projection(node);
        }
    }

    pub(super) fn cancel_text_composition(&mut self, node: NodeId) {
        if self
            .text_queue_mut(node)
            .is_some_and(Queue::cancel_composition)
        {
            self.invalidate_projection(node);
        }
    }

    pub(super) fn claim_history(
        &mut self,
        heap: &Heap,
        node: NodeId,
        task: TaskId,
    ) -> Result<(), AdapterError> {
        let queue = self.ensure_text_queue(heap, node)?;
        match &queue.active {
            Some(active) if active.task == task => return Ok(()),
            None if queue.entries.is_empty() => {
                queue.active = Some(ActiveEdit { task, replay: None })
            }
            _ => return Err(HeapError::ConcurrentModification.into()),
        }
        self.invalidate_projection(node);
        Ok(())
    }

    pub(super) fn owns_text_operation(&self, node: NodeId, task: TaskId) -> bool {
        self.text_queue(node)
            .and_then(|queue| queue.active.as_ref())
            .is_some_and(|edit| edit.task == task)
    }

    pub(in crate::aside) fn retire_text_operation(&mut self, node: NodeId, task: TaskId) {
        if self
            .text_queue_mut(node)
            .is_some_and(|queue| queue.retire(task, None))
        {
            self.invalidate_projection(node);
        }
    }

    pub(super) fn finish_text_operation(
        &mut self,
        heap: &mut Heap,
        node: NodeId,
        task: TaskId,
        change: Option<(RootHandle, Remap)>,
    ) -> Result<(), AdapterError> {
        let binding = self
            .handles
            .get_mut(&node)
            .ok_or(AdapterError::Input("retired stage node"))?;
        let value = change.as_ref().map(|(value, _)| *value);
        let Some(queue) = binding.text_history.as_mut().and_then(|h| h.queue.as_mut()) else {
            return Ok(());
        };
        if !queue.retire(task, change.map(|(_, remap)| remap)) {
            return Ok(());
        }
        if let Some(value) = value {
            binding.commit_text_value(value);
        }
        let host = heap.import_handle(binding.handle)?;
        let revision = revision(heap, host)?.wrapping_add(1);
        set_revision(heap, host, revision)?;
        self.invalidate_projection(node);
        Ok(())
    }
}

impl SessionVm {
    /// Reserve before creating a task. Only the owner of a live task can consume
    /// an asynchronous replay, even if its widget has already acknowledged it.
    pub(in crate::aside) fn start_text_operation(
        &mut self,
        session: &mut crate::Session,
        input: &NodeText,
        method: Value,
        arguments: &[Value],
        context: Context,
    ) -> Result<bool, AdapterError> {
        let replay = input.event.replay_id();
        let queue = self.stage.ensure_text_queue(self.vm.heap(), input.node)?;
        if queue.active.is_some() || (replay.is_none() && !queue.entries.is_empty()) {
            return Ok(false);
        }
        let task = self.scheduler.start_callback(
            &mut self.vm,
            session,
            CallbackTarget::Node(input.node),
            method,
            arguments,
            context,
        )?;
        self.stage
            .text_queue_mut(input.node)
            .expect("reserved editor queue")
            .active = Some(ActiveEdit { task, replay });
        self.stage.invalidate_projection(input.node);
        Ok(true)
    }
}
