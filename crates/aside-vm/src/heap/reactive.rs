//! Read dependencies share heap ownership and weak reverse subscriptions.
use super::*;
mod queue;

mod freshness;
mod property_cycle;
#[cfg(test)]
mod subscription_tests;
pub(in crate::heap) use property_cycle::PropertyGraphProgress;

#[derive(Clone, Copy)]
#[repr(u32)]
pub(crate) enum DerivedSlot {
    Closure,
    Dependencies,
    // In-progress reads, or an empty reusable buffer.
    Candidate,
    Weak,
    Active,
    Function,
    Origin,
    CallPc,
    Arguments,
    State,
    // Temporary link while detaching a chain. No user code runs during this walk.
    DisconnectNext,
    Suspended,
}

// Dispatch reserves the output for this task. Evaluation zero owns no reads
// until the native chooses tracked evaluation or untracked construction.
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(crate) struct Capture {
    pub slot: usize,
    pub output: Value,
    pub evaluation: u64,
    invalidated: bool,
    disconnected: bool,
}

impl Heap {
    pub(super) fn current_capture(&self) -> Option<Capture> {
        self.captures
            .iter()
            .rev()
            .find(|c| c.slot == self.active_slot)
            .filter(|c| c.evaluation != 0)
            .copied()
    }

    fn capture_index(&self, output: Value) -> Result<Option<usize>, HeapError> {
        Ok(self
            .host_payload(output, DerivedSlot::Active as u32)?
            .as_int()
            .map(|n| n as usize))
    }

    fn capture_growth(&self) -> usize {
        if self.captures.len() == self.captures.capacity() {
            self.captures.len().max(4)
        } else {
            0
        }
    }

    pub(crate) fn capture_growth_bytes(&self) -> u64 {
        (self.capture_growth() * size_of::<Capture>()) as u64
    }

    pub(super) fn push_capture(&mut self, capture: Capture) -> Result<(), HeapError> {
        let extra = self.capture_growth();
        if extra != 0 {
            let bytes = (extra * size_of::<Capture>()) as u64;
            self.ensure_bytes(bytes)?;
            self.captures
                .try_reserve_exact(extra)
                .map_err(|_| HeapError::AllocationFailure)?;
            self.usage.charge(bytes);
            self.reserved += bytes;
        }
        self.captures.push(capture);
        Ok(())
    }
    pub fn alloc_derived(&mut self, closure: Value) -> Result<Value, HeapError> {
        let fields = self.alloc_dict()?;
        let name = self.alloc_string("value")?;
        self.dict_store(fields, 0, name, Value::NULL)?;
        let mut payload = [Value::NULL; DerivedSlot::Suspended as usize + 1];
        payload[DerivedSlot::Closure as usize] = closure;
        let output = self.alloc_host(fields, &payload, None)?;
        self.observe_host_properties(output, 0, 1)?;
        let key = self.key(output)?;
        self.objects.get_mut(key).unwrap().set_derived(true);
        let weak = self.alloc_weakref(output)?;
        self.set_host_payload(output, DerivedSlot::Weak as u32, weak)?;
        Ok(output)
    }

    pub fn derived_state(&self, output: Value) -> Result<Value, HeapError> {
        self.host_payload(output, DerivedSlot::State as u32)
    }
    pub fn set_derived_state(&mut self, output: Value, state: Value) -> Result<(), HeapError> {
        self.set_host_payload(output, DerivedSlot::State as u32, state)
    }

    pub fn derived_closure(&self, output: Value) -> Result<Value, HeapError> {
        self.host_payload(output, DerivedSlot::Closure as u32)
    }

    /// Begin a transactional dependency capture, reusing empty inline scratch.
    /// Committed inputs remain intact while this candidate is being evaluated.
    pub fn begin_derived(&mut self, output: Value) -> Result<(), HeapError> {
        let scratch = self.host_payload(output, DerivedSlot::Candidate as u32)?;
        let candidate = if scratch.same_bits(Value::NULL) {
            self.alloc_dependencies()?
        } else {
            scratch
        };
        self.begin_capture(output, candidate)
    }
    pub(super) fn alloc_dependencies(&mut self) -> Result<Value, HeapError> {
        self.ensure_object_slot()?;
        self.ensure_bytes(crate::dependencies::BASE_BYTES)?;
        Ok(self.allocate(
            ObjectKind::Dependencies,
            Payload::Dependencies(crate::dependencies::Dependencies::new()),
            None,
            crate::dependencies::BASE_BYTES,
        ))
    }

    fn dependency_payload(
        &self,
        key: ObjRef,
    ) -> Result<&crate::dependencies::Dependencies, HeapError> {
        let Payload::Dependencies(dependencies) = &self.object(key)?.payload else {
            return Err(HeapError::WrongKind);
        };
        Ok(dependencies)
    }

    /// Isolate component construction from the enclosing observer. Nested
    /// derivations still collect their own dependencies. The native frame owns
    /// `output` and must end it on return/fault/cancellation, just like derive.
    pub fn begin_untracked(&mut self, output: Value) -> Result<(), HeapError> {
        self.begin_capture(output, Value::NULL)
    }

    fn attach_capture(&mut self, output: Value, evaluation: u64) -> Result<(), HeapError> {
        self.root_insertion_barrier(output)?;
        self.push_capture(Capture {
            slot: self.active_slot,
            output,
            evaluation,
            invalidated: self.derived_is_queued(output)?,
            disconnected: false,
        })?;
        if let Err(e) = self.set_host_payload(
            output,
            DerivedSlot::Active as u32,
            Value::int((self.captures.len() - 1) as i64),
        ) {
            self.captures.pop();
            return Err(e);
        }
        Ok(())
    }

    fn begin_capture(&mut self, output: Value, candidate: Value) -> Result<(), HeapError> {
        let evaluation = self
            .evaluation
            .checked_add(1)
            .ok_or(HeapError::IdentityExhausted)?;
        if let Some(index) = self.capture_index(output)? {
            let active = self.captures[index];
            if active.slot != self.active_slot || active.evaluation != 0 {
                return Err(HeapError::BindingCycle);
            }
            if !active.disconnected {
                self.set_host_payload(output, DerivedSlot::Candidate as u32, candidate)?;
            }
            self.captures[index].evaluation = evaluation;
        } else {
            self.set_host_payload(output, DerivedSlot::Candidate as u32, candidate)?;
            self.attach_capture(output, evaluation)?;
        }
        self.evaluation = evaluation;
        Ok(())
    }

    pub(crate) fn retry_derived(&mut self, output: Value) -> Result<(), HeapError> {
        let index = self.capture_index(output)?.unwrap();
        self.captures[index].evaluation = 0;
        Ok(())
    }

    /// Abandon the current evaluation without replacing the committed reads.
    pub fn end_derived(&mut self, output: Value) -> Result<(), HeapError> {
        self.finish_capture(output, false)
    }

    fn finish_capture(&mut self, output: Value, committed: bool) -> Result<(), HeapError> {
        let Some(index) = self
            .captures
            .iter()
            .rposition(|c| c.slot == self.active_slot)
        else {
            return Ok(());
        };
        if !self.captures[index].output.same_bits(output) {
            return Ok(());
        }
        let active = self.captures.remove(index);
        self.set_host_payload(output, DerivedSlot::Active as u32, Value::NULL)?;
        for i in index..self.captures.len() {
            self.set_host_payload(
                self.captures[i].output,
                DerivedSlot::Active as u32,
                Value::int(i as i64),
            )?;
        }
        if !committed && !active.disconnected {
            let key = self.key(output)?;
            if active.invalidated {
                self.enqueue_derived(key);
            } else {
                self.unlink_derived(key);
            }
        }
        let candidate = self.host_payload(output, DerivedSlot::Candidate as u32)?;
        let reusable = if candidate.same_bits(Value::NULL) {
            false
        } else {
            let key = self.key(candidate)?;
            let Payload::Dependencies(capture) = &mut self.objects.get_mut(key).unwrap().payload
            else {
                unreachable!()
            };
            let edges = capture.values.len();
            let reusable = capture.recycle_small();
            if reusable {
                self.property_traversal_work
                    .set(self.property_traversal_work.get() + u64::from(edges));
            }
            reusable
        };
        if !reusable {
            self.set_host_payload(output, DerivedSlot::Candidate as u32, Value::NULL)?;
        }
        Ok(())
    }

    /// Objects created by this evaluation are private until it returns.
    pub fn derived_write_allowed(&self, target: Value) -> bool {
        self.current_capture().is_some_and(|capture| {
            self.key(target)
                .ok()
                .and_then(|key| self.objects.get(key))
                .is_some_and(|object| {
                    capture.evaluation == object.extras(&self.changes).evaluation
                        && !object.model()
                        && object.extras(&self.changes).observable_fields == 0
                })
        })
    }

    fn observation(
        &self,
        value: Value,
        field: Option<u32>,
    ) -> Result<Option<(Value, Value)>, HeapError> {
        let Some(Capture {
            output, evaluation, ..
        }) = self.current_capture()
        else {
            return Ok(None);
        };
        let dependencies = self.host_payload(output, DerivedSlot::Candidate as u32)?;
        if dependencies.same_bits(Value::NULL) {
            return Ok(None);
        }
        if value.tag() != crate::ValueTag::Object {
            return Ok(None);
        }
        let object = self.object(self.key(value)?)?;
        let (source, object) = if let Some(owner) = object.extras(&self.changes).property_owner {
            (Value::object(owner.data().as_ffi()), self.object(owner)?)
        } else if object.model() || object.extras(&self.changes).observable_fields != 0 {
            (value, object)
        } else {
            return Ok(None);
        };
        // Private construction reads do not subscribe a component to its own
        // newborn nodes. Read-only host services may be initialized lazily here;
        // their observable identity is shared and must still be tracked.
        if !object.derived()
            && (object.extras(&self.changes).observable_writable != 0
                || object.model() && !object.readonly_collection())
            && object.extras(&self.changes).evaluation == evaluation
        {
            return Ok(None);
        }
        if field.is_some_and(|index| index >= object.extras(&self.changes).observable_fields) {
            return Ok(None);
        }
        Ok(Some((dependencies, source)))
    }

    pub(crate) fn observation_growth(
        &self,
        value: Value,
        field: Option<u32>,
    ) -> Result<u64, HeapError> {
        let Some((inputs, source)) = self.observation(value, field)? else {
            return Ok(0);
        };
        let reads = self.dependency_payload(self.key(inputs)?)?;
        let extra = reads.values.growth(2) + reads.pair_index_bytes()?;
        Ok(if extra != 0 && reads.contains(source, field) {
            0
        } else {
            extra
        })
    }

    /// Record a semantic read in the current task's innermost observer.
    pub fn observe_read(&mut self, value: Value, field: Option<u32>) -> Result<(), HeapError> {
        if let Some((inputs, source)) = self.observation(value, field)? {
            self.capture_dependency(inputs, source, field)?;
        }
        Ok(())
    }
    pub(super) fn capture_dependency(
        &mut self,
        dependencies: Value,
        source: Value,
        field: Option<u32>,
    ) -> Result<bool, HeapError> {
        let selector = field.map_or(-1, i64::from);
        let key = self.key(dependencies)?;
        let capture = self.dependency_payload(key)?;
        if capture.contains(source, field) {
            return Ok(false);
        }
        let extra = capture.pair_index_bytes()?;
        let growth = capture.values.growth(2);
        self.ensure_bytes(extra + growth)?;
        self.barrier(source)?;
        self.grow_payload(key, growth)?;
        let object = self.objects.get_mut(key).unwrap();
        let Payload::Dependencies(capture) = &mut object.payload else {
            unreachable!()
        };
        capture.push_pair(source, Value::int(selector))?;
        self.charge(extra, 0);
        Ok(true)
    }

    pub fn observe_write(&self, value: Value, field: Option<u32>) -> Result<(), HeapError> {
        let Some(Capture { output, .. }) = self.current_capture() else {
            return Ok(());
        };
        let dependencies = self.host_payload(output, DerivedSlot::Candidate as u32)?;
        if dependencies.same_bits(Value::NULL) {
            return Ok(());
        }
        let object = self.object(self.key(value)?)?;
        let source = object
            .extras(&self.changes)
            .property_owner
            .map_or(value, |owner| Value::object(owner.data().as_ffi()));
        if object.extras(&self.changes).property_owner.is_none()
            && !object.model()
            && object.extras(&self.changes).observable_fields == 0
        {
            return Ok(());
        }
        let capture = self.dependency_payload(self.key(dependencies)?)?;
        if capture.overlaps(source, field) {
            return Err(HeapError::BindingCycle);
        }
        Ok(())
    }

    // Each source owns one weak edge to this observer, regardless of how
    // many of its fields were read. Only visit sources added or removed.
    fn changed_sources(
        &mut self,
        from: Value,
        excluding: Value,
        mut visit: impl FnMut(&mut Self, Value, Value) -> Result<(), HeapError>,
    ) -> Result<(), HeapError> {
        if from.same_bits(Value::NULL) {
            return Ok(());
        }
        let key = self.key(from)?;
        for offset in (0..self.dependency_payload(key)?.values.len()).step_by(2) {
            let inputs = self.dependency_payload(key)?;
            let source = inputs.edge(offset).host;
            if inputs.first(source) != Some(offset)
                || (!excluding.same_bits(Value::NULL)
                    && self
                        .dependency_payload(self.key(excluding)?)?
                        .first(source)
                        .is_some())
            {
                continue;
            }
            let list = self
                .object(self.key(source)?)?
                .extras(&self.changes)
                .reactive_subscribers;
            visit(self, source, list)?;
        }
        Ok(())
    }

    fn reserve_subscription(&mut self, source: Value, mut list: Value) -> Result<(), HeapError> {
        if list.same_bits(Value::NULL) {
            list = self.alloc_array(&[])?;
            self.barrier(list)?;
            self.metadata_mut(self.key(source)?)?.reactive_subscribers = list;
        }
        self.grow_payload(self.key(list)?, self.append_growth(list, 1)?)
    }

    fn unsubscribe_inputs(
        &mut self,
        old: Value,
        keep: Value,
        weak: Value,
    ) -> Result<(), HeapError> {
        self.changed_sources(old, keep, |heap, _, list| {
            if !list.same_bits(Value::NULL) {
                for index in 0..heap.sequence_len(list)? {
                    heap.property_traversal_work
                        .set(heap.property_traversal_work.get() + 8);
                    if heap.sequence_get(list, index)?.same_bits(weak) {
                        return heap.reactive_remove_at(list, index);
                    }
                }
            }
            Ok(())
        })
    }

    fn reactive_remove_at(&mut self, list: Value, index: u32) -> Result<(), HeapError> {
        let last = self.sequence_len(list)? - 1;
        if index != last {
            self.array_swap(list, index, last)?;
        }
        self.array_pop(list)?;
        Ok(())
    }

    fn derived_cycle_input(
        &self,
        output: PropertyId,
        mut source: PropertyId,
    ) -> Result<Option<PropertyId>, HeapError> {
        if source.host.same_bits(output.host)
            && (source.field == output.field || source.field == u32::MAX)
        {
            return Err(HeapError::BindingCycle);
        }
        if source.field != u32::MAX {
            source = self.property_source(source)?.0;
        }
        if source.host.same_bits(output.host)
            && (source.field == output.field || source.field == u32::MAX)
        {
            return Err(HeapError::BindingCycle);
        }
        Ok(self
            .object(self.key(source.host)?)?
            .derived()
            .then_some(source))
    }

    pub(super) fn check_derived_cycle(
        &mut self,
        output: PropertyId,
        source: PropertyId,
    ) -> Result<(), HeapError> {
        self.property_work.clear();
        if let Some(source) = self.derived_cycle_input(output, source)? {
            self.work_push(source)?;
        }
        let mut cursor = 0;
        while cursor < self.property_work.len() {
            let (current, _) = self.property_work[cursor];
            cursor += 1;
            let dependencies = self.host_payload(current.host, DerivedSlot::Dependencies as u32)?;
            if dependencies.same_bits(Value::NULL) {
                continue;
            }
            let key = self.key(dependencies)?;
            for offset in (0..self.dependency_payload(key)?.values.len()).step_by(2) {
                let next = self.dependency_payload(key)?.edge(offset);
                // Ordinary model endpoints can close a binding cycle, but have
                // no derived inputs. Do not add them to the visited work list.
                let Some(next) = self.derived_cycle_input(output, next)? else {
                    continue;
                };
                if !self
                    .property_work
                    .iter()
                    .any(|(p, _)| p.host.same_bits(next.host) && p.field == next.field)
                {
                    self.work_push(next)?;
                }
            }
        }
        Ok(())
    }

    /// Publish the result and the reads that produced it. Failed captures
    /// leave the previous subscriptions in place until the caller ends them.
    pub fn commit_derived(&mut self, output: Value, result: Value) -> Result<(), HeapError> {
        let Some(active) = self
            .current_capture()
            .filter(|c| c.output.same_bits(output))
        else {
            return Err(HeapError::WrongKind);
        };
        if active.disconnected {
            return self.finish_capture(output, false);
        }
        let candidate = self.host_payload(output, DerivedSlot::Candidate as u32)?;
        let old = self.host_payload(output, DerivedSlot::Dependencies as u32)?;
        let property = PropertyId {
            host: output,
            field: 0,
        };
        let key = self.key(candidate)?;
        let changed = if old.same_bits(Value::NULL) {
            true
        } else {
            let a = self.dependency_payload(self.key(old)?)?.values.as_slice();
            let b = self.dependency_payload(key)?.values.as_slice();
            self.property_traversal_work
                .set(self.property_traversal_work.get() + b.len() as u64 * 8);
            a.len() != b.len() || !a.iter().zip(b).all(|(x, y)| x.same_bits(*y))
        };
        if changed {
            for offset in (0..self.dependency_payload(key)?.values.len()).step_by(2) {
                let input = self.dependency_payload(key)?.edge(offset);
                self.check_derived_cycle(property, input)?;
            }
            self.changed_sources(candidate, old, Self::reserve_subscription)?;
        }
        if !self.same_value(self.host_property(property)?, result) {
            self.publish_host_property(property, result)?;
        }
        if changed {
            let weak = self.host_payload(output, DerivedSlot::Weak as u32)?;
            self.changed_sources(candidate, old, |heap, source, list| {
                heap.array_push(list, weak)?;
                heap.reconnect_derived(source)
            })?;
            self.unsubscribe_inputs(old, candidate, weak)?;
            self.set_host_payload(output, DerivedSlot::Dependencies as u32, candidate)?;
            self.set_host_payload(output, DerivedSlot::Candidate as u32, old)?;
        }
        self.finish_capture(output, true)
    }

    pub(crate) fn invalidate_reactive(
        &mut self,
        value: Value,
        field: Option<u32>,
    ) -> Result<(), HeapError> {
        let key = self.key(value)?;
        let source = self
            .object(key)?
            .extras(&self.changes)
            .property_owner
            .unwrap_or(key);
        let object = self.object(source)?;
        if !object.model() && object.extras(&self.changes).observable_fields == 0 {
            return Ok(());
        }
        // A nested refresh completes before its parent's pending read. Active
        // observers subscribe through reads already captured in this evaluation;
        // their previous committed edges describe the previous evaluation.
        let host = Value::object(source.data().as_ffi());
        self.property_traversal_work
            .set(self.property_traversal_work.get() + self.captures.len() as u64 * 8);
        for index in 0..self.captures.len() {
            let output = self.captures[index].output;
            let inputs = self.host_payload(output, DerivedSlot::Candidate as u32)?;
            if !inputs.same_bits(Value::NULL)
                && self
                    .dependency_payload(self.key(inputs)?)?
                    .overlaps(host, field)
            {
                self.enqueue_derived(self.key(output)?);
            }
        }
        let subscribers = self
            .object(source)?
            .extras(&self.changes)
            .reactive_subscribers;
        if subscribers.same_bits(Value::NULL) {
            return Ok(());
        }
        let mut i = 0;
        while i < self.sequence_len(subscribers)? {
            self.property_traversal_work
                .set(self.property_traversal_work.get() + 8);
            let weak = self.sequence_get(subscribers, i)?;
            let Some(output) = self.subscriber_target(weak)? else {
                self.reactive_remove_at(subscribers, i)?;
                continue;
            };
            i += 1;
            let inputs = self.host_payload(output, DerivedSlot::Dependencies as u32)?;
            if self
                .dependency_payload(self.key(inputs)?)?
                .overlaps(host, field)
            {
                // A cancelled refresh keeps the old reads. A successful one
                // only needs another pass for inputs consumed by this run.
                if let Some(index) = self.capture_index(output)? {
                    self.captures[index].invalidated = true;
                } else {
                    self.enqueue_derived(self.key(output)?);
                }
            }
        }
        Ok(())
    }

    pub fn disconnect_derived(&mut self, output: Value) -> Result<(), HeapError> {
        let dependencies = self.host_payload(output, DerivedSlot::Dependencies as u32)?;
        let weak = self.host_payload(output, DerivedSlot::Weak as u32)?;
        self.unsubscribe_inputs(dependencies, Value::NULL, weak)?;
        if let Some(index) = self.capture_index(output)? {
            // A late return or cancellation cannot undo a detach. Reconnection
            // independently queues a new evaluation, even if this one still runs.
            self.captures[index].disconnected = true;
            self.set_host_payload(output, DerivedSlot::Candidate as u32, Value::NULL)?;
        }
        self.set_host_payload(output, DerivedSlot::Dependencies as u32, Value::NULL)?;
        self.set_host_payload(output, DerivedSlot::Suspended as u32, Value::NULL)?;
        let key = self.key(output)?;
        self.unlink_derived(key);
        Ok(())
    }

    /// A retired host can no longer be read. Freeze computations that subscribed
    /// to it, including ones already queued by its last interaction update.
    pub(super) fn disconnect_reactive_source(&mut self, source: Value) -> Result<(), HeapError> {
        let key = self.key(source)?;
        let subscribers = self.object(key)?.extras(&self.changes).reactive_subscribers;
        if subscribers.same_bits(Value::NULL) {
            return Ok(());
        }
        // Disconnect the retiring source first. When each output subsequently
        // removes its input edges, it only needs to update the other sources.
        self.objects
            .get_mut(key)
            .unwrap()
            .extras_mut(&mut self.changes)
            .reactive_subscribers = Value::NULL;
        for index in 0..self.sequence_len(subscribers)? {
            let weak = self.sequence_get(subscribers, index)?;
            if let Some(output) = self.subscriber_target(weak)? {
                self.disconnect_derived(output)?;
            }
        }
        Ok(())
    }

    pub(super) fn reconnect_derived(&mut self, output: Value) -> Result<(), HeapError> {
        let key = self.key(output)?;
        if self.object(key)?.derived()
            && self
                .host_payload(output, DerivedSlot::Suspended as u32)?
                .as_bool()
                == Some(true)
        {
            self.set_host_payload(output, DerivedSlot::Suspended as u32, Value::NULL)?;
            self.enqueue_derived(key);
        }
        Ok(())
    }

    fn has_consumers(&self, source: PropertyId) -> Result<bool, HeapError> {
        let readers = self
            .object(self.key(source.host)?)?
            .extras(&self.changes)
            .reactive_subscribers;
        for (list, stride) in [(readers, 1), (self.subscribers(source)?, 2)] {
            if list.same_bits(Value::NULL) {
                continue;
            }
            for i in (0..self.sequence_len(list)?).step_by(stride) {
                self.property_traversal_work
                    .set(self.property_traversal_work.get() + 8);
                if self
                    .subscriber_target(self.sequence_get(list, i)?)?
                    .is_some()
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Detaching the last consumer releases computed inputs transitively. Keep
    /// shared computations live; reconnecting a retained reference refreshes it.
    pub(super) fn disconnect_unobserved_derived(&mut self, output: Value) -> Result<(), HeapError> {
        if !self.is_derived(output)?
            || self.has_consumers(PropertyId {
                host: output,
                field: 0,
            })?
        {
            return Ok(());
        }
        let mut pending = output;
        while !pending.same_bits(Value::NULL) {
            let output = pending;
            pending = self.host_payload(output, DerivedSlot::DisconnectNext as u32)?;
            if !pending.same_bits(Value::NULL) {
                self.set_host_payload(output, DerivedSlot::DisconnectNext as u32, Value::NULL)?;
            }
            self.property_traversal_work
                .set(self.property_traversal_work.get() + 16);
            let inputs = self.host_payload(output, DerivedSlot::Dependencies as u32)?;
            if inputs.same_bits(Value::NULL) {
                continue;
            }
            self.disconnect_derived(output)?;
            self.set_host_payload(output, DerivedSlot::Suspended as u32, Value::bool(true))?;
            // Only removing the last live edge schedules a predecessor. A diamond
            // therefore adds the shared input exactly once, without a work buffer.
            self.changed_sources(inputs, Value::NULL, |heap, source, _| {
                heap.property_traversal_work
                    .set(heap.property_traversal_work.get() + 4);
                if heap.is_derived(source)?
                    && !heap.has_consumers(PropertyId {
                        host: source,
                        field: 0,
                    })?
                {
                    heap.set_host_payload(source, DerivedSlot::DisconnectNext as u32, pending)?;
                    pending = source;
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    /// Script-visible service collections are observed but owned by their host.
    pub fn observe_readonly_collection(&mut self, value: Value) -> Result<(), HeapError> {
        let key = self.key(value)?;
        let object = self.objects.get_mut(key).unwrap();
        object.set_model(true);
        object.set_readonly_collection(true);
        self.changes.invalidate();
        Ok(())
    }

    pub fn collection_is_readonly(&self, value: Value) -> Result<bool, HeapError> {
        Ok(self.object(self.key(value)?)?.readonly_collection())
    }

    pub fn reactive_evaluating(&self) -> bool {
        self.current_capture().is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storing_in_a_host_field_dict_notifies_observers() {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let fields = heap.alloc_dict().unwrap();
        let key = heap.alloc_string("value").unwrap();
        heap.dict_store(fields, 0, key, Value::int(0)).unwrap();
        let host = heap.alloc_host(fields, &[], None).unwrap();
        heap.observe_host_properties(host, 0, 1).unwrap();
        let output = heap.alloc_derived(Value::NULL).unwrap();
        heap.begin_derived(output).unwrap();
        heap.observe_read(host, Some(0)).unwrap();
        heap.commit_derived(output, Value::int(0)).unwrap();

        heap.dict_store(fields, 0, key, Value::int(1)).unwrap();
        assert_eq!(
            heap.host_property(PropertyId { host, field: 0 })
                .unwrap()
                .as_int(),
            Some(1)
        );
        assert!(heap.next_derived().unwrap().unwrap().same_bits(output));
    }

    #[test]
    fn private_host_payload_keeps_gc_edges_without_invalidating_properties() {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let fields = heap.alloc_dict().unwrap();
        let name = heap.alloc_string("elapsed").unwrap();
        heap.dict_store(fields, 0, name, Value::float(0.)).unwrap();
        let host = heap.alloc_host(fields, &[Value::NULL], None).unwrap();
        heap.observe_host_properties(host, 0, 1).unwrap();
        heap.add_root(RootOwner(1), RootKind::Host, host).unwrap();
        let output = heap.alloc_derived(Value::NULL).unwrap();
        heap.add_root(RootOwner(1), RootKind::Host, output).unwrap();
        heap.begin_derived(output).unwrap();
        heap.observe_read(host, Some(0)).unwrap();
        heap.commit_derived(output, Value::float(0.)).unwrap();
        let child = heap.alloc_array(&[Value::int(42)]).unwrap();
        let key = heap.key(host).unwrap();
        heap.begin_collection().unwrap();
        while !heap.object(key).unwrap().marked(heap.gc.cycle) || heap.object(key).unwrap().queued()
        {
            heap.gc_step(crate::GcBudget {
                units: 1,
                ..heap.gc_budget()
            })
            .unwrap();
        }
        assert_eq!(heap.phase(), GcPhase::Mark);
        let version = heap.info(host).unwrap().content_version;
        heap.set_host_payload(host, 0, child).unwrap();
        assert!(heap.info(host).unwrap().content_version > version);
        assert!(!heap.derived_pending());
        assert!(heap.derived_is_current(output).unwrap());
        while heap.phase() != GcPhase::Idle {
            heap.gc_step(crate::GcBudget {
                units: 1,
                ..heap.gc_budget()
            })
            .unwrap();
        }
        assert_eq!(heap.sequence_get(child, 0).unwrap().as_int(), Some(42));
        heap.publish_host_property(PropertyId { host, field: 0 }, Value::float(1.))
            .unwrap();
        assert!(heap.next_derived().unwrap().unwrap().same_bits(output));
        heap.set_host_payload(host, 0, Value::NULL).unwrap();
        collect(&mut heap);
        assert!(heap.info(child).is_err());
    }

    #[test]
    fn derived_freshness_follows_only_its_inputs_without_consuming_dirty_work() {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let source = heap.alloc_array(&[]).unwrap();
        heap.observe_readonly_collection(source).unwrap();
        let upstream = heap.alloc_derived(Value::NULL).unwrap();
        heap.begin_derived(upstream).unwrap();
        heap.observe_read(source, None).unwrap();
        heap.commit_derived(upstream, Value::int(1)).unwrap();
        let output = heap.alloc_derived(Value::NULL).unwrap();
        heap.begin_derived(output).unwrap();
        heap.observe_read(upstream, Some(0)).unwrap();
        heap.commit_derived(output, Value::int(1)).unwrap();
        let unrelated = heap.alloc_derived(Value::NULL).unwrap();
        heap.begin_derived(unrelated).unwrap();
        heap.commit_derived(unrelated, Value::NULL).unwrap();
        assert!(heap.derived_is_current(output).unwrap());
        heap.invalidate_reactive(source, None).unwrap();
        assert!(!heap.derived_is_current(output).unwrap());
        assert!(heap.derived_is_current(unrelated).unwrap());
        assert!(heap.next_derived().unwrap().unwrap().same_bits(upstream));
        heap.claim_derived(upstream).unwrap();
        assert!(!heap.derived_is_current(output).unwrap());
        heap.begin_derived(upstream).unwrap();
        assert!(!heap.derived_is_current(output).unwrap());
        heap.observe_read(source, None).unwrap();
        heap.commit_derived(upstream, Value::int(1)).unwrap();
        assert!(heap.derived_is_current(output).unwrap());
        assert!(heap.next_derived().unwrap().is_none());
        heap.publish_host_property(
            PropertyId {
                host: upstream,
                field: 0,
            },
            Value::int(2),
        )
        .unwrap();
        assert!(!heap.derived_is_current(output).unwrap());
        assert!(heap.next_derived().unwrap().unwrap().same_bits(output));
        heap.begin_derived(output).unwrap();
        heap.observe_read(upstream, Some(0)).unwrap();
        heap.commit_derived(output, Value::int(2)).unwrap();
        assert!(heap.derived_is_current(output).unwrap());
        assert!(heap.next_derived().unwrap().is_none());
        heap.begin_untracked(output).unwrap();
        assert!(!heap.derived_is_current(output).unwrap());
        heap.end_derived(output).unwrap();
        assert!(heap.derived_is_current(output).unwrap());
    }

    fn model_fields(heap: &mut Heap, n: u32) -> Value {
        let source = heap.alloc_dict().unwrap();
        for field in 0..n {
            heap.dict_store(source, field, Value::int(field.into()), Value::int(0))
                .unwrap();
        }
        heap.observe_model_object(source).unwrap();
        source
    }
    fn capture_len(heap: &Heap, output: Value) -> u32 {
        let candidate = heap
            .host_payload(output, DerivedSlot::Candidate as u32)
            .unwrap();
        heap.sequence_len(candidate).unwrap()
    }

    #[test]
    fn dependency_index_preserves_nested_capture_and_field_conflicts() {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let source = model_fields(&mut heap, 3);
        let outer = heap.alloc_derived(Value::NULL).unwrap();
        let inner = heap.alloc_derived(Value::NULL).unwrap();
        heap.begin_derived(outer).unwrap();
        heap.observe_read(source, Some(0)).unwrap();
        heap.begin_derived(inner).unwrap();
        heap.observe_read(source, Some(1)).unwrap();
        heap.observe_read(source, Some(1)).unwrap();
        assert_eq!(capture_len(&heap, inner), 2);
        assert!(heap.observe_write(source, Some(0)).is_ok());
        assert_eq!(
            heap.observe_write(source, Some(1)),
            Err(HeapError::BindingCycle)
        );
        heap.commit_derived(inner, Value::int(1)).unwrap();
        heap.observe_read(source, Some(0)).unwrap();
        assert_eq!(capture_len(&heap, outer), 2);
        heap.observe_read(source, Some(1)).unwrap();
        assert_eq!(capture_len(&heap, outer), 4);
        assert!(heap.observe_write(source, Some(2)).is_ok());
        assert_eq!(
            heap.observe_write(source, None),
            Err(HeapError::BindingCycle)
        );
        heap.observe_read(source, None).unwrap();
        assert_eq!(
            heap.observe_write(source, Some(2)),
            Err(HeapError::BindingCycle)
        );
        heap.begin_untracked(inner).unwrap();
        heap.observe_read(source, Some(2)).unwrap();
        heap.end_derived(inner).unwrap();
        assert_eq!(capture_len(&heap, outer), 6);
        heap.commit_derived(outer, Value::int(2)).unwrap();
        heap.begin_derived(outer).unwrap();
        heap.observe_read(source, Some(2)).unwrap();
        heap.end_derived(outer).unwrap(); // A failed/abandoned candidate never replaces dependencies.
        let dependencies = heap
            .host_payload(outer, DerivedSlot::Dependencies as u32)
            .unwrap();
        assert_eq!(heap.sequence_len(dependencies).unwrap(), 6);
        assert_eq!(
            heap.host_property(PropertyId {
                host: outer,
                field: 0
            })
            .unwrap()
            .as_int(),
            Some(2)
        );
    }

    #[test]
    fn failed_dependency_admission_preserves_reads_and_gc_releases_the_index() {
        let mut heap = Heap::new(
            SessionEpoch(1),
            HeapLimits {
                max_bytes: 1_000_000,
                ..Default::default()
            },
        )
        .unwrap();
        let source = model_fields(&mut heap, 100);
        let output = heap.alloc_derived(Value::NULL).unwrap();
        let root = heap.add_root(RootOwner(1), RootKind::Host, output).unwrap();
        heap.begin_derived(output).unwrap();
        for field in 0..4 {
            heap.observe_read(source, Some(field)).unwrap();
        }
        let bytes = heap.stats().charged_bytes;
        let candidate = heap
            .host_payload(output, DerivedSlot::Candidate as u32)
            .unwrap();
        let reserved = heap
            .budget_usage()
            .reserve(
                heap.budget_usage().remaining_bytes()
                    - heap.append_growth(candidate, 2).unwrap()
                    - heap
                        .dependency_payload(heap.key(candidate).unwrap())
                        .unwrap()
                        .pair_index_bytes()
                        .unwrap()
                    + 1,
            )
            .unwrap();
        assert!(matches!(
            heap.observe_read(source, Some(4)),
            Err(HeapError::ResourceLimit { .. })
        ));
        assert_eq!(capture_len(&heap, output), 8);
        heap.observe_read(source, Some(0)).unwrap(); // Duplicate reads need no capacity.
        drop(reserved);
        assert_eq!(heap.stats().charged_bytes, bytes);
        for field in 4..100 {
            heap.observe_read(source, Some(field)).unwrap();
        }
        let candidate = heap
            .host_payload(output, DerivedSlot::Candidate as u32)
            .unwrap();
        assert_eq!(
            heap.array_push(candidate, Value::NULL),
            Err(HeapError::WrongKind)
        );
        assert_eq!(
            heap.set_field(candidate, 0, Value::NULL),
            Err(HeapError::WrongKind)
        );
        collect(&mut heap); // Only the candidate's strong values retain the source.
        assert!(heap.info(source).is_ok());
        heap.end_derived(output).unwrap();
        heap.release_root(root).unwrap();
        heap.begin_collection().unwrap();
        while heap.phase() != GcPhase::Idle {
            let progress = heap
                .gc_step(crate::GcBudget {
                    units: 1,
                    ..heap.gc_budget()
                })
                .unwrap();
            assert!(progress.units <= 1);
        }
        assert_eq!(heap.stats().payload_bytes, 0);
        assert_eq!(heap.stats().live_objects, 0);
        assert!(heap.info(source).is_err());
        let replacement = model_fields(&mut heap, 1);
        let output = heap.alloc_derived(Value::NULL).unwrap();
        heap.begin_derived(output).unwrap();
        heap.observe_read(replacement, Some(0)).unwrap();
        assert_eq!(capture_len(&heap, output), 2);
    }

    #[test]
    fn derived_cycle_check_still_rejects_normal_fields_and_bound_aliases() {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let source = model_fields(&mut heap, 2);
        let alias = model_fields(&mut heap, 1);
        let source_ref = heap
            .alloc_property_ref(
                PropertyId {
                    host: source,
                    field: 0,
                },
                true,
            )
            .unwrap();
        heap.bind_host_property(
            PropertyId {
                host: alias,
                field: 0,
            },
            source_ref,
        )
        .unwrap();
        let output = heap.alloc_derived(Value::NULL).unwrap();
        heap.begin_derived(output).unwrap();
        heap.observe_read(alias, Some(0)).unwrap();
        heap.commit_derived(output, Value::int(42)).unwrap();
        let reference = heap
            .alloc_property_ref(
                PropertyId {
                    host: output,
                    field: 0,
                },
                false,
            )
            .unwrap();
        assert_eq!(
            heap.bind_host_property(
                PropertyId {
                    host: alias,
                    field: 0
                },
                reference
            ),
            Err(HeapError::BindingCycle)
        );
        assert_eq!(
            heap.bind_host_property(
                PropertyId {
                    host: source,
                    field: 0
                },
                reference
            ),
            Err(HeapError::BindingCycle)
        );
        heap.bind_host_property(
            PropertyId {
                host: source,
                field: 1,
            },
            reference,
        )
        .unwrap();
        heap.begin_derived(output).unwrap();
        heap.observe_read(source, Some(1)).unwrap();
        assert_eq!(
            heap.commit_derived(output, Value::NULL),
            Err(HeapError::BindingCycle)
        );
        heap.end_derived(output).unwrap();
        assert_eq!(
            heap.host_property(PropertyId {
                host: output,
                field: 0
            })
            .unwrap()
            .as_int(),
            Some(42)
        );
    }

    #[test]
    fn dependency_snapshot_rebuilds_remapped_indexes_and_nested_captures() {
        use crate::heap::snapshot::test_support::roundtrip_heap;
        use crate::snapshot::SnapshotRegistry;
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let source = model_fields(&mut heap, 97);
        let idle = heap.alloc_derived(Value::NULL).unwrap();
        heap.add_root(RootOwner(1), RootKind::Host, idle).unwrap();
        for _ in 0..2 {
            heap.begin_derived(idle).unwrap();
            heap.observe_read(source, Some(1)).unwrap();
            heap.commit_derived(idle, Value::int(1)).unwrap();
        }
        let outer = heap.alloc_derived(Value::NULL).unwrap();
        let inner = heap.alloc_derived(Value::NULL).unwrap();
        heap.begin_derived(outer).unwrap();
        for field in 0..80 {
            heap.observe_read(source, Some(field)).unwrap();
        }
        heap.begin_derived(inner).unwrap();
        heap.observe_read(source, Some(1)).unwrap();
        let registry = SnapshotRegistry::default();
        let (mut restored, map) = roundtrip_heap(&heap, &registry);
        let source2 = map.value(source).unwrap();
        let idle = map.value(idle).unwrap();
        let scratch = restored
            .host_payload(idle, DerivedSlot::Candidate as u32)
            .unwrap();
        assert_eq!(restored.sequence_len(scratch).unwrap(), 0);
        assert_ne!(source.object_key().unwrap(), source2.object_key().unwrap());
        let outer = map.value(outer).unwrap();
        let inner = map.value(inner).unwrap();
        restored.observe_read(source2, Some(1)).unwrap();
        assert_eq!(capture_len(&restored, inner), 2);
        assert_eq!(
            restored.observe_write(source2, Some(1)),
            Err(HeapError::BindingCycle)
        );
        restored.commit_derived(inner, Value::int(1)).unwrap();
        for field in 0..80 {
            restored.observe_read(source2, Some(field)).unwrap();
        }
        assert_eq!(capture_len(&restored, outer), 160);
        restored.observe_read(source2, Some(80)).unwrap();
        assert_eq!(capture_len(&restored, outer), 162);
        restored.commit_derived(outer, Value::int(2)).unwrap();
        assert!(!restored.reactive_evaluating());
        restored.invalidate_reactive(source2, Some(0)).unwrap();
        assert!(restored.next_derived().unwrap().unwrap().same_bits(outer));
        assert!(restored.next_derived().unwrap().is_none());
        let before = restored.stats().live_objects;
        restored.begin_derived(idle).unwrap();
        restored.observe_read(source2, Some(1)).unwrap();
        restored.commit_derived(idle, Value::int(1)).unwrap();
        assert_eq!(restored.stats().live_objects, before);
    }

    fn collect(heap: &mut Heap) {
        heap.begin_collection().unwrap();
        while heap.phase() != GcPhase::Idle {
            heap.gc_step(crate::GcBudget {
                units: 1,
                ..heap.gc_budget()
            })
            .unwrap();
        }
    }

    #[test]
    fn derived_subscriptions_coalesce_without_allocation_and_remain_weak() {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let fields = heap.alloc_dict().unwrap();
        let key = heap.alloc_string("value").unwrap();
        heap.dict_store(fields, 0, key, Value::int(0)).unwrap();
        let source = heap.alloc_host(fields, &[], None).unwrap();
        heap.observe_host_properties(source, 1, 0).unwrap();
        let source_root = heap.add_root(RootOwner(1), RootKind::Host, source).unwrap();
        let output = heap.alloc_derived(Value::NULL).unwrap();
        let output_root = heap.add_root(RootOwner(1), RootKind::Host, output).unwrap();
        heap.begin_derived(output).unwrap();
        heap.observe_read(source, Some(0)).unwrap();
        heap.commit_derived(output, Value::int(0)).unwrap();
        let property = PropertyId {
            host: source,
            field: 0,
        };
        heap.write_host_property(property, Value::int(1), true)
            .unwrap();
        assert!(heap.next_derived().unwrap().unwrap().same_bits(output));
        let before = heap.stats();
        let started = std::time::Instant::now();
        for n in 2..=2001 {
            heap.write_host_property(property, Value::int(n), true)
                .unwrap();
        }
        eprintln!(
            "2000 observable writes coalesced into one derivation: {:?}; added heap chunks={}",
            started.elapsed(),
            heap.stats().chunk_allocations - before.chunk_allocations
        );
        assert_eq!(heap.stats().chunk_allocations, before.chunk_allocations);
        assert_eq!(heap.stats().charged_bytes, before.charged_bytes);
        // Pending invalidation is weak; only the result's forward edges keep inputs alive.
        heap.release_root(source_root).unwrap();
        collect(&mut heap);
        assert!(heap.info(source).is_ok());
        let source_root = heap.add_root(RootOwner(1), RootKind::Host, source).unwrap();
        heap.release_root(output_root).unwrap();
        collect(&mut heap);
        assert!(heap.info(output).is_err());
        assert!(heap.next_derived().unwrap().is_none());
        heap.write_host_property(property, Value::int(2002), true)
            .unwrap();
        heap.release_root(source_root).unwrap();
        collect(&mut heap);
        assert_eq!(heap.stats().live_objects, 0);
    }
}
