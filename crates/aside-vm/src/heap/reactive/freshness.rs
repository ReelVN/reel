//! Freshness only traverses the derived portion of a committed dependency graph.
use super::*;

impl Heap {
    /// Semantic reads in an observer refresh their actual bound source. Ordinary
    /// script segments retain the last published value until their boundary.
    pub(crate) fn reactive_read_source(
        &mut self,
        property: PropertyId,
        mut grant: impl FnMut(u64, u64) -> Result<(), HeapError>,
    ) -> Result<Option<Value>, HeapError> {
        if !self.reactive_evaluating()
            || property.field
                >= self
                    .object(self.key(property.host)?)?
                    .extras(&self.changes)
                    .observable_fields
        {
            return Ok(None);
        }
        let output = self.dependency_host(property, &mut grant)?;
        if !self.is_derived(output)? {
            return Ok(None);
        }
        grant(2, 0)?;
        if self.capture_index(output)?.is_some() {
            return Err(HeapError::BindingCycle);
        }
        let current = self.derived_is_current_work(output, None, &mut grant)?;
        Ok((!current).then_some(output))
    }

    // Both index construction and lookup follow the committed binding. Only
    // resolved hosts enter the freshness queue, including whole-object reads.
    fn dependency_host(
        &self,
        input: PropertyId,
        grant: &mut impl FnMut(u64, u64) -> Result<(), HeapError>,
    ) -> Result<Value, HeapError> {
        if input.field == u32::MAX {
            Ok(input.host)
        } else {
            Ok(self.resolve_property(input, || grant(1, 0))?.0.host)
        }
    }

    fn push_derived_ancestor(
        &mut self,
        key: ObjRef,
        index: u32,
        grant: &mut impl FnMut(u64, u64) -> Result<(), HeapError>,
    ) -> Result<(), HeapError> {
        let inputs = &self.dependency_payload(key)?.ancestors;
        if inputs.len() == inputs.capacity() {
            let extra = inputs.capacity().max(8);
            let bytes = (extra * size_of::<u32>()) as u64;
            grant(inputs.len() as u64, bytes)?;
            self.ensure_bytes(bytes)?;
            let Payload::Dependencies(d) = &mut self.objects.get_mut(key).unwrap().payload else {
                unreachable!()
            };
            d.ancestors
                .try_reserve_exact(extra)
                .map_err(|_| HeapError::AllocationFailure)?;
            self.charge(bytes, 0);
        }
        let Payload::Dependencies(dependencies) = &mut self.objects.get_mut(key).unwrap().payload
        else {
            unreachable!()
        };
        dependencies.ancestors.push(index);
        Ok(())
    }

    fn prepare_derived_ancestors(
        &mut self,
        dependencies: Value,
        grant: &mut impl FnMut(u64, u64) -> Result<(), HeapError>,
    ) -> Result<ObjRef, HeapError> {
        let key = self.key(dependencies)?;
        if self.dependency_payload(key)?.ancestor_revision == self.binding_revision {
            return Ok(key);
        }
        let Payload::Dependencies(payload) = &mut self.objects.get_mut(key).unwrap().payload else {
            unreachable!()
        };
        payload.ancestor_revision = 0;
        payload.ancestors.clear();
        for offset in (0..self.dependency_payload(key)?.values.len()).step_by(2) {
            grant(1, 0)?;
            let source = self.dependency_host(self.dependency_payload(key)?.edge(offset), grant)?;
            if self.is_derived(source)? {
                self.push_derived_ancestor(key, offset, grant)?;
            }
        }
        let Payload::Dependencies(payload) = &mut self.objects.get_mut(key).unwrap().payload else {
            unreachable!()
        };
        payload.ancestor_revision = self.binding_revision;
        Ok(key)
    }

    /// Check committed dependencies without running or dequeuing observers.
    /// `evaluating` covers a scheduler's claimed output before begin_derived.
    /// Ordinary endpoints use direct invalidation. Only derived ancestors need
    /// visiting; the private index rebuilds after binding changes or restoration.
    pub fn derived_is_current(
        &mut self,
        output: Value,
        evaluating: Option<Value>,
    ) -> Result<bool, HeapError> {
        self.derived_is_current_work(output, evaluating, &mut |_, _| Ok(()))
    }

    fn queue_freshness_input(
        &mut self,
        host: Value,
        grant: &mut impl FnMut(u64, u64) -> Result<(), HeapError>,
    ) -> Result<(), HeapError> {
        let property = PropertyId {
            host,
            field: u32::MAX,
        };
        let output = self.read_object(host)?;
        if !output.object.derived() {
            return Ok(());
        }
        let dependencies = output.host_payload(DerivedSlot::Dependencies as u32)?;
        let key = if dependencies.same_bits(Value::NULL) {
            None
        } else {
            Some(self.key(dependencies)?)
        };
        if let Some(key) = key
            && self.dependency_payload(key)?.freshness_visit == self.freshness_walk
        {
            return Ok(());
        }
        // Admission precedes marking, so a failed queue growth publishes no mark.
        // Each committed dependency payload belongs to exactly one derived output.
        let growth = self.property_work_growth();
        if growth != 0 {
            grant(0, growth)?;
        }
        self.work_push(property)?;
        if let Some(key) = key {
            let Payload::Dependencies(dependencies) =
                &mut self.objects.get_mut(key).unwrap().payload
            else {
                unreachable!()
            };
            dependencies.freshness_visit = self.freshness_walk;
        }
        Ok(())
    }

    fn derived_is_current_work(
        &mut self,
        output: Value,
        evaluating: Option<Value>,
        grant: &mut impl FnMut(u64, u64) -> Result<(), HeapError>,
    ) -> Result<bool, HeapError> {
        let revision = [
            self.mutation_revision(),
            self.binding_revision,
            self.evaluation,
        ];
        let root = self.read_object(output)?;
        let cached = if evaluating.is_none() && root.object.derived() {
            let dependencies = root.host_payload(DerivedSlot::Dependencies as u32)?;
            if dependencies.same_bits(Value::NULL) {
                None
            } else {
                let key = self.key(dependencies)?;
                grant(1, 0)?;
                if self.dependency_payload(key)?.freshness_revision == revision {
                    return Ok(true);
                }
                Some(key)
            }
        } else {
            None
        };
        self.freshness_walk = self
            .freshness_walk
            .checked_add(1)
            .ok_or(HeapError::IdentityExhausted)?;
        self.property_work.clear();
        self.queue_freshness_input(output, grant)?;
        let mut cursor = 0;
        while cursor < self.property_work.len() {
            grant(1, 0)?;
            let host = self.property_work[cursor].0.host;
            cursor += 1;
            let current = self.read_object(host)?;
            if !current.object.derived() {
                continue;
            }
            if current.object.derived_dirty()
                || evaluating.is_some_and(|value| value.same_bits(host))
                || self.capture_index(host)?.is_some()
            {
                return Ok(false);
            }
            let dependencies = current.host_payload(DerivedSlot::Dependencies as u32)?;
            if dependencies.tag() == crate::ValueTag::Null {
                continue;
            }
            let key = self.prepare_derived_ancestors(dependencies, grant)?;
            let count = self.dependency_payload(key)?.ancestors.len();
            for index in 0..count {
                grant(2, 0)?;
                let offset = self.dependency_payload(key)?.ancestors[index];
                let next =
                    self.dependency_host(self.dependency_payload(key)?.edge(offset), grant)?;
                self.queue_freshness_input(next, grant)?;
            }
        }
        if let Some(key) = cached {
            let Payload::Dependencies(dependencies) =
                &mut self.objects.get_mut(key).unwrap().payload
            else {
                unreachable!()
            };
            dependencies.freshness_revision = revision;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
