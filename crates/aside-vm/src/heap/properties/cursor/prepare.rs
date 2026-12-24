//! Advance one admitted item in the rooted proposal. The driver owns slice
//! limits and settlement, including any work spent before an error.
use super::*;
use crate::heap::model::ModelAdoptionProgress;
use crate::heap::reactive::PropertyGraphProgress;

impl Heap {
    // These bounds admit every controlled index read/write before the item.
    // Each critical-bit path visits at most 96 branches, with two u32 reads per
    // branch. Settlement charges actual index accesses, plus fixed bookkeeping.
    pub(super) fn property_batch_step_work(
        &self,
        plan: Value,
        phase: Phase,
    ) -> Result<u64, HeapError> {
        let additional = match phase {
            Phase::DIRECT_VALUES | Phase::SUBSCRIBERS => 2 * index::PATH_WORK + 8,
            Phase::TARGET_VALUES => 5 * index::PATH_WORK + 8,
            Phase::VALIDATE => self.cursor_number(plan, State::ValidationWork)?,
            Phase::PROPERTY_GRAPHS => {
                let graphs = self.cursor_state(plan, State::Graphs)?;
                let cursor = self.cursor_number(plan, State::Cursor)? as u32;
                if cursor < self.sequence_len(graphs)? {
                    self.property_graph_required_work(self.sequence_get(graphs, cursor)?)?
                } else {
                    0
                }
            }
            Phase::MODEL_ADOPTIONS => {
                let adoptions = self.cursor_state(plan, State::Adoptions)?;
                let cursor = self.cursor_number(plan, State::Cursor)? as u32;
                if cursor < self.sequence_len(adoptions)? {
                    self.model_adoption_required_work(self.sequence_get(adoptions, cursor)?)?
                } else {
                    0
                }
            }
            _ => 0,
        };
        Ok(ITEM_WORK + additional)
    }

    pub(super) fn prepare_property_item(
        &mut self,
        plan: Value,
        phase: Phase,
        writes: &dyn PropertyWrites,
        required: u64,
        work: &mut u64,
    ) -> Result<(), HeapError> {
        let cursor = self.cursor_number(plan, State::Cursor)? as u32;
        let grant = required - ITEM_WORK;
        match phase {
            Phase::RESOLVE_SOURCES => self.resolve_batch_source(plan, cursor, writes, work),
            Phase::DIRECT_VALUES => self.stage_direct_value(plan, cursor, writes),
            Phase::TARGET_VALUES => self.stage_target_value(plan, cursor, writes),
            Phase::SUBSCRIBERS => self.stage_subscriber(plan, cursor),
            Phase::VALIDATE => self.validate_batch_entry(plan, cursor, writes, grant, work),
            Phase::PROPERTY_GRAPHS => self.check_batch_graph(plan, cursor, writes, grant, work),
            Phase::MODEL_ADOPTIONS => self.check_model_adoption(plan, cursor, grant, work),
            _ => Err(HeapError::TypeMismatch),
        }
    }

    fn resolve_batch_source(
        &mut self,
        plan: Value,
        cursor: u32,
        writes: &dyn PropertyWrites,
        work: &mut u64,
    ) -> Result<(), HeapError> {
        if cursor as usize == writes.len() {
            return self.start_property_phase(plan, Phase::DIRECT_VALUES);
        }
        let (target, input) = writes.get(cursor as usize).ok_or(HeapError::OutOfBounds)?;
        let mut walk = self.cursor_state(plan, State::SourceWalk)?;
        if self.cursor_state(plan, State::SourceActive)?.as_bool() != Some(true) {
            if self.is_property_ref(input) && !self.property_access(target)? {
                return Err(HeapError::ReadOnly);
            }
            if walk.same_bits(Value::NULL) {
                walk = self.begin_property_source_walk(target, None)?;
                self.set_field(plan, State::SourceWalk as u32, walk)?;
            } else {
                self.reset_property_source_walk(walk, target, None)?;
            }
            self.set_field(plan, State::SourceActive as u32, Value::bool(true))?;
            return Ok(());
        }

        let (source, access) = match self.step_property_source_walk(walk, writes, SOURCE_WORK)? {
            SourceWalkProgress::Preparing {
                work: used,
                required_work,
            } => {
                debug_assert!(used <= SOURCE_WORK);
                debug_assert_eq!(required_work, SOURCE_WORK);
                *work = used;
                return Ok(());
            }
            SourceWalkProgress::Resolved {
                work: used,
                source,
                access,
            } => {
                *work = used;
                (source, access)
            }
        };
        if !self.is_property_ref(input) && access.as_bool() != Some(true) {
            let publication = self.cursor_state(plan, State::Publication)?.as_bool() == Some(true);
            if !publication || access.as_bool().is_none() {
                return Err(HeapError::ReadOnly);
            }
        }
        let resolved = self.cursor_state(plan, State::Inputs)?;
        for value in [
            source.host,
            Value::int(i64::from(source.field)),
            access,
            Value::NULL,
        ] {
            self.array_push(resolved, value)?;
        }
        self.cursor_set(plan, State::Cursor, u64::from(cursor + 1))?;
        self.set_field(plan, State::SourceActive as u32, Value::bool(false))
    }

    fn stage_direct_value(
        &mut self,
        plan: Value,
        cursor: u32,
        writes: &dyn PropertyWrites,
    ) -> Result<(), HeapError> {
        if cursor as usize == writes.len() {
            return self.start_property_phase(plan, Phase::TARGET_VALUES);
        }
        let (_, value) = writes.get(cursor as usize).ok_or(HeapError::OutOfBounds)?;
        if !self.is_property_ref(value) {
            let resolved = self.cursor_state(plan, State::Inputs)?;
            let source = self
                .read_object(resolved)?
                .cursor_key(cursor * INPUT_FIELDS)?
                .0;
            self.cursor_push(
                plan,
                source,
                value,
                Proposal::Input { rebound: false },
                self.property_access(source)?,
            )?;
        }
        self.cursor_set(plan, State::Cursor, u64::from(cursor + 1))
    }

    fn stage_target_value(
        &mut self,
        plan: Value,
        cursor: u32,
        writes: &dyn PropertyWrites,
    ) -> Result<(), HeapError> {
        if cursor as usize == writes.len() {
            return self.start_property_phase(plan, Phase::SUBSCRIBERS);
        }
        let (target, input) = writes.get(cursor as usize).ok_or(HeapError::OutOfBounds)?;
        let rebound = self.is_property_ref(input);
        let resolved = self.cursor_state(plan, State::Inputs)?;
        let offset = cursor * INPUT_FIELDS;
        let inputs = self.read_object(resolved)?;
        let source = inputs.cursor_key(offset)?.0;
        let access = inputs.sequence_get(offset + INPUT_ACCESS)?;
        let mut value = if access.as_bool().is_some() {
            Value::NULL
        } else {
            self.sequence_get(access, 0)?
        };
        if value.same_bits(Value::NULL) {
            value = self.cursor_property_read(plan, source)?;
            if rebound {
                let version = self
                    .info(self.property_fields(source.host)?)?
                    .content_version;
                self.set_counter(resolved, offset + INPUT_VERSION, version)?;
            }
        }
        if access.as_bool().is_none() {
            let mappings = access;
            let reference = self.array_pop(mappings)?.ok_or(HeapError::TypeMismatch)?;
            value = self.map_property_value(reference, value)?;
            if self.sequence_len(mappings)? > 1 {
                self.set_field(mappings, 0, value)?;
                return Ok(());
            }
        }
        self.cursor_push(
            plan,
            target,
            value,
            Proposal::Input { rebound },
            access.as_bool() == Some(true),
        )?;
        if rebound {
            self.plan_batch_rebinding(plan, target, source, input)?;
        }
        self.cursor_set(plan, State::Cursor, u64::from(cursor + 1))
    }

    fn plan_batch_rebinding(
        &mut self,
        plan: Value,
        target: PropertyId,
        source: PropertyId,
        input: Value,
    ) -> Result<(), HeapError> {
        let graphs = self.cursor_state(plan, State::Graphs)?;
        if self.object(self.key(source.host)?)?.derived() {
            let graph = self.begin_property_cycle(target, source)?;
            self.array_push(graphs, graph)?;
        }
        let previous = self.property_binding(target)?;
        let mut binding_work = 128u64;
        if !previous.same_bits(Value::NULL) {
            let previous_source = self.property_ref(previous)?.0;
            let subscribers = self.subscribers(previous_source)?;
            if !subscribers.same_bits(Value::NULL) {
                binding_work += u64::from(self.sequence_len(subscribers)? / 2) * 8;
            }
            if self.object(self.key(previous_source.host)?)?.derived() {
                let graph = self.begin_property_disconnect(previous_source.host)?;
                self.array_push(graphs, graph)?;
            }
        }
        let direct = self.property_ref(input)?.0;
        binding_work += u64::from(self.property_storage_len(target.host)?) * 4;
        binding_work += u64::from(self.property_storage_len(direct.host)?) * 4;
        self.cursor_set(
            plan,
            State::CommitWork,
            self.cursor_number(plan, State::CommitWork)? + binding_work,
        )
    }

    fn stage_subscriber(&mut self, plan: Value, cursor: u32) -> Result<(), HeapError> {
        if cursor == self.cursor_len(plan)? {
            return self.start_property_phase(plan, Phase::VALIDATE);
        }
        let entries = self.cursor_entries(plan)?;
        let offset = cursor * FIELDS;
        let (source, flags) = self.read_object(entries)?.cursor_key(offset)?;
        let list = self.subscribers(source)?;
        let subscriber = self.cursor_number(plan, State::Subscriber)? as u32;
        if list.same_bits(Value::NULL) || subscriber == self.sequence_len(list)? {
            self.cursor_set(plan, State::Cursor, u64::from(cursor + 1))?;
            return self.cursor_set(plan, State::Subscriber, 0);
        }
        if let Some((property, proposal)) =
            self.visit_subscriber(list, subscriber, SubscriberVisit::Upgrade)?
        {
            let permission = self.property_ref(self.property_binding(property)?)?.1;
            let writable = flags & WRITABLE != 0 && permission && self.property_access(property)?;
            let value = self.sequence_get(entries, offset + VALUE)?;
            self.cursor_push(plan, property, value, proposal, writable)?;
        }
        self.cursor_set(plan, State::Subscriber, u64::from(subscriber + 2))
    }

    fn validate_batch_entry(
        &mut self,
        plan: Value,
        cursor: u32,
        writes: &dyn PropertyWrites,
        grant: u64,
        work: &mut u64,
    ) -> Result<(), HeapError> {
        if cursor == self.cursor_len(plan)? {
            return self.start_property_phase(plan, Phase::PROPERTY_GRAPHS);
        }
        let CursorEntry {
            property,
            value,
            writable,
        } = self.cursor_records(plan)?.cursor_entry(cursor)?;
        let view = PropertyRead::cursor(self, writes, plan);
        let (result, validation_work) =
            self.property_validation_budget(grant, || view.validate(property, value));
        *work += validation_work;
        if let Some(next) = validation_retry(grant, result)? {
            return self.cursor_set(plan, State::ValidationWork, next);
        }
        self.cursor_set(plan, State::ValidationWork, 64)?;
        if validation_work != 0 {
            self.set_counter(
                self.cursor_entries(plan)?,
                cursor * FIELDS + VALIDATION,
                grant,
            )?;
            self.cursor_set(
                plan,
                State::CommitWork,
                self.cursor_number(plan, State::CommitWork)? + 16 + grant,
            )?;
        }
        if self.object(self.key(property.host)?)?.model() && self.model_candidate(value)? {
            let adoption = self.begin_model_adoption(value)?;
            self.array_push(self.cursor_state(plan, State::Adoptions)?, adoption)?;
        }
        if self.property_requires_write(property)? && !writable {
            return Err(HeapError::ReadOnly);
        }
        let reactive = self
            .object(self.key(property.host)?)?
            .extras(&self.changes)
            .reactive_subscribers;
        let notifications = if reactive.same_bits(Value::NULL) {
            0
        } else {
            u64::from(self.sequence_len(reactive)? / 2)
        };
        self.cursor_set(
            plan,
            State::CommitWork,
            self.cursor_number(plan, State::CommitWork)?
                + 48
                + notifications * 8
                + self.property_storage_work(
                    property,
                    self.cursor_state(plan, State::Script)?.as_bool() == Some(true),
                )?,
        )?;
        self.cursor_set(plan, State::Cursor, u64::from(cursor + 1))
    }

    fn check_batch_graph(
        &mut self,
        plan: Value,
        cursor: u32,
        writes: &dyn PropertyWrites,
        grant: u64,
        work: &mut u64,
    ) -> Result<(), HeapError> {
        let graphs = self.cursor_state(plan, State::Graphs)?;
        if cursor == self.sequence_len(graphs)? {
            self.start_property_phase(plan, Phase::MODEL_ADOPTIONS)?;
            self.cursor_set(
                plan,
                State::CommitWork,
                self.cursor_number(plan, State::CommitWork)? + (writes.len() as u64) * 32,
            )?;
            return Ok(());
        }
        let graph = self.sequence_get(graphs, cursor)?;
        let before = self.property_graph_work(graph)?;
        let progress = self.step_property_graph(graph, writes, grant);
        *work += self.property_graph_work(graph)?.saturating_sub(before);
        match progress? {
            PropertyGraphProgress::Preparing {
                work: used,
                required_work,
            } => {
                debug_assert!(used <= grant);
                debug_assert!(required_work != 0);
            }
            PropertyGraphProgress::Complete {
                work: used,
                disconnect_work,
            } => {
                debug_assert!(used <= grant);
                let proofs = self.property_graph_versions_len(graph)?;
                self.cursor_set(
                    plan,
                    State::CommitWork,
                    self.cursor_number(plan, State::CommitWork)?
                        + disconnect_work
                        + u64::from(proofs) * ITEM_WORK,
                )?;
                self.cursor_set(plan, State::Cursor, u64::from(cursor + 1))?;
            }
        }
        Ok(())
    }

    fn check_model_adoption(
        &mut self,
        plan: Value,
        cursor: u32,
        grant: u64,
        work: &mut u64,
    ) -> Result<(), HeapError> {
        let adoptions = self.cursor_state(plan, State::Adoptions)?;
        if cursor == self.sequence_len(adoptions)? {
            return self.cursor_set(plan, State::Phase, Phase::PREPARED.0);
        }
        let adoption = self.sequence_get(adoptions, cursor)?;
        let before = self.model_adoption_work(adoption)?;
        let progress = self.step_model_adoption(adoption, grant);
        *work += self.model_adoption_work(adoption)?.saturating_sub(before);
        match progress? {
            ModelAdoptionProgress::Preparing {
                work: used,
                required_work,
            } => {
                debug_assert!(used <= grant);
                debug_assert!(required_work != 0);
            }
            ModelAdoptionProgress::Complete {
                work: used,
                commit_work,
            } => {
                debug_assert!(used <= grant);
                let proofs = self.model_adoption_versions_len(adoption)?;
                self.cursor_set(
                    plan,
                    State::CommitWork,
                    self.cursor_number(plan, State::CommitWork)?
                        + commit_work
                        + u64::from(proofs) * 16,
                )?;
                self.cursor_set(plan, State::Cursor, u64::from(cursor + 1))?;
            }
        }
        Ok(())
    }
}
