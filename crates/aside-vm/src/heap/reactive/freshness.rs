//! Freshness only traverses the derived portion of a committed dependency graph.
use super::*;

impl Heap {
    /// Semantic reads in an observer refresh their actual bound source. Ordinary
    /// script segments retain the last published value until their boundary.
    pub(crate) fn reactive_read_source(
        &mut self,
        property: PropertyId,
    ) -> Result<(Option<Value>, u64), HeapError> {
        let Some(output) = self.reactive_derived_source(property)? else {
            return Ok((None, 0));
        };
        let mut work = 1;
        if self.capture_contains(output, &mut work)? {
            return Err(HeapError::BindingCycle);
        }
        let current = self.derived_is_current_work(output, None, &mut work)?;
        Ok(((!current).then_some(output), work))
    }

    // An untracked factory also owns an unfinished capture. Reading an active
    // output is a cycle, while testing an active ancestor invalidates freshness.
    fn capture_contains(&self, output: Value, work: &mut u64) -> Result<bool, HeapError> {
        let mut active = self.reactive_capture;
        while let Some(capture) = active {
            *work += 1;
            if capture.same_bits(output) {
                return Ok(true);
            }
            let parent = self.host_payload(capture, DerivedSlot::Parent as u32)?;
            active = (parent.tag() != crate::ValueTag::Null).then_some(parent);
        }
        Ok(false)
    }

    /// The shared read-only prefix performs no freshness walk or cache growth.
    /// Body borrows handle plain endpoints and leave derived sources to driver.
    pub(crate) fn reactive_derived_source(
        &self,
        property: PropertyId,
    ) -> Result<Option<Value>, HeapError> {
        if self.reactive_capture.is_none() {
            return Ok(None);
        }
        let object = self.object(self.key(property.host)?)?;
        if property.field >= object.observable_fields() {
            return Ok(None);
        }
        let output = self.property_source(property)?.0.host;
        Ok(self.is_derived(output)?.then_some(output))
    }

    // Both index construction and lookup follow the committed binding. Only
    // resolved hosts enter the freshness queue, including whole-object reads.
    fn dependency_host(&self, host: Value, selector: Value) -> Result<Value, HeapError> {
        let field = selector.as_int().unwrap() as u32;
        if field == u32::MAX {
            Ok(host)
        } else {
            Ok(self.property_source(PropertyId { host, field })?.0.host)
        }
    }

    fn push_derived_ancestor(
        &mut self,
        key: HeapKey,
        index: u32,
        work: &mut u64,
    ) -> Result<(), HeapError> {
        let inputs = &self.dependency_payload(key)?.ancestors;
        if inputs.len() == inputs.capacity() {
            *work += inputs.len() as u64;
            let capacity = (inputs.capacity() * 2).max(8);
            // Allocate separately so both old and new storage are admitted and
            // counted while they overlap. Failure keeps the incomplete cache invalid.
            self.ensure_bytes((capacity * std::mem::size_of::<u32>()) as u64)?;
            let mut inputs = Vec::new();
            inputs
                .try_reserve_exact(capacity)
                .map_err(|_| HeapError::AllocationFailure)?;
            let bytes = (inputs.capacity() * std::mem::size_of::<u32>()) as u64;
            self.charge(bytes, 0);
            let object = self.objects.get_mut(key).unwrap();
            let Payload::Dependencies(dependencies) = &mut object.payload else {
                unreachable!()
            };
            inputs.extend_from_slice(&dependencies.ancestors);
            drop(std::mem::replace(&mut dependencies.ancestors, inputs));
            let old = std::mem::replace(&mut dependencies.ancestor_reserved, bytes);
            object.charged += bytes - old;
            self.freed(old);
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
        work: &mut u64,
    ) -> Result<HeapKey, HeapError> {
        let key = self.key(dependencies)?;
        if self.dependency_payload(key)?.ancestor_revision == self.binding_revision {
            return Ok(key);
        }
        let Payload::Dependencies(payload) = &mut self.objects.get_mut(key).unwrap().payload else {
            unreachable!()
        };
        payload.ancestor_revision = 0;
        payload.ancestors.clear();
        let mut inputs = DependencyCursor::new(dependencies);
        while let Some((host, selector)) = inputs.next(self)? {
            *work += 1;
            let source = self.dependency_host(host, selector)?;
            if self.is_derived(source)? {
                self.push_derived_ancestor(key, inputs.offset - 2, work)?;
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
        self.derived_is_current_work(output, evaluating, &mut 0)
    }

    fn queue_freshness_input(&mut self, host: Value) -> Result<(), HeapError> {
        let property = PropertyId {
            host,
            field: u32::MAX,
        };
        let output = self.read_object(host)?;
        if !output.object.derived {
            return self.work_push(property);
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
        work: &mut u64,
    ) -> Result<bool, HeapError> {
        let revision = [
            self.mutation_revision(),
            self.binding_revision,
            self.evaluation,
        ];
        let root = self.read_object(output)?;
        let cached = if evaluating.is_none() && root.object.derived {
            let dependencies = root.host_payload(DerivedSlot::Dependencies as u32)?;
            if dependencies.same_bits(Value::NULL) {
                None
            } else {
                let key = self.key(dependencies)?;
                *work += 1;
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
        self.queue_freshness_input(output)?;
        let mut cursor = 0;
        while cursor < self.property_work.len() {
            *work += 1;
            let host = self.property_work[cursor].0.host;
            cursor += 1;
            let current = self.read_object(host)?;
            if !current.object.derived {
                continue;
            }
            if current.object.derived_dirty
                || evaluating.is_some_and(|value| value.same_bits(host))
                || (current.host_payload(DerivedSlot::Candidate as u32)?.tag()
                    != crate::ValueTag::Null
                    && current
                        .host_payload(DerivedSlot::Evaluation as u32)?
                        .as_int()
                        != Some(0))
                || self.capture_contains(host, work)?
            {
                return Ok(false);
            }
            let dependencies = current.host_payload(DerivedSlot::Dependencies as u32)?;
            if dependencies.tag() == crate::ValueTag::Null {
                continue;
            }
            let key = self.prepare_derived_ancestors(dependencies, work)?;
            let count = self.dependency_payload(key)?.ancestors.len();
            for index in 0..count {
                *work += 1;
                let offset = self.dependency_payload(key)?.ancestors[index];
                let inputs = self.read_object(dependencies)?;
                let next = self.dependency_host(
                    inputs.sequence_get(offset)?,
                    inputs.sequence_get(offset + 1)?,
                )?;
                *work += 1;
                self.queue_freshness_input(next)?;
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
