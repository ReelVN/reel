//! Joint proposals borrow rooted input values; reusable plans retain identities
//! and unpublished binding edges instead of copying a host or parameter dictionary.
use super::*;
use std::cell::Cell;

// Larger proposals are resumed through the caller's rooted PropertyBatch.
const MAX_WRITES: usize = 8;
const MAX_PROPERTIES: usize = 32;
const READ_WORK: u64 = 2;
const VALIDATION_SETUP_WORK: u64 = 16;
const SMALL_VALIDATION_GRANT: u64 = 256;

fn check_limit(requested: u64, limit: u64) -> Result<u64, HeapError> {
    if requested > limit {
        return Err(HeapError::OperationLimit { requested, limit });
    }
    Ok(requested)
}

/// Stable property assignments whose values were evaluated once by the caller.
pub trait PropertyWrites {
    fn len(&self) -> usize;
    fn get(&self, index: usize) -> Option<(PropertyId, Value)>;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
impl PropertyWrites for [(PropertyId, Value)] {
    fn len(&self) -> usize {
        <[_]>::len(self)
    }
    fn get(&self, index: usize) -> Option<(PropertyId, Value)> {
        <[_]>::get(self, index).copied()
    }
}
impl<const N: usize> PropertyWrites for [(PropertyId, Value); N] {
    fn len(&self) -> usize {
        N
    }
    fn get(&self, index: usize) -> Option<(PropertyId, Value)> {
        self.as_slice().get(index).copied()
    }
}

// Binding walks always consult the original assignments. Only value lookups
// can use a completed index, either in reusable storage or a rooted cursor.
enum ReadPlan<'a> {
    Current,
    Proposed(&'a dyn PropertyWrites),
    Prepared(&'a dyn PropertyWrites),
    Cursor(&'a dyn PropertyWrites, Value),
}

/// A host's final proposed configuration. Cross-field validators use read,
/// host_property or dict_entry; other heap operations retain their usual view.
pub struct PropertyRead<'a> {
    heap: &'a Heap,
    plan: ReadPlan<'a>,
    work: Option<(&'a Cell<u64>, u64)>,
}

#[cfg(test)]
mod tests;
impl std::ops::Deref for PropertyRead<'_> {
    type Target = Heap;
    fn deref(&self) -> &Heap {
        self.heap
    }
}
impl<'a> PropertyRead<'a> {
    pub fn current(heap: &'a Heap) -> Self {
        Self {
            heap,
            plan: ReadPlan::Current,
            work: None,
        }
    }
    pub(in crate::heap) fn proposed(heap: &'a Heap, writes: &'a dyn PropertyWrites) -> Self {
        Self {
            heap,
            plan: ReadPlan::Proposed(writes),
            work: None,
        }
    }
    fn prepared(heap: &'a Heap, writes: &'a dyn PropertyWrites) -> Self {
        Self {
            heap,
            plan: ReadPlan::Prepared(writes),
            work: None,
        }
    }
    pub(super) fn cursor(heap: &'a Heap, writes: &'a dyn PropertyWrites, cursor: Value) -> Self {
        Self {
            heap,
            plan: ReadPlan::Cursor(writes, cursor),
            work: None,
        }
    }
    fn writes(&self) -> Option<&'a dyn PropertyWrites> {
        match self.plan {
            ReadPlan::Current => None,
            ReadPlan::Proposed(writes)
            | ReadPlan::Prepared(writes)
            | ReadPlan::Cursor(writes, _) => Some(writes),
        }
    }
    fn inputs(&self) -> impl Iterator<Item = Result<(PropertyId, Value), HeapError>> {
        self.writes().into_iter().flat_map(move |writes| {
            (0..writes.len()).map(move |index| {
                self.tick(1)?;
                writes.get(index).ok_or(HeapError::OutOfBounds)
            })
        })
    }
    fn limited(
        heap: &'a Heap,
        writes: &'a dyn PropertyWrites,
        work: &'a Cell<u64>,
        limit: u64,
    ) -> Self {
        let mut view = Self::proposed(heap, writes);
        view.work = Some((work, limit));
        view
    }
    fn tick(&self, amount: u64) -> Result<(), HeapError> {
        if let Some((work, limit)) = self.work {
            work.set(check_limit(work.get() + amount, limit)?);
        }
        Ok(())
    }
    fn replacement(&self, property: PropertyId) -> Result<Option<Value>, HeapError> {
        let mut result = None;
        for input in self.inputs() {
            let (target, value) = input?;
            if target.same(property) {
                if result.is_some() {
                    return Err(HeapError::PropertyConflict);
                }
                result = Some(value);
            }
        }
        Ok(result)
    }
    fn edge(&self, property: PropertyId) -> Result<(Value, bool), HeapError> {
        if let Some(value) = self.replacement(property)?
            && self.heap.is_property_ref(value)
        {
            return Ok((value, true));
        }
        Ok((self.heap.property_binding(property)?, false))
    }
    pub(in crate::heap) fn source(
        &self,
        property: PropertyId,
    ) -> Result<(PropertyId, bool), HeapError> {
        self.tick(4)?;
        self.source_avoiding(property, None)
    }
    pub(in crate::heap) fn source_avoiding(
        &self,
        mut property: PropertyId,
        forbidden: Option<PropertyId>,
    ) -> Result<(PropertyId, bool), HeapError> {
        let mut writable = self.heap.proposal_access(property)?;
        let mut changed_edges = 0;
        loop {
            self.tick(4)?;
            if forbidden.is_some_and(|target| target.same(property)) {
                return Err(HeapError::BindingCycle);
            }
            let (binding, proposed) = self.edge(property)?;
            if binding.same_bits(Value::NULL) {
                return Ok((property, writable));
            }
            if proposed {
                changed_edges += 1;
                // Existing connections are acyclic; a new cycle must revisit
                // an edge introduced by this finite proposal.
                if changed_edges > self.writes().map_or(0, |writes| writes.len()) {
                    return Err(HeapError::BindingCycle);
                }
            }
            let (source, permission) = self.heap.property_ref(binding)?;
            writable &= permission && self.heap.property_access(source)?;
            property = source;
        }
    }
    // A service can publish a read-only output but a numeric mapping has no
    // inverse write operation. The source walk has already checked for cycles.
    pub(super) fn check_publication_path(
        &self,
        mut property: PropertyId,
        source: PropertyId,
    ) -> Result<(), HeapError> {
        while !source.same(property) {
            let (reference, _) = self.edge(property)?;
            if self.heap.property_mapping(reference)?.is_some() {
                return Err(HeapError::ReadOnly);
            }
            property = self.heap.property_ref(reference)?.0;
        }
        Ok(())
    }
    pub(super) fn validate(&self, property: PropertyId, value: Value) -> Result<(), HeapError> {
        if self.heap.is_model_cell(property.host)? || self.heap.is_model_instance(property.host)? {
            self.heap
                .validate_host_property(property.host, property.field, value)
        } else if let Some(validate) = self
            .heap
            .object(self.heap.key(property.host)?)?
            .extras(&self.heap.changes)
            .host_validator
        {
            validate.validate(self, property.host, property.field, value)
        } else {
            Ok(())
        }
    }

    /// Resolve candidate bindings and scalar writes, rejecting distinct values
    /// that would write the same final binding endpoint.
    pub fn read(&self, property: PropertyId) -> Result<Value, HeapError> {
        match self.plan {
            ReadPlan::Current => self.heap.host_property(property),
            ReadPlan::Proposed(_) => self.read_proposed(property),
            ReadPlan::Prepared(_) => {
                let required = self.heap.property_batch.len() as u64 + 1;
                self.read_index(required, || {
                    self.heap.batch_position(property).map_or_else(
                        || self.heap.host_property(property),
                        |index| Ok(self.heap.property_batch[index].value),
                    )
                })
            }
            ReadPlan::Cursor(_, cursor) => {
                let required = self.heap.cursor_property_read_work(cursor)?;
                self.read_index(required, || {
                    self.heap.cursor_property_read(cursor, property)
                })
            }
        }
    }

    fn read_proposed(&self, property: PropertyId) -> Result<Value, HeapError> {
        self.tick(READ_WORK)?;
        let (source, writable) = self.source(property)?;
        let mut result = None;
        for input in self.inputs() {
            let (target, value) = input?;
            if !self.heap.is_property_ref(value) && self.source(target)?.0.same(source) {
                if result.is_some_and(|previous: Value| !self.heap.same_value(previous, value)) {
                    return Err(HeapError::PropertyConflict);
                }
                result = Some(value);
            }
        }
        let value = result.map_or_else(|| self.heap.host_property(source), Ok)?;
        if writable || source.same(property) {
            return Ok(value);
        }
        self.mapped_value(property, source, value)
    }

    // A single-entry cursor has no index branches. Charge the read itself
    // so commit still rechecks values read outside the proposal.
    fn read_index(
        &self,
        required: u64,
        lookup: impl FnOnce() -> Result<Value, HeapError>,
    ) -> Result<Value, HeapError> {
        self.heap
            .property_validation_admission(READ_WORK + required)?;
        let before = self.heap.property_index_work.get();
        let result = lookup();
        let used = self.heap.property_index_work.get() - before;
        self.heap.property_index_work.set(before);
        debug_assert!(used <= required);
        self.heap
            .charge_property_validation_work(READ_WORK + used)?;
        result
    }

    // Resolve a new connection against the entire proposal. Apply the innermost
    // mapping first so intermediate rounding and validation match later updates.
    fn mapped_value(
        &self,
        mut property: PropertyId,
        source: PropertyId,
        mut value: Value,
    ) -> Result<Value, HeapError> {
        let mut outer = None;
        let mut reservation = self.heap.usage.reserve(0)?;
        let mut inner = Vec::new();
        while !source.same(property) {
            self.tick(4)?;
            let (reference, _) = self.edge(property)?;
            let (next, permission) = self.heap.property_ref(reference)?;
            if !permission && self.heap.property_mapping(reference)?.is_some() {
                if outer.is_none() {
                    outer = Some(reference);
                } else {
                    if inner.len() == inner.capacity() {
                        let old = inner.capacity();
                        let new = (old * 2).max(4);
                        reservation.resize(((new + old) * size_of::<Value>()) as u64)?;
                        inner
                            .try_reserve_exact(new - old)
                            .map_err(|_| HeapError::AllocationFailure)?;
                        reservation.resize((inner.capacity() * size_of::<Value>()) as u64)?;
                    }
                    inner.push(reference);
                }
            }
            property = next;
        }
        for reference in inner.into_iter().rev().chain(outer) {
            value = self.heap.map_property_value(reference, value)?;
        }
        Ok(value)
    }
    pub fn host_property(&self, property: PropertyId) -> Result<Value, HeapError> {
        self.read(property)
    }
    /// Read a host field dictionary through the same complete proposal.
    pub fn dict_entry(&self, dict: Value, index: u32) -> Result<(Value, Value), HeapError> {
        let (key, value) = self.heap.dict_entry(dict, index)?;
        let Some(owner) = self
            .heap
            .object(self.heap.key(dict)?)?
            .extras(&self.heap.changes)
            .property_owner
        else {
            return Ok((key, value));
        };
        let host = Value::object(owner.data().as_ffi());
        let field = self.heap.model_field(host, index)?;
        Ok((key, self.read(PropertyId { host, field })?))
    }
}

#[derive(Clone, Copy)]
pub(in crate::heap) struct PreparedProperty {
    property: PropertyId,
    value: Value,
    rebound: bool,
}

impl Heap {
    /// Work observed for the latest synchronous bounded property operation.
    /// Read immediately after it returns; resumable state belongs to each plan.
    pub fn property_configuration_work(&self) -> u64 {
        self.property_work_used.get()
    }
    /// Start a host admission attempt, including argument and owner validation.
    pub fn begin_property_configuration_work(&self) {
        self.property_work_used.set(0);
    }
    fn batch_position(&self, property: PropertyId) -> Option<usize> {
        self.charge_property_index(1);
        self.property_batch_index
            .get(&property.index_key())
            .copied()
    }
    fn reserve_batch_index(&mut self) -> Result<(), HeapError> {
        if self.property_batch_index.len() < self.property_batch_index.capacity() {
            return Ok(());
        }
        let old = self.property_batch_index.allocation_size();
        // hashbrown 0.17 grows its power-of-two bucket array by doubling. Admit
        // both arrays during relocation; include control bytes and alignment.
        let buckets = (self.property_batch_index.capacity() + 1)
            .next_power_of_two()
            .saturating_mul(2)
            .max(4);
        let peak = buckets
            .saturating_mul(size_of::<((u64, u32), usize)>() + 1)
            .saturating_add(64);
        let reservation = self.usage.reserve(peak as u64)?;
        self.property_batch_index
            .try_reserve(1)
            .map_err(|_| HeapError::AllocationFailure)?;
        let allocated = self.property_batch_index.allocation_size();
        debug_assert!(allocated <= peak);
        drop(reservation);
        let additional = (allocated - old) as u64;
        self.usage.charge(additional);
        self.reserved += additional;
        self.charge_property_index(buckets as u64);
        Ok(())
    }
    fn batch_push(
        &mut self,
        property: PropertyId,
        value: Value,
        proposal: Proposal,
    ) -> Result<(), HeapError> {
        let previous = self.batch_position(property);
        if previous.is_some_and(|index| self.property_batch[index].rebound) {
            return Ok(());
        }
        let value = proposal.resolve(self, property, value)?;
        let rebound = proposal.rebound();
        if let Some(index) = previous {
            if !self.same_value(self.property_batch[index].value, value) {
                return Err(HeapError::PropertyConflict);
            }
            self.property_batch[index].rebound |= rebound;
            return Ok(());
        }
        self.reserve_batch_index()?;
        if self.property_batch.len() == self.property_batch.capacity() {
            let old = self.property_batch.capacity();
            let new = (old * 2).max(8);
            self.ensure_bytes(((new - old) * std::mem::size_of::<PreparedProperty>()) as u64)?;
            self.property_batch
                .try_reserve_exact(new - old)
                .map_err(|_| HeapError::AllocationFailure)?;
            let bytes = ((self.property_batch.capacity() - old)
                * std::mem::size_of::<PreparedProperty>()) as u64;
            self.usage.charge(bytes);
            self.reserved += bytes;
        }
        self.property_batch.push(PreparedProperty {
            property,
            value,
            rebound,
        });
        self.property_batch_index
            .insert(property.index_key(), self.property_batch.len() - 1);
        self.charge_property_index(1);
        Ok(())
    }
    fn clear_property_batch(&mut self) {
        self.property_batch_index.clear();
        self.property_batch.clear();
    }
    /// Jointly validate and publish a configuration through the shared property
    /// graph. Inputs stay borrowed; plans retain their charged capacity for reuse.
    pub fn write_host_properties(
        &mut self,
        writes: &dyn PropertyWrites,
        script: bool,
    ) -> Result<(), HeapError> {
        self.apply_host_properties(writes, script, false)
    }

    /// Jointly publish authoritative service values, including read-only fields.
    /// Connected constraints and all storage are prepared before any value changes.
    /// Binding inputs retain their ordinary write permissions. Preparation reuses
    /// the same charged scratch storage as `write_host_properties`.
    pub fn publish_host_properties(
        &mut self,
        writes: &dyn PropertyWrites,
    ) -> Result<(), HeapError> {
        self.apply_host_properties(writes, false, true)
    }

    fn apply_host_properties(
        &mut self,
        writes: &dyn PropertyWrites,
        script: bool,
        publication: bool,
    ) -> Result<(), HeapError> {
        self.property_work_used.set(0);
        self.clear_property_batch();
        self.property_bindings.clear();
        if let Err(error) = self.prepare_property_batch(writes, script, publication) {
            self.discard_binding_plan()?;
            self.clear_property_batch();
            return Err(error);
        }
        self.commit_prepared_batch(writes, script)
    }
    /// Attempt a small configuration using reusable charged scratch storage.
    /// Larger graphs and every derived dependency continue through a per-call
    /// PropertyBatch. A deferred attempt has published no values or edges.
    pub fn try_write_host_properties(
        &mut self,
        writes: &dyn PropertyWrites,
        script: bool,
        work_budget: u64,
    ) -> Result<PropertyBatchProgress, HeapError> {
        self.property_work_used.set(0);
        let traversal = self.property_traversal_work.get();
        if writes.len() > MAX_WRITES || work_budget < 2048 {
            return Ok(PropertyBatchProgress::Preparing {
                work: 0,
                required_work: PropertyBatch::INITIAL_WORK,
            });
        }
        self.clear_property_batch();
        self.property_bindings.clear();
        self.property_index_work.set(0);
        let work = Cell::new(0u64);
        let proposal = self.try_prepare_small_batch(writes, &work, work_budget);
        let used = work.get() + self.property_index_work.get();
        self.property_work_used.set(used);
        let ready = match proposal {
            Ok(ready) => ready,
            Err(HeapError::OperationLimit { .. }) => false,
            Err(error) => {
                self.clear_property_batch();
                return Err(error);
            }
        };
        if !ready
            || work_budget.saturating_sub(used) < self.batch_publication_work(writes, script)?
        {
            self.clear_property_batch();
            return Ok(PropertyBatchProgress::Preparing {
                work: used,
                required_work: PropertyBatch::INITIAL_WORK,
            });
        }
        if let Err(error) = self.prepare_batch_publication(writes, script, Disconnects::Prepared) {
            self.discard_binding_plan()?;
            self.clear_property_batch();
            self.property_work_used.set(
                self.property_work_used.get() + self.property_traversal_work.get() - traversal,
            );
            return Err(error);
        }
        self.commit_prepared_batch(writes, script)?;
        self.property_work_used
            .set(self.property_work_used.get() + self.property_traversal_work.get() - traversal);
        Ok(PropertyBatchProgress::Committed {
            work: self.property_work_used.get(),
        })
    }
    fn try_prepare_small_batch(
        &mut self,
        writes: &dyn PropertyWrites,
        work: &Cell<u64>,
        work_budget: u64,
    ) -> Result<bool, HeapError> {
        let limit = work_budget.saturating_sub(1024).min(2048);
        for index in 0..writes.len() {
            work.set(work.get() + 4);
            let (target, input) = writes.get(index).ok_or(HeapError::OutOfBounds)?;
            let view = PropertyRead::limited(self, writes, work, limit);
            let (source, writable) = view.source(target)?;
            if self.object(self.key(source.host)?)?.derived() {
                return Ok(false);
            }
            let rebound = self.is_property_ref(input);
            if rebound {
                if !self.property_access(target)? {
                    return Err(HeapError::ReadOnly);
                }
                let old = self.property_binding(target)?;
                if !old.same_bits(Value::NULL)
                    && self
                        .object(self.key(self.property_ref(old)?.0.host)?)?
                        .derived()
                {
                    return Ok(false);
                }
            } else if !writable {
                return Err(HeapError::ReadOnly);
            }
            let value = view.read(target)?;
            if self.object(self.key(source.host)?)?.model() && self.model_candidate(value)? {
                return Ok(false);
            }
            self.stage_batch_input(target, source, value, rebound)?;
        }
        self.propagate_batch(Some((work, limit)))?;
        for &prepared in &self.property_batch {
            if self.object(self.key(prepared.property.host)?)?.model()
                && self.model_candidate(prepared.value)?
            {
                return Ok(false);
            }
            let source_work = if self.property_requires_write(prepared.property)? {
                limit + MAX_PROPERTIES as u64 * (MAX_WRITES as u64 + 4)
            } else {
                0
            };
            let remaining = work_budget
                .saturating_sub(work.get() + self.property_index_work.get() + source_work);
            if remaining < SMALL_VALIDATION_GRANT {
                return Ok(false);
            }
            // Keep the fast path's admission threshold. Its fixed setup and
            // the validator's reads must fit in the same remaining slice.
            work.set(work.get() + VALIDATION_SETUP_WORK);
            let grant = SMALL_VALIDATION_GRANT.min(remaining - VALIDATION_SETUP_WORK);
            let (result, validation_work) = self.property_validation_budget(grant, || {
                self.validate_prepared_property(writes, prepared, Some(work))
            });
            work.set(work.get() + validation_work);
            result?;
        }
        Ok(true)
    }

    fn stage_batch_input(
        &mut self,
        target: PropertyId,
        source: PropertyId,
        value: Value,
        rebound: bool,
    ) -> Result<(), HeapError> {
        // Rebinding only seeds the target. A scalar also writes its final source.
        if !rebound {
            self.batch_push(source, value, Proposal::Input { rebound: false })?;
        }
        self.batch_push(target, value, Proposal::Input { rebound })
    }

    // Both synchronous paths walk the same growing queue in insertion order.
    // A bounded attempt defers before inspecting a pair it cannot afford.
    fn propagate_batch(&mut self, budget: Option<(&Cell<u64>, u64)>) -> Result<(), HeapError> {
        let mut cursor = 0;
        while cursor < self.property_batch.len() {
            let source = self.property_batch[cursor];
            cursor += 1;
            if let Some((work, _)) = budget {
                work.set(work.get() + 16);
            }
            let list = self.subscribers(source.property)?;
            if list.same_bits(Value::NULL) {
                continue;
            }
            // Staging candidates changes only the private batch and its index.
            for index in (0..self.sequence_len(list)?).step_by(2) {
                if let Some((work, limit)) = budget {
                    check_limit(work.get() + self.property_index_work.get() + 64, limit)?;
                    work.set(work.get() + 16);
                }
                if let Some((target, proposal)) =
                    self.visit_subscriber(list, index, SubscriberVisit::Peek)?
                {
                    self.batch_push(target, source.value, proposal)?;
                }
                if budget.is_some() {
                    check_limit(self.property_batch.len() as u64, MAX_PROPERTIES as u64)?;
                }
            }
        }
        Ok(())
    }

    fn batch_publication_work(
        &self,
        writes: &dyn PropertyWrites,
        script: bool,
    ) -> Result<u64, HeapError> {
        let mut publication = 32 + (writes.len() as u64) * 16;
        for prepared in &self.property_batch {
            let reactive = self
                .object(self.key(prepared.property.host)?)?
                .extras(&self.changes)
                .reactive_subscribers;
            publication += 32
                + self.property_storage_work(prepared.property, script)?
                + if reactive.same_bits(Value::NULL) {
                    0
                } else {
                    u64::from(self.sequence_len(reactive)? / 2) * 8
                };
        }
        for index in 0..writes.len() {
            let (target, input) = writes.get(index).ok_or(HeapError::OutOfBounds)?;
            if self.is_property_ref(input) {
                let direct = self.property_ref(input)?.0;
                publication += 128
                    + u64::from(self.property_storage_len(target.host)?) * 4
                    + u64::from(self.property_storage_len(direct.host)?) * 4;
                let old = self.property_binding(target)?;
                if !old.same_bits(Value::NULL) {
                    let list = self.subscribers(self.property_ref(old)?.0)?;
                    if !list.same_bits(Value::NULL) {
                        publication += u64::from(self.sequence_len(list)? / 2) * 8;
                    }
                }
            }
        }
        Ok(publication)
    }

    fn commit_prepared_batch(
        &mut self,
        writes: &dyn PropertyWrites,
        script: bool,
    ) -> Result<(), HeapError> {
        self.charge_property_work(16);
        self.commit_batch_bindings(writes)?;
        for index in 0..self.property_batch.len() {
            self.charge_property_work(16);
            let prepared = self.property_batch[index];
            self.commit_property_value(prepared.property, prepared.value, script)?;
        }
        self.clear_property_batch();
        self.property_bindings.clear();
        Ok(())
    }
    fn prepare_property_batch(
        &mut self,
        writes: &dyn PropertyWrites,
        script: bool,
        publication: bool,
    ) -> Result<(), HeapError> {
        for index in 0..writes.len() {
            let (target, value) = writes.get(index).ok_or(HeapError::OutOfBounds)?;
            let rebound = self.is_property_ref(value);
            self.property_fields(target.host)?;
            let (source, writable) = PropertyRead::proposed(self, writes).source(target)?;
            if rebound {
                if !self.property_access(target)? {
                    return Err(HeapError::ReadOnly);
                }
                self.check_derived_configuration_cycle(target, source, Some(writes))?;
            } else if !writable {
                if !publication {
                    return Err(HeapError::ReadOnly);
                }
                PropertyRead::proposed(self, writes).check_publication_path(target, source)?;
            }
            let value = PropertyRead::proposed(self, writes).read(target)?;
            self.stage_batch_input(target, source, value, rebound)?;
        }
        self.propagate_batch(None)?;
        self.validate_prepared_batch(writes)?;
        self.prepare_batch_publication(writes, script, Disconnects::Check)
    }
    fn validate_prepared_batch(&self, writes: &dyn PropertyWrites) -> Result<(), HeapError> {
        for &prepared in &self.property_batch {
            self.validate_prepared_property(writes, prepared, None)?;
        }
        Ok(())
    }
    fn validate_prepared_property(
        &self,
        writes: &dyn PropertyWrites,
        prepared: PreparedProperty,
        work: Option<&Cell<u64>>,
    ) -> Result<(), HeapError> {
        let property = prepared.property;
        let mut view = PropertyRead::prepared(self, writes);
        view.work = work.map(|work| (work, u64::MAX));
        let value = prepared.value;
        view.validate(property, value)?;
        if self.property_requires_write(property)? && !view.source(property)?.1 {
            return Err(HeapError::ReadOnly);
        }
        Ok(())
    }
    fn property_validation_admission(&self, amount: u64) -> Result<u64, HeapError> {
        let requested = self.property_validation_work.get().saturating_add(amount);
        check_limit(requested, self.property_validation_limit.get())
    }
    /// Charge content inspected by a variable-sized native property validator.
    /// Ordinary property assignment retains its existing unlimited synchronous
    /// validation. Bounded configuration prepares retry with a larger grant.
    pub fn charge_property_validation_work(&self, amount: u64) -> Result<(), HeapError> {
        let requested = self.property_validation_admission(amount)?;
        self.property_validation_work.set(requested);
        Ok(())
    }
    pub(super) fn property_validation_budget<T>(
        &self,
        limit: u64,
        validate: impl FnOnce() -> Result<T, HeapError>,
    ) -> (Result<T, HeapError>, u64) {
        self.property_validation_work.set(0);
        self.property_validation_limit.set(limit);
        let result = validate();
        let work = self.property_validation_work.get();
        self.property_validation_limit.set(u64::MAX);
        self.property_validation_work.set(0);
        (result, work)
    }
    pub(super) fn prepare_property_publication(
        &mut self,
        property: PropertyId,
        value: Value,
        script: bool,
    ) -> Result<(), HeapError> {
        self.prepare_property_storage(property, value, script)?;
        self.adopt_model_value(property.host, value)
    }
    pub(super) fn prepare_property_storage(
        &mut self,
        property: PropertyId,
        value: Value,
        script: bool,
    ) -> Result<(), HeapError> {
        self.barrier(value)?;
        if script
            && !self
                .property_versions(property.host)?
                .same_bits(Value::NULL)
        {
            self.track_host_writes(property.host)?;
        }
        Ok(())
    }
    pub(super) fn property_storage_work(
        &self,
        property: PropertyId,
        script: bool,
    ) -> Result<u64, HeapError> {
        let versions = self.property_versions(property.host)?;
        if !script || versions.same_bits(Value::NULL) {
            return Ok(0);
        }
        let fields = self.host_write_count(property.host)?;
        Ok(u64::from(fields.saturating_sub(self.sequence_len(versions)?)) * 4)
    }
    fn prepare_batch_publication(
        &mut self,
        writes: &dyn PropertyWrites,
        script: bool,
        disconnects: Disconnects,
    ) -> Result<(), HeapError> {
        for index in 0..self.property_batch.len() {
            self.charge_property_work(16);
            let prepared = self.property_batch[index];
            let property = prepared.property;
            let value = prepared.value;
            self.prepare_property_publication(property, value, script)?;
        }
        self.prepare_batch_bindings(writes, disconnects)
    }
}
