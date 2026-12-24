//! Reconnect a saved input to the current operation after the load proves its ticket.
#[cfg(test)]
mod tests;
use super::CheckpointError;
use crate::aside::{
    AdapterError, CallReader, SessionVm,
    budget::transfer_bytes,
    choice::{ChoiceReader, RetainedKey, RetainedKeys},
    dispatch::ReadingWait,
    story_wait::StoryInput,
};
use crate::{CompletionDelivery, CompletionOutcome, Interaction, InteractionId, Session};
use aside_vm::{Heap, RootOwner, Value, executor::HostTicket};

#[derive(Clone, Copy)]
pub(super) enum RestoredInput {
    Advance(InteractionId),
    Choice(InteractionId),
}

impl RestoredInput {
    /// A staged speech without an advance wait may be saved at an unrelated
    /// operation. A completed wait still needs its original response delivered.
    pub(super) fn pending(session: &Session) -> Result<Option<Self>, CheckpointError> {
        match (
            &session.reading_data.active,
            &session.reading_data.completion,
        ) {
            (None, None) => Ok(None),
            (Some(Interaction::Dialogue(dialogue)), None) => Ok(dialogue
                .awaiting_advance()
                .then_some(Self::Advance(dialogue.id()))),
            (Some(Interaction::Choice(choice)), None) => Ok(Some(Self::Choice(choice.id()))),
            (None, Some(done)) if done.delivery() == CompletionDelivery::Resume => {
                let id = done.interaction_id();
                match done.outcome() {
                    CompletionOutcome::Advanced => Ok(Some(Self::Advance(id))),
                    CompletionOutcome::Selected(_) => Ok(Some(Self::Choice(id))),
                    CompletionOutcome::Cancelled(_) => {
                        Err(CheckpointError::Contract("cancelled reading cannot resume"))
                    }
                }
            }
            (None, Some(_)) => Err(CheckpointError::Contract("cleanup-only completion")),
            (Some(_), Some(_)) => Err(CheckpointError::Contract(
                "saved reading has both a live interaction and a completion",
            )),
        }
    }

    pub(super) fn bind(
        self,
        candidate: &mut SessionVm,
        session: &Session,
        ticket: HostTicket,
        binding: ReadingWait,
        work: u32,
    ) -> Result<bool, AdapterError> {
        debug_assert_ne!(work, 0);
        let (interaction, reply) = match (self, binding) {
            (Self::Choice(id), ReadingWait::Choice) => {
                let Some(keys) = candidate.restore_choice_keys(session, ticket, work)? else {
                    return Ok(false);
                };
                (id, StoryInput::Choice(keys))
            }
            (Self::Advance(id), ReadingWait::Speech) => {
                let receiver = candidate.vm.host_arguments(ticket)?[0];
                let heap = candidate.vm.heap();
                if !crate::aside::dialogue::is_speech(heap, receiver)
                    || heap
                        .as_int(heap.host_payload(receiver, 1)?)
                        .map(|id| id as u64)
                        != Some(id.generation())
                {
                    return Err(AdapterError::Input(
                        "restored Speech refers to a different interaction",
                    ));
                }
                (id, StoryInput::Advance(receiver))
            }
            (Self::Advance(id), ReadingWait::Dialogue) => (id, StoryInput::Advance(Value::NULL)),
            _ => {
                return Err(AdapterError::Input(
                    "current point operation differs from the saved reading interaction",
                ));
            }
        };
        candidate.accept_story_input(ticket, interaction, reply)?;
        Ok(true)
    }
}

impl SessionVm {
    fn restore_choice_keys(
        &mut self,
        session: &Session,
        ticket: HostTicket,
        mut work: u32,
    ) -> Result<Option<RetainedKeys>, AdapterError> {
        let chunk = transfer_bytes(&self.vm);
        let reader = self.scheduler.reader();
        if reader.is_none() {
            let array = self.vm.host_arguments(ticket)?[0];
            let keys = ChoiceKeys::new(self.vm.heap_mut(), array, self.root_owner)?;
            *reader = Some(CallReader::RestoredChoice(keys));
            work -= 1;
            if work == 0 {
                return Ok(None);
            }
        }
        let Some(CallReader::RestoredChoice(keys)) = reader else {
            unreachable!("the proved choice ticket cannot change readers")
        };
        let result = keys.step(self.vm.heap_mut(), session, work, chunk);
        if matches!(result, Ok(false)) {
            return Ok(None);
        }
        let Some(CallReader::RestoredChoice(keys)) = reader.take() else {
            unreachable!()
        };
        if let Err(error) = result {
            keys.cancel(self.vm.heap_mut())?;
            return Err(error);
        }
        keys.reader.release(self.vm.heap_mut())?;
        Ok(Some(keys.retained))
    }
}

/// The issued choice ticket owns both roots until matching finishes or is cancelled.
pub(in crate::aside) struct ChoiceKeys {
    reader: ChoiceReader,
    decoded: bool,
    retained: RetainedKeys,
    row: usize,
    candidate: usize,
    offset: usize,
    matched: Option<Value>,
    key: String,
}
impl ChoiceKeys {
    fn new(heap: &mut Heap, array: Value, owner: RootOwner) -> Result<Self, AdapterError> {
        let reader = ChoiceReader::new(heap, array, owner)?;
        let keys = match RetainedKeys::new(heap, owner, Vec::new()) {
            Ok(keys) => keys,
            Err(error) => {
                reader.release(heap)?;
                return Err(error);
            }
        };
        Ok(Self {
            reader,
            decoded: false,
            retained: keys,
            row: 0,
            candidate: 0,
            offset: 0,
            matched: None,
            key: String::new(),
        })
    }
    fn step(
        &mut self,
        heap: &mut Heap,
        session: &Session,
        mut work: u32,
        chunk: usize,
    ) -> Result<bool, AdapterError> {
        if !self.decoded {
            let (done, used) = self.reader.step(heap, work)?;
            if !done {
                return Ok(false);
            }
            self.decoded = true;
            work -= used;
        }
        for _ in 0..work {
            if self.match_key(heap, session, chunk)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn match_key(
        &mut self,
        heap: &mut Heap,
        session: &Session,
        chunk: usize,
    ) -> Result<bool, AdapterError> {
        let source = match &session.reading_data.active {
            Some(Interaction::Choice(choice)) => {
                choice.options().get(self.row).map(|option| option.key())
            }
            _ if self.row == 0 => session
                .reading_data
                .completion
                .as_ref()
                .and_then(|completion| match completion.outcome() {
                    CompletionOutcome::Selected(key) => Some(key.as_str()),
                    _ => None,
                }),
            _ => None,
        };
        let Some(source) = source else {
            return Ok(true);
        };
        if let Some(value) = self.matched {
            let mut end = source.len().min(self.offset.saturating_add(chunk.max(4)));
            while !source.is_char_boundary(end) {
                end -= 1;
            }
            self.key
                .try_reserve(end - self.offset)
                .map_err(|_| AdapterError::Allocation)?;
            self.key.push_str(&source[self.offset..end]);
            self.offset = end;
            if end == source.len() {
                self.retained.push(
                    heap,
                    RetainedKey {
                        key: std::mem::take(&mut self.key),
                        value,
                    },
                )?;
                self.row += 1;
                self.candidate = 0;
                self.offset = 0;
                self.matched = None;
            }
            return Ok(false);
        }
        let value = self
            .reader
            .rows
            .get(self.candidate)
            .map(|row| row.0)
            .ok_or(AdapterError::Input(
                "saved choice key is absent from current choose options",
            ))?;
        if heap.info(value)?.len as usize != source.len() {
            self.candidate += 1;
            self.offset = 0;
            return Ok(false);
        }
        let bytes = heap.byte_segment(value, self.offset as u32)?;
        let read = bytes.len().min(256);
        if bytes[..read] != source.as_bytes()[self.offset..self.offset + read] {
            self.candidate += 1;
            self.offset = 0;
        } else {
            self.offset += read;
            if self.offset == source.len() {
                self.matched = Some(value);
                self.offset = 0;
            }
        }
        Ok(false)
    }
    pub(in crate::aside) fn cancel(self, heap: &mut Heap) -> Result<(), AdapterError> {
        let reader = self.reader.release(heap);
        let keys = self.retained.release(heap);
        reader.and(keys)
    }
}
