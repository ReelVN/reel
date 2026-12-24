//! Host validators read either current values or the batch's shared proposal.
use super::*;
const READ_WORK: u64 = 2;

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

/// A host's final proposed configuration. Cross-field validators use read,
/// host_property or dict_entry; other heap operations retain their usual view.
pub struct PropertyRead<'a> {
    heap: &'a Heap,
    cursor: Option<&'a Batch>,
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
    /// Read the host's current values outside a batch.
    pub fn current(heap: &'a Heap) -> Self {
        Self { heap, cursor: None }
    }
    pub(super) fn cursor(heap: &'a Heap, plan: &'a Batch) -> Self {
        Self {
            heap,
            cursor: Some(plan),
        }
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

    /// Read the candidate value for a field or fall back to its current value.
    pub fn read(&self, property: PropertyId) -> Result<Value, HeapError> {
        let Some(cursor) = self.cursor else {
            return self.heap.host_property(property);
        };
        self.heap.charge_property_validation_work(READ_WORK)?;
        cursor.read(self.heap, property)
    }

    /// Resolve a field against this complete proposal.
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
}
