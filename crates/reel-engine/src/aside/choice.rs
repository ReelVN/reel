use super::{
    AdapterError, CallReader, HostTicket, NativeDispatch, SessionVm, story_wait::StoryInput, text,
};
use crate::{ChoiceInput, InteractionId, Session};
use aside_vm::{
    DictLookupStatus, DictStringLookup, Heap, HeapError, ObjectKind, RootKind, RootOwner,
    RootToken, Value,
};

struct Row {
    dict: Value,
    lookup: DictStringLookup<'static>,
    key: Option<Value>,
}

/// One native entry remains issued during decoding. A rooted reference array
/// protects cursor targets and completed keys/labels between turns.
/// No raw dict layout, hooks or nested VM execution appear in this reader.
pub(super) struct ChoiceReader {
    array: Value,
    version: u64,
    count: u32,
    root: RootToken,
    references: Value,
    dicts: Vec<(Value, u64)>,
    pub rows: Vec<(Value, Value)>,
    current: Option<Row>,
}

impl ChoiceReader {
    pub fn new(heap: &mut Heap, array: Value, owner: RootOwner) -> Result<Self, AdapterError> {
        let info = heap.info(array)?;
        if info.kind != ObjectKind::Array {
            return Err(AdapterError::Input("choose requires an array"));
        }
        let count = info.len;
        if count == 0 {
            return Err(AdapterError::Input("choose requires at least one option"));
        }
        let mut rows = Vec::new();
        rows.try_reserve_exact(count as usize)
            .map_err(|_| AdapterError::Allocation)?;
        let mut dicts = Vec::new();
        dicts
            .try_reserve_exact(count as usize)
            .map_err(|_| AdapterError::Allocation)?;
        let references = heap.alloc_array(&[array])?;
        let root = heap.add_root(owner, RootKind::Host, references)?;
        Ok(Self {
            array,
            version: info.content_version,
            count,
            root,
            references,
            dicts,
            rows,
            current: None,
        })
    }

    /// A sequence slot costs one unit, and the shared lookup reports each slot,
    /// key byte and completion unit. Per-unit root bookkeeping is constant.
    /// Strings are copied through the heap's chunked read interface.
    pub fn step(&mut self, heap: &mut Heap, budget: u32) -> Result<(bool, u32), AdapterError> {
        if heap.info(self.array)?.content_version != self.version {
            return Err(HeapError::ConcurrentModification.into());
        }
        // Check all retained rows on reentry, including completed ones. The VM
        // lookup cursor checks the active dict as it reads each field.
        for &(dict, version) in &self.dicts {
            if heap.info(dict)?.content_version != version {
                return Err(HeapError::ConcurrentModification.into());
            }
        }
        let mut work = 0;
        while work < budget && self.rows.len() < self.count as usize {
            if self.current.is_none() {
                work += 1;
                let dict = heap.sequence_get(self.array, self.rows.len() as u32)?;
                let lookup = heap.dict_own_string_lookup(dict, "key")?;
                let version = heap.info(dict)?.content_version;
                heap.array_push(self.references, dict)?;
                self.dicts.push((dict, version));
                self.current = Some(Row {
                    dict,
                    lookup,
                    key: None,
                });
                continue;
            }
            let row = self.current.as_mut().unwrap();
            let progress = heap.dict_own_string_step(&mut row.lookup, budget - work)?;
            work += progress.work;
            match progress.status {
                DictLookupStatus::Pending => break,
                DictLookupStatus::Complete(None) => {
                    return Err(AdapterError::Input("choice row needs own key and label"));
                }
                DictLookupStatus::Complete(Some(value)) => {
                    if heap.info(value)?.kind != ObjectKind::String {
                        return Err(AdapterError::Input("choice key and label must be strings"));
                    }
                    heap.array_push(self.references, value)?;
                    if let Some(key) = row.key {
                        self.rows.push((key, value));
                        self.current = None;
                    } else {
                        row.key = Some(value);
                        row.lookup = heap.dict_own_string_lookup(row.dict, "label")?;
                    }
                }
            }
        }
        Ok((self.rows.len() == self.count as usize, work))
    }

    pub fn release(self, heap: &mut Heap) -> Result<(), AdapterError> {
        heap.release_root(self.root)?;
        Ok(())
    }
}

pub(super) struct RetainedKey {
    pub(super) key: String,
    pub(super) value: Value,
}

pub(super) struct RetainedKeys {
    pub(super) root: RootToken,
    pub(super) entries: Vec<RetainedKey>,
}

impl RetainedKeys {
    pub(super) fn new(
        heap: &mut Heap,
        owner: RootOwner,
        entries: Vec<RetainedKey>,
    ) -> Result<Self, AdapterError> {
        let references = heap.alloc_array(&[])?;
        for entry in &entries {
            heap.array_push(references, entry.value)?;
        }
        let root = heap.add_root(owner, RootKind::Host, references)?;
        Ok(Self { root, entries })
    }

    // Restoring a selection builds the same retention set one matched key at
    // a time, under the checkpoint work budget.
    pub(super) fn push(&mut self, heap: &mut Heap, key: RetainedKey) -> Result<(), AdapterError> {
        self.entries
            .try_reserve(1)
            .map_err(|_| AdapterError::Allocation)?;
        let references = heap.root_value(self.root)?;
        heap.array_push(references, key.value)?;
        self.entries.push(key);
        Ok(())
    }

    pub(super) fn lookup(&self, selected: &str) -> Result<Value, AdapterError> {
        self.entries
            .iter()
            .find(|entry| entry.key == selected)
            .map(|entry| entry.value)
            .ok_or(AdapterError::Input("unknown choice key"))
    }

    pub(super) fn release(self, heap: &mut Heap) -> Result<(), AdapterError> {
        heap.release_root(self.root)?;
        Ok(())
    }
}

impl SessionVm {
    pub(super) fn dispatch_choose(
        &mut self,
        session: &mut Session,
        ticket: HostTicket,
        budget: u32,
    ) -> Result<NativeDispatch, AdapterError> {
        self.check_story_wait_context(ticket)?;
        let mut reader = match self.scheduler.reader().take() {
            Some(CallReader::Choice(reader)) => reader,
            Some(_) => {
                unreachable!("the issued ticket cannot change routes")
            }
            None => {
                let [options] = self.vm.host_arguments(ticket)? else {
                    return Err(AdapterError::Input("choose arity"));
                };
                let options = *options;
                ChoiceReader::new(self.vm.heap_mut(), options, self.root_owner)?
            }
        };
        let result = match reader.step(self.vm.heap_mut(), budget) {
            Ok((false, work)) => {
                *self.scheduler.reader() = Some(CallReader::Choice(reader));
                return Ok(NativeDispatch::Decoding { work });
            }
            Ok((true, work)) => self
                .publish_choice(session, ticket, &reader.rows)
                .map(|interaction| NativeDispatch::Published { interaction, work }),
            Err(error) => Err(error),
        };
        reader.release(self.vm.heap_mut())?;
        result
    }

    /// Decoder output uses the original immutable key Values, not reconstructed
    /// strings. One rooted array retains every key before releasing native entry.
    fn publish_choice(
        &mut self,
        session: &mut Session,
        ticket: HostTicket,
        rows: &[(Value, Value)],
    ) -> Result<InteractionId, AdapterError> {
        let mut entries = Vec::new();
        let mut labels = Vec::new();
        let mut inputs = Vec::new();
        entries
            .try_reserve_exact(rows.len())
            .map_err(|_| AdapterError::Allocation)?;
        labels
            .try_reserve_exact(rows.len())
            .map_err(|_| AdapterError::Allocation)?;
        inputs
            .try_reserve_exact(rows.len())
            .map_err(|_| AdapterError::Allocation)?;
        for &(value, label) in rows {
            let key = text::read_string(self.vm.heap(), value)?;
            entries.push(RetainedKey { key, value });
            labels.push(text::read_string(self.vm.heap(), label)?);
        }
        inputs.extend(
            entries
                .iter()
                .zip(&labels)
                .map(|(entry, label)| ChoiceInput {
                    key: &entry.key,
                    label,
                }),
        );
        let publication = session.prepare_choice(self.owner, &inputs)?;
        let keys = RetainedKeys::new(self.vm.heap_mut(), self.root_owner, entries)?;
        let interaction = publication.id();
        self.accept_story_input(ticket, interaction, StoryInput::Choice(keys))?;
        publication.commit(session);
        self.set_dialogue_voices(ticket.task, Value::NULL, Default::default())?;
        Ok(interaction)
    }
}
