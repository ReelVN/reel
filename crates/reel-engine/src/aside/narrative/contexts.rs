//! Explicit contexts retain their original models without implicit task locals.
use super::*;
use crate::aside::queue::ChargedQueue;
use crate::reading::ReadingId;
use aside_vm::executor::FrameId;
use reel_ui::stage::{NodeId, Stage};

const SKIP_FIELDS: [ReadingField; 3] = [
    ReadingField::Skipping,
    ReadingField::SkipUnread,
    ReadingField::SkipAfterChoices,
];

/// The selector and the parked parent's held-skip policy switch together.
/// This borrowed, fixed-size proposal uses the existing atomic property writer.
struct EntryWrites {
    selector: Option<(PropertyId, Value)>,
    skipping: Option<Value>,
}
impl aside_vm::PropertyWrites for EntryWrites {
    fn len(&self) -> usize {
        usize::from(self.selector.is_some())
            + if self.skipping.is_some() {
                SKIP_FIELDS.len()
            } else {
                0
            }
    }
    fn get(&self, index: usize) -> Option<(PropertyId, Value)> {
        if index == 0
            && let Some(selector) = self.selector
        {
            return Some(selector);
        }
        let index = index - usize::from(self.selector.is_some());
        let field = SKIP_FIELDS.get(index)?;
        Some((
            PropertyId {
                host: self.skipping?,
                field: *field as u32,
            },
            Value::bool(false),
        ))
    }
}

#[derive(Default)]
pub(in crate::aside) struct Contexts {
    pub(in crate::aside) current: Option<Narrative>,
    pub(in crate::aside) frames: ChargedQueue<Context>,
    pub(super) skip_input: Option<NodeId>,
    selection: Option<(Value, RootToken)>,
}
#[derive(Clone)]
pub(in crate::aside) struct Context {
    parent: ReadingId,
    scope: FrameId,
    model: Option<Narrative>,
}

pub(in crate::aside) struct ContextsSnapshot {
    current: Option<Narrative>,
    frames: Vec<Context>,
    skip_input: Option<NodeId>,
    selection: Option<(Value, RootToken)>,
}

impl Contexts {
    pub(in crate::aside) fn snapshot(&self) -> ContextsSnapshot {
        ContextsSnapshot {
            current: self.current.clone(),
            frames: self.frames.to_vec(),
            skip_input: self.skip_input,
            selection: self.selection,
        }
    }

    pub(in crate::aside) fn restore(
        snapshot: &ContextsSnapshot,
        heap: &Heap,
    ) -> Result<Self, AdapterError> {
        Ok(Self {
            current: snapshot.current.clone(),
            frames: ChargedQueue::from_vec(heap, snapshot.frames.clone())?,
            skip_input: snapshot.skip_input,
            selection: snapshot.selection,
        })
    }

    pub(in crate::aside) fn clear(&mut self) {
        // Reading owner-root retirement releases the VM roots. Clearing drops
        // stale RootTokens, retired skip_input NodeId, and queue storage now.
        *self = Self::default();
    }

    pub(in crate::aside) fn ensure_current(
        &mut self,
        heap: &mut Heap,
        owner: RootOwner,
    ) -> Result<&mut Narrative, AdapterError> {
        match &mut self.current {
            Some(model) => Ok(model),
            slot @ None => Ok(slot.insert(Narrative::new(heap, owner)?)),
        }
    }

    pub(super) fn selected(
        &mut self,
        heap: &mut Heap,
        owner: RootOwner,
        reading: ReadingId,
    ) -> Result<&mut Narrative, AdapterError> {
        if heap.reactive_evaluating() {
            let selection = if let Some((value, _)) = self.selection {
                value
            } else {
                let value = record(heap, &[("reading", Value::int(reading.0 as i64))], &[])?;
                let root = heap.add_root(owner, RootKind::Host, value)?;
                self.selection = Some((value, root));
                value
            };
            heap.observe_read(selection, Some(0))?;
        }
        self.ensure_current(heap, owner)
    }

    pub(super) fn receiver(
        &mut self,
        current: ReadingId,
        receiver: Value,
    ) -> Result<(ReadingId, &mut Narrative), AdapterError> {
        let foreground = self.current.iter_mut().map(|model| (current, model));
        let parked = self
            .frames
            .iter_mut()
            .filter_map(|frame| frame.model.as_mut().map(|model| (frame.parent, model)));
        foreground
            .chain(parked)
            .find(|(_, model)| {
                [model.reading, model.dialogue, model.choice]
                    .iter()
                    .any(|v| v.same_bits(receiver))
            })
            .ok_or(AdapterError::Input("retired or foreign reading context"))
    }

    pub(in crate::aside) fn maintain_skip_input(&mut self, session: &mut Reading, stage: &Stage) {
        if self
            .skip_input
            .is_some_and(|node| stage.node(node).is_none())
        {
            session.set_skip_reading(false, false, false);
        }
        if !session.reading().skipping() {
            self.skip_input = None;
        }
    }

    pub(in crate::aside) fn sync_delay(
        &mut self,
        heap: &mut Heap,
        delay: std::time::Duration,
    ) -> Result<(), AdapterError> {
        let value = Value::float(delay.as_secs_f64());
        let parked = self
            .frames
            .iter_mut()
            .filter_map(|frame| frame.model.as_mut());
        for model in self.current.iter_mut().chain(parked) {
            model.publish_control(heap, ReadingField::Delay, value)?;
        }
        Ok(())
    }

    fn enter(
        &mut self,
        heap: &mut Heap,
        session: &mut Reading,
        scope: FrameId,
    ) -> Result<(), AdapterError> {
        self.frames.reserve_one(heap)?;
        let parent = session.fg.reading_id;
        let id = session.prepare_reading()?;
        let skipping = self
            .current
            .as_mut()
            .filter(|_| session.reading().skipping());
        let writes = EntryWrites {
            selector: self
                .selection
                .map(|(host, _)| (PropertyId { host, field: 0 }, Value::int(id.0 as i64))),
            skipping: skipping.as_ref().map(|model| model.reading),
        };
        if !aside_vm::PropertyWrites::is_empty(&writes) {
            heap.publish_host_properties(&writes)?;
        }
        // All fallible preparation precedes moving the original data and model.
        session.push_reading(id);
        if let Some(model) = skipping {
            // The atomic batch bypassed publish_control. Keep its cache in step.
            for field in SKIP_FIELDS {
                model.reading_values[field as usize] = Value::bool(false);
            }
        }
        self.frames.push_reserved(Context {
            parent,
            scope,
            model: self.current.take(),
        });
        self.skip_input = None;
        Ok(())
    }

    fn restore_parent(
        &mut self,
        heap: &mut Heap,
        session: &mut Reading,
    ) -> Result<(), AdapterError> {
        if let Some(model) = &mut self.current {
            // Disconnect the voice/scene condition before the scene's nodes retire.
            heap.retire_host(model.auto_condition)?;
            model.sync_reading(heap, session)?;
            model.install_interaction(heap, ProjectedInteraction::Idle)?;
            // Retained public models keep their final readable values. Receiver
            // operations resolve only live contexts; direct getter derivations
            // can unsubscribe from these models when the selector changes.
            heap.release_root(model.root)?;
        }
        session.pop_reading();
        self.current = self.frames.pop_back().unwrap().model;
        self.skip_input = None;
        if let Some((selection, _)) = self.selection {
            publish(heap, selection, 0, Value::int(session.fg.reading_id.0 as i64))?;
        }
        Ok(())
    }
}

impl Session {
    pub(in crate::aside) fn sync_context_conditions(&mut self) -> Result<(), AdapterError> {
        for frame in self.fg.narratives.frames.iter_mut() {
            if let Some(model) = &mut frame.model {
                let ready = model.condition(self.vm.heap())?;
                self.reading.with_reading(frame.parent, |context| {
                    context.set_auto_condition(ready);
                    model.sync_reading(self.vm.heap_mut(), context)
                })??;
            }
        }
        Ok(())
    }

    pub(in crate::aside) fn begin_reading(
        &mut self,
        ticket: HostTicket,
    ) -> Result<(), AdapterError> {
        self.check_story_wait(ticket)?;
        self.sync_narrative()?;
        self.fg.narratives
            .enter(self.vm.heap_mut(), &mut self.reading, ticket.frame)
    }

    pub(in crate::aside) fn end_reading(&mut self, scope: FrameId) -> Result<(), AdapterError> {
        if !self
            .fg.narratives
            .frames
            .items()
            .back()
            .is_some_and(|frame| frame.scope == scope)
        {
            return Ok(());
        }
        // Reserve against the child's accumulated progress before releasing roots.
        self.reading.reserve_parent_read_progress()?;
        self.reading.cancel_interaction();
        self.reading.take_completion();
        let previous = self.reading.fg.reading_data.control;
        self.reading.fg.reading_data.control = crate::reading::ReadingControl::default();
        self.reading.fg.reading_data.control.activate_after(previous);
        self.fg.narratives
            .restore_parent(self.vm.heap_mut(), &mut self.reading)?;
        self.sync_narrative()
    }

    pub(in crate::aside) fn sync_parked_narratives(&mut self) -> Result<(), AdapterError> {
        for frame in self.fg.narratives.frames.iter_mut() {
            if let Some(model) = &mut frame.model {
                self.reading.with_reading(frame.parent, |context| {
                    model.sync(self.vm.heap_mut(), context)
                })??;
            }
        }
        Ok(())
    }
}
