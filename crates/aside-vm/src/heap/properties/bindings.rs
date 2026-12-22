//! Both reusable and rooted batches reserve every replacement edge before
//! detaching the previous one. Only this plan owns the temporary weak pairs.
use super::*;

pub(super) enum Disconnects {
    Check,
    Prepared,
}

#[derive(Clone, Copy)]
pub(in crate::heap) struct PreparedBinding {
    target: PropertyId,
    source: PropertyId,
    input: usize,
    list: Value,
    weak: Value,
    position: u32,
}

impl Heap {
    fn reserve_binding_plan(&mut self) -> Result<(), HeapError> {
        if self.property_bindings.len() == self.property_bindings.capacity() {
            let old = self.property_bindings.capacity();
            let new = (old * 2).max(4);
            self.ensure_bytes(((new - old) * std::mem::size_of::<PreparedBinding>()) as u64)?;
            self.property_bindings
                .try_reserve_exact(new - old)
                .map_err(|_| HeapError::AllocationFailure)?;
            let bytes = ((self.property_bindings.capacity() - old)
                * std::mem::size_of::<PreparedBinding>()) as u64;
            self.usage.charge(bytes);
            self.reserved += bytes;
        }
        Ok(())
    }
    pub(super) fn discard_binding_plan(&mut self) -> Result<(), HeapError> {
        while let Some(prepared) = self.property_bindings.pop() {
            debug_assert!(
                self.sequence_get(prepared.list, prepared.position)?
                    .same_bits(prepared.weak)
            );
            self.remove_subscriber(prepared.list, prepared.position)?;
            self.property_traversal_work
                .set(self.property_traversal_work.get() + 16);
        }
        Ok(())
    }
    fn prepare_batch_binding(
        &mut self,
        target: PropertyId,
        reference: Value,
        input: usize,
    ) -> Result<(), HeapError> {
        let (source, _) = self.property_ref(reference)?;
        self.reserve_binding_plan()?;
        self.ensure_property_metadata(target)?;
        let list = self.ensure_subscriber_list(source)?;
        let weak = self.alloc_weakref(target.host)?;
        let position = self.sequence_len(list)?;
        self.packed_pair_push(list, weak, self.subscriber_field(target.field, reference)?)?;
        self.property_bindings.push(PreparedBinding {
            target,
            source,
            input,
            list,
            weak,
            position,
        });
        Ok(())
    }

    pub(super) fn prepare_batch_bindings(
        &mut self,
        writes: &dyn PropertyWrites,
        disconnects: Disconnects,
    ) -> Result<(), HeapError> {
        // Revision exhaustion and disconnect capacity must be checked before
        // the first subscription pair is appended.
        if matches!(disconnects, Disconnects::Check) {
            // Synchronous cycle checks are complete. Their traversal scratch
            // can now serve the disconnect preflight.
            self.property_work.clear();
        }
        let mut count = 0u64;
        for index in 0..writes.len() {
            self.charge_property_work(4);
            let (target, value) = writes.get(index).ok_or(HeapError::OutOfBounds)?;
            if self.is_property_ref(value) {
                let previous = self.property_binding(target)?;
                count += replacement_revisions(previous);
                if matches!(disconnects, Disconnects::Check) && !previous.same_bits(Value::NULL) {
                    self.prepare_derived_disconnect(self.property_ref(previous)?.0.host)?;
                }
            }
        }
        self.binding_revision_after(count)?;
        for index in 0..writes.len() {
            self.charge_property_work(4);
            let (target, value) = writes.get(index).ok_or(HeapError::OutOfBounds)?;
            if self.is_property_ref(value) {
                self.charge_property_work(32);
                self.prepare_batch_binding(target, value, index)?;
            }
        }
        Ok(())
    }

    pub(super) fn commit_batch_bindings(
        &mut self,
        writes: &dyn PropertyWrites,
    ) -> Result<(), HeapError> {
        for index in 0..self.property_bindings.len() {
            self.charge_property_work(32);
            let prepared = self.property_bindings[index];
            let reference = writes.get(prepared.input).ok_or(HeapError::OutOfBounds)?.1;
            self.detach_property(prepared.target, Disconnects::Prepared)?;
            self.binding_revision = self.binding_revision_after(1)?;
            let metadata = self.property_metadata(prepared.target)?;
            self.set_field(metadata, Slot::Binding as u32, reference)?;
            self.reconnect_derived(prepared.source.host)?;
        }
        Ok(())
    }
}
