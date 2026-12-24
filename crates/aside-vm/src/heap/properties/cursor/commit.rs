//! A batch publishes only after all versions, permissions and storage agree.
use super::*;
impl Batch {
    pub(super) fn publication_work(&self, heap: &Heap) -> u64 {
        self.commit_work.saturating_add(
            (self.entries.items.len() as u64).saturating_mul(heap.captures.len() as u64 * 8),
        )
    }
    pub(super) fn commit(
        &mut self,
        heap: &mut Heap,
        budget: u64,
    ) -> Result<PropertyBatchProgress, HeapError> {
        heap.begin_property_configuration_work();
        if self.revision != Some(heap.binding_revision) {
            return Ok(self.restart(heap, budget));
        }
        if self.phase != Phase::Prepared {
            return Err(HeapError::WrongKind);
        }
        let required = self.publication_work(heap);
        if budget < required {
            return Ok(Prepared {
                work: 0,
                required_commit_work: required,
            });
        }
        heap.charge_property_work(16);
        if self.retained && !self.current(heap)? {
            return Ok(self.restart(heap, budget - heap.property_configuration_work()));
        }
        if self.retained && !self.validation_current(heap)? {
            return Ok(Prepared {
                work: heap.property_configuration_work(),
                required_commit_work: self.publication_work(heap),
            });
        }
        let traversal = heap.property_traversal_work.get();
        for &(property, entry) in &self.entries.items {
            heap.charge_property_work(16);
            heap.prepare_property_storage(property, entry.value, self.script)?;
        }
        heap.property_bindings.clear();
        if let Err(error) = heap.prepare_batch_bindings(&self.assignments) {
            heap.discard_binding_plan()?;
            heap.charge_property_work(heap.property_traversal_work.get() - traversal);
            return Err(error);
        }
        for &adoption in &self.adoptions {
            heap.publish_model_adoption(adoption)?;
        }
        heap.commit_batch_bindings(&self.assignments)?;
        for &(property, entry) in &self.entries.items {
            heap.charge_property_work(16);
            heap.commit_property_value(property, entry.value, self.script)?;
        }
        heap.property_bindings.clear();
        self.phase = Phase::Committed;
        heap.charge_property_work(16 + heap.property_traversal_work.get() - traversal);
        let work = heap.property_configuration_work();
        debug_assert!(work <= required);
        Ok(Committed { work })
    }
    fn current(&self, heap: &Heap) -> Result<bool, HeapError> {
        for &(target, input) in &self.assignments.0.items {
            heap.charge_property_work(16);
            // An ordinary target may have become observable during preparation.
            if (!self.publication || heap.is_property_ref(input.value))
                && !heap.proposal_access(target)?
            {
                return Ok(false);
            }
            if let Some(version) = input.version
                && heap
                    .info(heap.property_fields(input.source.host)?)?
                    .content_version
                    != version
            {
                return Ok(false);
            }
        }
        for &graph in &self.graphs {
            for proof in 0..heap.property_graph_versions_len(graph)? {
                heap.charge_property_work(16);
                if !heap.property_graph_version_valid(graph, proof)? {
                    return Ok(false);
                }
            }
        }
        for &(property, entry) in &self.entries.items {
            heap.charge_property_work(16);
            let live = heap
                .object(heap.key(property.host)?)?
                .extras(&heap.changes)
                .reactive_subscribers;
            if !entry.reactive.same_bits(live)
                || (!live.same_bits(Value::NULL)
                    && heap.info(live)?.content_version != entry.reactive_version)
                || heap
                    .info(heap.property_fields(property.host)?)?
                    .content_version
                    != entry.version
                || (!entry.writable && heap.property_requires_write(property)?)
            {
                return Ok(false);
            }
        }
        for &adoption in &self.adoptions {
            for proof in 0..heap.model_adoption_versions_len(adoption)? {
                heap.charge_property_work(16);
                if !heap.model_adoption_version_valid(adoption, proof)? {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
    // Recheck host validators against current argument contents and peer fields.
    fn validation_current(&mut self, heap: &Heap) -> Result<bool, HeapError> {
        for i in 0..self.entries.items.len() {
            let (property, entry) = self.entries.items[i];
            let grant = entry.validation;
            if grant == 0 {
                continue;
            }
            heap.charge_property_work(16);
            let (result, used) = heap.property_validation_budget(grant, || {
                PropertyRead::cursor(heap, self).validate(property, entry.value)
            });
            heap.charge_property_work(used);
            if let Some(next) = validation_retry(grant, result)? {
                self.entries.items[i].1.validation = next;
                self.commit_work += next - grant;
                return Ok(false);
            }
        }
        Ok(true)
    }
}
