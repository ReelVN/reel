use crate::media::MediaOutput;
use super::{
    AdapterError, CallReader, HostTicket, NativeDispatch, Session, story_wait::StoryInput, text,
};
use crate::{ChoiceInput, InteractionId};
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
    entries: Vec<RetainedKey>,
    labels: Vec<String>,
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
            entries: Vec::new(),
            labels: Vec::new(),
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

#[derive(Clone)]
pub(super) struct RetainedKey {
    pub(super) key: String,
    pub(super) value: Value,
}

#[derive(Clone)]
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

impl Session {
    pub(super) fn dispatch_choose(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
        budget: u32,
    ) -> Result<NativeDispatch, AdapterError> {
        self.check_story_wait_context(ticket)?;
        let mut reader = match self.fg.scheduler.reader().take() {
            Some(CallReader::Choice(reader)) => reader,
            Some(_) => {
                unreachable!("the issued ticket cannot change routes")
            }
            None => {
                let [options] = self.vm.host_arguments(ticket)? else {
                    return Err(AdapterError::Input("choose arity"));
                };
                let options = *options;
                ChoiceReader::new(self.vm.heap_mut(), options, self.fg.root_owner)?
            }
        };
        let result = match reader.step(self.vm.heap_mut(), budget) {
            Ok((false, work)) => {
                *self.fg.scheduler.reader() = Some(CallReader::Choice(reader));
                return Ok(NativeDispatch::Decoding { work });
            }
            Ok((true, work)) => self
                .publish_choice(devices, ticket, &mut reader)
                .map(|interaction| NativeDispatch::Published { interaction, work }),
            Err(error) => Err(error),
        };
        if matches!(result, Err(AdapterError::AwaitRange)) {
            *self.fg.scheduler.reader() = Some(CallReader::Choice(reader));
        } else {
            reader.release(self.vm.heap_mut())?;
        }
        result
    }

    /// Decoder output uses the original immutable key Values, not reconstructed
    /// strings. One rooted array retains every key before releasing native entry.
    fn publish_choice(
        &mut self,
        devices: &mut MediaOutput,
        ticket: HostTicket,
        reader: &mut ChoiceReader,
    ) -> Result<InteractionId, AdapterError> {
        let labels = &mut reader.labels;
        for &(value, label) in &reader.rows[labels.len()..] {
            let key = text::read_string(self.vm.heap(), value)?;
            let label = text::read_string(self.vm.heap(), label)?;
            let translated = self.translated(ticket, Some(&key), labels.len(), &label, None)?;
            reader.entries.push(RetainedKey { key, value });
            labels.push(translated.unwrap_or(label));
        }
        let entries = std::mem::take(&mut reader.entries);
        let inputs: Vec<_> = entries
            .iter()
            .zip(labels.iter())
            .map(|(entry, label)| ChoiceInput {
                key: &entry.key,
                label,
            })
            .collect();
        let publication = self.reading.prepare_choice(self.owner, &inputs)?;
        let keys = RetainedKeys::new(self.vm.heap_mut(), self.fg.root_owner, entries)?;
        let interaction = publication.id();
        self.accept_story_input(ticket, interaction, StoryInput::Choice(keys))?;
        publication.commit(&mut self.reading);
        self.set_dialogue_voices(devices, ticket.task, Value::NULL, Default::default())?;
        Ok(interaction)
    }
}
