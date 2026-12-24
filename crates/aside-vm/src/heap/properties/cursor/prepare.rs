//! Resolve candidate bindings, propagate values and validate the whole proposal.
use super::*;
use crate::heap::model::ModelAdoptionProgress;
use crate::heap::reactive::PropertyGraphProgress;

impl Batch {
    pub(super) fn required_work(&self, heap: &Heap) -> Result<u64, HeapError> {
        if self.committed() {
            return Ok(0);
        }
        if self.revision != Some(heap.binding_revision) {
            return Ok(PropertyBatch::INITIAL_WORK);
        }
        let extra = match self.phase {
            Phase::Inputs => self.assignments.0.growth_work(),
            Phase::Direct | Phase::Targets | Phase::Subscribers => self.entries.growth_work(),
            Phase::Validate => self.validation_work,
            Phase::Graphs if self.cursor < self.graphs.len() => {
                heap.property_graph_required_work(self.graphs[self.cursor])?
            }
            Phase::Adoptions if self.cursor < self.adoptions.len() => {
                heap.model_adoption_required_work(self.adoptions[self.cursor])?
            }
            Phase::Prepared => return Ok(self.publication_work(heap)),
            _ => 0,
        };
        ITEM_WORK.checked_add(extra).ok_or(HeapError::OutOfBounds)
    }
    pub(super) fn prepare(
        &mut self,
        heap: &mut Heap,
        writes: &dyn PropertyWrites,
        budget: u64,
    ) -> Result<PropertyBatchProgress, HeapError> {
        heap.begin_property_configuration_work();
        if self.committed() {
            return Ok(Committed { work: 0 });
        }
        if self.revision != Some(heap.binding_revision) {
            return Ok(self.restart(heap, budget));
        }
        while self.phase != Phase::Prepared {
            let required = self.required_work(heap)?;
            let work = heap.property_configuration_work();
            if budget - work < required {
                return Ok(Preparing {
                    work,
                    required_work: required,
                });
            }
            let grant = required - ITEM_WORK;
            heap.charge_property_work(ITEM_WORK);
            match self.phase {
                Phase::Inputs => self.capture_input(heap, writes, grant)?,
                Phase::Resolve => self.resolve_source(heap)?,
                Phase::Direct => self.direct_value(heap)?,
                Phase::Targets => self.target_value(heap)?,
                Phase::Subscribers => self.subscriber_value(heap)?,
                Phase::Validate => self.validate_entry(heap)?,
                Phase::Graphs => self.check_graph(heap, grant)?,
                Phase::Adoptions => self.check_adoption(heap, grant)?,
                _ => unreachable!(),
            }
            debug_assert!(heap.property_configuration_work() - work <= required);
        }
        Ok(Prepared {
            work: heap.property_configuration_work(),
            required_commit_work: self.publication_work(heap),
        })
    }
    fn capture_input(
        &mut self,
        heap: &mut Heap,
        writes: &dyn PropertyWrites,
        growth: u64,
    ) -> Result<(), HeapError> {
        if self.cursor == writes.len() {
            self.start(Phase::Resolve);
            return Ok(());
        }
        let (target, value) = writes.get(self.cursor).ok_or(HeapError::OutOfBounds)?;
        if self.assignments.0.position(target).is_some() {
            return Err(HeapError::PropertyConflict);
        }
        let writable = heap.proposal_access(target)?;
        if heap.is_property_ref(value) && !writable {
            return Err(HeapError::ReadOnly);
        }
        heap.barrier(target.host)?;
        heap.barrier(value)?;
        heap.charge_property_work(growth);
        self.assignments.0.insert(
            heap,
            target,
            Input {
                value,
                source: target,
                access: Value::bool(writable),
                version: None,
            },
        )?;
        self.cursor += 1;
        Ok(())
    }
    fn resolve_source(&mut self, heap: &mut Heap) -> Result<(), HeapError> {
        if self.cursor == self.assignments.len() {
            self.start(Phase::Direct);
            return Ok(());
        }
        let source = self.assignments.0.items[self.cursor].1.source;
        let binding = self
            .assignments
            .binding(heap, source, &mut self.changed_edges)?;
        let input = &mut self.assignments.0.items[self.cursor].1;
        if binding.same_bits(Value::NULL) {
            if !heap.is_property_ref(input.value)
                && input.access.as_bool() != Some(true)
                && (!self.publication || input.access.as_bool().is_none())
            {
                return Err(HeapError::ReadOnly);
            }
            self.changed_edges = 0;
            self.cursor += 1;
            return Ok(());
        }
        let (next, permission) = heap.property_ref(binding)?;
        if !permission && heap.property_mapping(binding)?.is_some() {
            if input.access.as_bool().is_some() {
                input.access = heap.alloc_array(&[Value::NULL])?;
            }
            heap.array_push(input.access, binding)?;
        } else if input.access.as_bool() == Some(true) {
            input.access = Value::bool(permission && heap.property_access(next)?);
        }
        heap.barrier(next.host)?;
        input.source = next;
        Ok(())
    }
    fn stage(
        &mut self,
        heap: &mut Heap,
        property: PropertyId,
        value: Value,
        proposal: Proposal,
        writable: bool,
    ) -> Result<(), HeapError> {
        let existing = self.entries.position(property);
        if existing.is_some_and(|i| self.entries.items[i].1.rebound) {
            return Ok(());
        }
        let value = proposal.resolve(heap, property, value)?;
        let rebound = proposal.rebound();
        if let Some(i) = existing {
            let old = &mut self.entries.items[i].1;
            if !heap.same_value(old.value, value) {
                return Err(HeapError::PropertyConflict);
            }
            old.rebound |= rebound;
            return Ok(());
        }
        let version = heap
            .info(heap.property_fields(property.host)?)?
            .content_version;
        let reactive = heap
            .object(heap.key(property.host)?)?
            .extras(&heap.changes)
            .reactive_subscribers;
        let reactive_version = if reactive.same_bits(Value::NULL) {
            0
        } else {
            heap.info(reactive)?.content_version
        };
        // A private plan cannot cross a collection. The first yield roots
        // all entries together. Only later appends need insertion barriers.
        if self.retained {
            for edge in [property.host, value, reactive] {
                heap.barrier(edge)?;
            }
        }
        heap.charge_property_work(self.entries.growth_work());
        self.entries.insert(
            heap,
            property,
            Entry {
                value,
                version,
                reactive,
                reactive_version,
                writable,
                rebound,
                validation: 0,
            },
        )
    }
    fn direct_value(&mut self, heap: &mut Heap) -> Result<(), HeapError> {
        if self.cursor == self.assignments.len() {
            self.start(Phase::Targets);
            return Ok(());
        }
        let input = self.assignments.0.items[self.cursor].1;
        if !heap.is_property_ref(input.value) {
            self.stage(
                heap,
                input.source,
                input.value,
                Proposal::Input { rebound: false },
                heap.proposal_access(input.source)?,
            )?;
        }
        self.cursor += 1;
        Ok(())
    }
    fn target_value(&mut self, heap: &mut Heap) -> Result<(), HeapError> {
        if self.cursor == self.assignments.len() {
            self.start(Phase::Subscribers);
            return Ok(());
        }
        let (target, input) = self.assignments.0.items[self.cursor];
        let rebound = heap.is_property_ref(input.value);
        let mapped = input.access.as_bool().is_none();
        let mut value = if mapped {
            heap.sequence_get(input.access, 0)?
        } else {
            Value::NULL
        };
        if value.same_bits(Value::NULL) {
            value = self.read(heap, input.source)?;
            if rebound {
                self.assignments.0.items[self.cursor].1.version = Some(
                    heap.info(heap.property_fields(input.source.host)?)?
                        .content_version,
                );
            }
        }
        if mapped {
            let reference = heap
                .array_pop(input.access)?
                .ok_or(HeapError::TypeMismatch)?;
            value = heap.map_property_value(reference, value)?;
            if heap.sequence_len(input.access)? > 1 {
                return heap.set_field(input.access, 0, value);
            }
        }
        self.stage(
            heap,
            target,
            value,
            Proposal::Input { rebound },
            input.access.as_bool() == Some(true),
        )?;
        if rebound {
            self.plan_binding(heap, target, input.source, input.value)?;
        }
        self.cursor += 1;
        Ok(())
    }
    fn plan_binding(
        &mut self,
        heap: &mut Heap,
        target: PropertyId,
        source: PropertyId,
        reference: Value,
    ) -> Result<(), HeapError> {
        if heap.is_derived(source.host)? {
            let graph = heap.begin_property_cycle(target, source)?;
            push(heap, &mut self.graphs, graph)?;
        }
        let previous = heap.property_binding(target)?;
        let mut cost = 128;
        if !previous.same_bits(Value::NULL) {
            let old = heap.property_ref(previous)?.0;
            let subscribers = heap.subscribers(old)?;
            if !subscribers.same_bits(Value::NULL) {
                cost += u64::from(heap.sequence_len(subscribers)? / 2) * 8;
            }
            if heap.is_derived(old.host)? {
                let graph = heap.begin_property_disconnect(old.host)?;
                push(heap, &mut self.graphs, graph)?;
            }
        }
        let direct = heap.property_ref(reference)?.0;
        cost += u64::from(heap.property_storage_len(target.host)?) * 4;
        cost += u64::from(heap.property_storage_len(direct.host)?) * 4;
        self.commit_work += cost;
        Ok(())
    }
    fn subscriber_value(&mut self, heap: &mut Heap) -> Result<(), HeapError> {
        if self.cursor == self.entries.items.len() {
            self.start(Phase::Validate);
            return Ok(());
        }
        let (source, entry) = self.entries.items[self.cursor];
        let list = heap.subscribers(source)?;
        let len = if list.same_bits(Value::NULL) {
            0
        } else {
            heap.sequence_len(list)?
        };
        // Pruning swaps the last live pair into the gap. If another traversal
        // pruned during a yield, revisit this list. Staging coalesces repeats.
        if self.subscriber_len != len {
            self.subscriber = 0;
            self.subscriber_len = len;
        }
        if self.subscriber == len {
            self.cursor += 1;
            self.subscriber = 0;
            return Ok(());
        }
        if let Some((property, proposal)) = heap.visit_subscriber(list, self.subscriber)? {
            let permission = heap.property_ref(heap.property_binding(property)?)?.1;
            let writable = entry.writable && permission && heap.property_access(property)?;
            self.stage(heap, property, entry.value, proposal, writable)?;
            self.subscriber += 2;
        } else {
            self.subscriber_len -= 2;
        }
        Ok(())
    }
    fn validate_entry(&mut self, heap: &mut Heap) -> Result<(), HeapError> {
        if self.cursor == self.entries.items.len() {
            self.start(Phase::Graphs);
            return Ok(());
        }
        let (property, entry) = self.entries.items[self.cursor];
        let grant = self.validation_work;
        let (result, used) = heap.property_validation_budget(grant, || {
            PropertyRead::cursor(heap, self).validate(property, entry.value)
        });
        heap.charge_property_work(used);
        if let Some(next) = validation_retry(grant, result)? {
            self.validation_work = next;
            return Ok(());
        }
        self.validation_work = 64;
        // Fixed-cost validators can read a mutable argument without querying
        // another property. Its contents may change during a budget yield.
        if used != 0
            || heap
                .object(heap.key(property.host)?)?
                .extras(&heap.changes)
                .host_validator
                .is_some()
        {
            self.entries.items[self.cursor].1.validation = grant;
            self.commit_work += 16 + grant;
        }
        if heap.object(heap.key(property.host)?)?.model() && heap.model_candidate(entry.value)? {
            let adoption = heap.begin_model_adoption(entry.value)?;
            push(heap, &mut self.adoptions, adoption)?;
        }
        if !entry.writable && heap.property_requires_write(property)? {
            return Err(HeapError::ReadOnly);
        }
        let notifications = if entry.reactive.same_bits(Value::NULL) {
            0
        } else {
            u64::from(heap.sequence_len(entry.reactive)?)
        };
        self.commit_work +=
            48 + notifications * 8 + heap.property_storage_work(property, self.script)?;
        self.cursor += 1;
        Ok(())
    }
    fn check_graph(&mut self, heap: &mut Heap, grant: u64) -> Result<(), HeapError> {
        if self.cursor == self.graphs.len() {
            self.start(Phase::Adoptions);
            self.commit_work += self.assignments.len() as u64 * 32;
            return Ok(());
        }
        let graph = self.graphs[self.cursor];
        if !heap.property_graph_can_resume(graph)? {
            self.reset(heap.binding_revision);
            return Ok(());
        }
        let before = heap.property_graph_work(graph)?;
        let progress = heap.step_property_graph(graph, &self.assignments, grant);
        match progress {
            Ok(PropertyGraphProgress::Preparing {
                work,
                required_work,
            }) => {
                debug_assert!(work <= grant && required_work > grant - work);
                heap.charge_property_work(work);
            }
            Ok(PropertyGraphProgress::Complete {
                work,
                disconnect_work,
            }) => {
                heap.charge_property_work(work);
                self.commit_work += disconnect_work
                    + u64::from(heap.property_graph_versions_len(graph)?) * ITEM_WORK;
                self.cursor += 1;
            }
            Err(error) => {
                heap.charge_property_work(heap.property_graph_work(graph)? - before);
                return Err(error);
            }
        }
        Ok(())
    }
    fn check_adoption(&mut self, heap: &mut Heap, grant: u64) -> Result<(), HeapError> {
        if self.cursor == self.adoptions.len() {
            self.start(Phase::Prepared);
            return Ok(());
        }
        let adoption = self.adoptions[self.cursor];
        let before = heap.model_adoption_work(adoption)?;
        let progress = heap.step_model_adoption(adoption, grant);
        match progress {
            Ok(ModelAdoptionProgress::Preparing {
                work,
                required_work,
            }) => {
                debug_assert!(work <= grant && required_work > grant - work);
                heap.charge_property_work(work);
            }
            Ok(ModelAdoptionProgress::Complete { work, commit_work }) => {
                heap.charge_property_work(work);
                self.commit_work +=
                    commit_work + u64::from(heap.model_adoption_versions_len(adoption)?) * 16;
                self.cursor += 1;
            }
            Err(error) => {
                heap.charge_property_work(heap.model_adoption_work(adoption)? - before);
                return Err(error);
            }
        }
        Ok(())
    }
}
