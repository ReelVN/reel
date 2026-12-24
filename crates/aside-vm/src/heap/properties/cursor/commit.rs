//! Recheck the prepared snapshot, then reserve all fallible storage before
//! publishing model observations, binding changes and property values in order.
use super::*;

impl Heap {
    /// Admit one complete publication. Insufficient work preserves the plan and
    /// every previous value and binding; fallible edge preparation comes first.
    pub fn commit_property_batch(
        &mut self,
        batch: PropertyBatch,
        writes: &dyn PropertyWrites,
        work_budget: u64,
    ) -> Result<PropertyBatchProgress, HeapError> {
        self.property_work_used.set(0);
        let plan = batch.0;
        if self.property_batch_is_stale(plan)? {
            return self.try_restart_property_batch(plan, work_budget);
        }
        if self.cursor_phase(plan)? != Phase::PREPARED {
            return Err(HeapError::WrongKind);
        }
        let required = self.cursor_number(plan, State::CommitWork)?;
        if work_budget < required {
            return Ok(PropertyBatchProgress::Prepared {
                work: 0,
                required_commit_work: required,
            });
        }
        self.property_work_used.set(16);
        let traversal = self.property_traversal_work.get();
        let Some(adoptions) = self.verify_batch_versions(plan)? else {
            return self.restart_property_batch(plan);
        };
        if let Some(required_commit_work) = self.revalidate_batch(plan, writes, required)? {
            return Ok(PropertyBatchProgress::Prepared {
                work: self.property_work_used.get(),
                required_commit_work,
            });
        }
        let script = self.cursor_state(plan, State::Script)?.as_bool() == Some(true);
        self.property_bindings.clear();
        if let Err(error) = self.reserve_cursor_publication(plan, writes, script) {
            self.discard_binding_plan()?;
            self.property_work_used.set(
                self.property_work_used.get() + self.property_traversal_work.get() - traversal,
            );
            return Err(error);
        }
        for index in 0..self.sequence_len(adoptions)? {
            self.publish_model_adoption(self.sequence_get(adoptions, index)?)?;
        }
        self.commit_batch_bindings(writes)?;
        for index in 0..self.cursor_len(plan)? {
            self.charge_property_work(16);
            let entry = self.cursor_records(plan)?.cursor_entry(index)?;
            self.commit_property_value(entry.property, entry.value, script)?;
        }
        self.property_bindings.clear();
        self.cursor_set(plan, State::Phase, Phase::COMMITTED.0)?;
        self.property_work_used.set(
            self.property_work_used.get() + 16 + self.property_traversal_work.get() - traversal,
        );
        debug_assert!(self.property_work_used.get() <= required);
        Ok(PropertyBatchProgress::Committed {
            work: self.property_work_used.get(),
        })
    }

    // A stale proof invalidates the entire proposal. Only a current plan
    // returns its original model adoption list for publication.
    fn verify_batch_versions(&self, plan: Value) -> Result<Option<Value>, HeapError> {
        let inputs = self.cursor_state(plan, State::Inputs)?;
        for offset in (0..self.sequence_len(inputs)?).step_by(INPUT_FIELDS as usize) {
            self.charge_property_work(16);
            let record = self.read_object(inputs)?;
            if let Some(version) = record.sequence_get(offset + INPUT_VERSION)?.as_int() {
                let source = record.cursor_key(offset)?.0;
                if self
                    .info(self.property_fields(source.host)?)?
                    .content_version
                    != version as u64
                {
                    return Ok(None);
                }
            }
        }

        let graphs = self.cursor_state(plan, State::Graphs)?;
        for index in 0..self.sequence_len(graphs)? {
            let graph = self.sequence_get(graphs, index)?;
            let proofs = self.property_graph_versions_len(graph)?;
            if !self.check_version_proofs(proofs, |proof| {
                self.property_graph_version_valid(graph, proof)
            })? {
                return Ok(None);
            }
        }

        for index in 0..self.cursor_len(plan)? {
            self.charge_property_work(16);
            let entries = self.cursor_records(plan)?;
            let offset = index * FIELDS;
            let (property, flags) = entries.cursor_key(offset)?;
            let expected = entries.cursor_integer(offset + VERSION)? as u64;
            let reactive = entries.sequence_get(offset + REACTIVE)?;
            let reactive_version = entries.cursor_integer(offset + REACTIVE_VERSION)? as u64;
            let actual_reactive = self
                .object(self.key(property.host)?)?
                .reactive_subscribers();
            if !reactive.same_bits(actual_reactive)
                || (!reactive.same_bits(Value::NULL)
                    && self.info(reactive)?.content_version != reactive_version)
                || self
                    .info(self.property_fields(property.host)?)?
                    .content_version
                    != expected
            {
                return Ok(None);
            }
            // Requiring writeback changes metadata without touching the field
            // or its binding. A read-only proposal must repeat validation if
            // the host added that constraint between slices.
            if flags & WRITABLE == 0 && self.property_requires_write(property)? {
                return Ok(None);
            }
        }

        let adoptions = self.cursor_state(plan, State::Adoptions)?;
        for index in 0..self.sequence_len(adoptions)? {
            let adoption = self.sequence_get(adoptions, index)?;
            let proofs = self.model_adoption_versions_len(adoption)?;
            if !self.check_version_proofs(proofs, |proof| {
                self.model_adoption_version_valid(adoption, proof)
            })? {
                return Ok(None);
            }
        }
        Ok(Some(adoptions))
    }

    fn check_version_proofs(
        &self,
        count: u32,
        valid: impl Fn(u32) -> Result<bool, HeapError>,
    ) -> Result<bool, HeapError> {
        for proof in 0..count {
            self.charge_property_work(16);
            if !valid(proof)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    // Only validators that charged work during preparation need replay.
    // Increasing a grant preserves the proposal and requests a new admission.
    fn revalidate_batch(
        &mut self,
        plan: Value,
        writes: &dyn PropertyWrites,
        required: u64,
    ) -> Result<Option<u64>, HeapError> {
        for index in 0..self.cursor_len(plan)? {
            let entries = self.cursor_entries(plan)?;
            let records = self.read_object(entries)?;
            let grant = records.cursor_integer(index * FIELDS + VALIDATION)? as u64;
            if grant == 0 {
                continue;
            }
            self.charge_property_work(16);
            self.property_index_work.set(0);
            let view = PropertyRead::cursor(self, writes, plan);
            let (result, validation_work) = self.property_validation_budget(grant, || {
                let entry = records.cursor_entry(index)?;
                view.validate(entry.property, entry.value)
            });
            self.charge_property_work(validation_work + self.property_index_work.get());
            if let Some(next) = validation_retry(grant, result)? {
                self.set_field(
                    entries,
                    index * FIELDS + VALIDATION,
                    Value::int(next as i64),
                )?;
                let revised = required + next - grant;
                self.cursor_set(plan, State::CommitWork, revised)?;
                return Ok(Some(revised));
            }
        }
        Ok(None)
    }

    fn reserve_cursor_publication(
        &mut self,
        plan: Value,
        writes: &dyn PropertyWrites,
        script: bool,
    ) -> Result<(), HeapError> {
        for index in 0..self.cursor_len(plan)? {
            self.charge_property_work(16);
            let entry = self.cursor_records(plan)?.cursor_entry(index)?;
            self.prepare_property_storage(entry.property, entry.value, script)?;
        }
        self.prepare_batch_bindings(writes, Disconnects::Prepared)
    }
}
