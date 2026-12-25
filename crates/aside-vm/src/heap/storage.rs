//! Prepare storage before publishing heap identities. Barriers and GC only use
//! the already reserved queues; growth preserves their order and scan cursors.
use super::*;

fn grow_queue(
    queue: &mut VecDeque<ObjRef>,
    capacity: usize,
    usage: &HeapBudgetUsage,
) -> Result<u64, HeapError> {
    let old = queue.capacity();
    if capacity <= old {
        return Ok(0);
    }
    usage.ensure(((capacity - old) * size_of::<ObjRef>()) as u64)?;
    queue
        .try_reserve_exact(capacity - queue.len())
        .map_err(|_| HeapError::AllocationFailure)?;
    let added = ((queue.capacity() - old) * size_of::<ObjRef>()) as u64;
    usage.charge(added);
    Ok(added)
}

fn grow_index<T: Copy + Default>(
    index: &mut Vec<T>,
    len: usize,
    usage: &HeapBudgetUsage,
) -> Result<u64, HeapError> {
    let old = index.capacity();
    if len <= index.len() {
        return Ok(0);
    }
    usage.ensure((len.saturating_sub(old) * size_of::<T>()) as u64)?;
    index
        .try_reserve_exact(len - index.len())
        .map_err(|_| HeapError::AllocationFailure)?;
    index.resize(len, T::default());
    let added = ((index.capacity() - old) * size_of::<T>()) as u64;
    usage.charge(added);
    Ok(added)
}

impl Heap {
    /// The caller resolved the live record, position and field contract.
    #[inline]
    pub(crate) fn store_field_slot(
        &mut self,
        key: ObjRef,
        position: u32,
        value: Value,
    ) -> Result<(), HeapError> {
        self.barrier(value)?;
        let object = self.begin_slot_write(key, false, Some(position))?;
        match &mut object.payload {
            Payload::Values(values, _) => values.set(position, value),
            Payload::Instance { fields, .. } => fields[position as usize] = value,
            _ => unreachable!(),
        }
        Ok(())
    }

    /// Admit only the extra backing storage needed by the pending append.
    /// Dictionary keys and values occupy two adjacent slots per entry.
    #[inline]
    pub(crate) fn append_growth(&self, target: Value, count: u32) -> Result<u64, HeapError> {
        match &self.object(self.key(target)?)?.payload {
            Payload::Values(values, _) => Ok(values.growth(count)),
            Payload::Bytes(bytes) => Ok(bytes.growth(count as usize)),
            Payload::Dict(dict) => Ok(dict.append_growth() + self.model_append_bytes(target)?),
            Payload::Dependencies(capture) => Ok(capture.values.growth(count)),
            _ => Err(HeapError::WrongKind),
        }
    }

    pub(crate) fn ensure_weak_slot(&mut self) -> Result<(), HeapError> {
        self.reserve_details()?;
        if self.weak_refs.len() == self.weak_refs.capacity() {
            let capacity = self.weak_refs.len().saturating_mul(2).max(4);
            self.reserved += grow_queue(&mut self.weak_refs, capacity, &self.usage)?;
        }
        Ok(())
    }
    /// Prepare slice admission using the same slot/queue growth as allocation.
    pub(crate) fn object_allocation_bytes(&self, additional: usize) -> u64 {
        let additional = additional.min(
            (self.limits.max_objects as usize)
                .saturating_sub(self.objects.occupied() + self.objects.retired()),
        );
        let mut bytes = self
            .objects
            .growth_capacity_for(additional)
            .map_or(0, Slots::<ObjRef, Object>::bytes_for);
        for queue in [&self.allocations, &self.gray, &self.release] {
            let mut capacity = queue.capacity();
            for index in 1..=additional {
                let needed = self.objects.occupied() + index;
                if capacity < needed {
                    capacity = (capacity * 2).max(needed);
                    bytes += (capacity * size_of::<ObjRef>()) as u64;
                }
            }
        }
        bytes
    }
    pub(crate) fn remove_object(&mut self, key: ObjRef) {
        self.unlink_derived(key);
        let object = self
            .objects
            .get(key)
            .expect("release record owns a dying slot");
        self.changes.record_retirement(key, object);
        object.release_details(&mut self.changes);
        self.objects
            .remove(key)
            .expect("release record owns a dying slot");
    }

    pub(crate) fn ensure_object_slot(&mut self) -> Result<(), HeapError> {
        if self.objects.full() {
            return Err(HeapError::ObjectCapacity);
        }
        if self.reactive_evaluating() {
            self.reserve_details()?;
        }
        let needed = self.objects.occupied() + 1;
        for queue in [&mut self.allocations, &mut self.gray, &mut self.release] {
            if queue.capacity() < needed {
                let capacity = (queue.capacity() * 2).max(needed);
                self.reserved += grow_queue(queue, capacity, &self.usage)?;
            }
        }
        self.reserved += self.objects.reserve_one(&self.usage)?;
        Ok(())
    }

    pub(super) fn ensure_root_slot(&mut self) -> Result<(), HeapError> {
        if self.roots.full() {
            return Err(HeapError::RootCapacity);
        }
        if let Some(capacity) = self.roots.growth_capacity() {
            self.reserved += grow_index(&mut self.root_index, capacity + 1, &self.usage)?;
            self.reserved += self.roots.reserve_one(&self.usage)?;
        }
        Ok(())
    }
}
