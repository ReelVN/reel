//! Model field identities only need indirection after the first slot removal.
use super::*;

impl ObjectRead<'_> {
    pub(in crate::heap) fn model_position(self, heap: &Heap, field: u32) -> Result<u32, HeapError> {
        if !self.is_model() || self.kind() != ObjectKind::Dict {
            return Ok(field);
        }
        let fields = self.model_slot(heap, ModelSlot::Fields)?;
        if fields.same_bits(Value::NULL) {
            return Ok(field);
        }
        // New identities are appended in increasing order and never reused.
        // Searching only live fields avoids retaining an entry for every past ID.
        let fields = heap.read_object(fields)?;
        let mut begin = 0;
        let mut end = fields.len();
        while begin < end {
            let position = begin + (end - begin) / 2;
            let candidate = fields.sequence_get(position)?.as_int().unwrap() as u32;
            match candidate.cmp(&field) {
                std::cmp::Ordering::Less => begin = position + 1,
                std::cmp::Ordering::Equal => return Ok(position),
                std::cmp::Ordering::Greater => end = position,
            }
        }
        Err(HeapError::RetiredHost)
    }
}

impl Heap {
    /// Resolve a live dictionary position to its stable property field. Deleting
    /// earlier entries changes their successors' positions but not their fields.
    /// Keep a property reference across a full dictionary reset to detect retirement.
    pub fn model_field(&self, dict: Value, position: u32) -> Result<u32, HeapError> {
        let receiver = self.read_object(dict)?;
        if !receiver.is_model() || receiver.kind() != ObjectKind::Dict {
            return Ok(position);
        }
        let fields = receiver.model_slot(self, ModelSlot::Fields)?;
        if fields.same_bits(Value::NULL) {
            Ok(position)
        } else if position == receiver.len() {
            Ok(receiver.object.observable_fields())
        } else {
            Ok(self.sequence_get(fields, position)?.as_int().unwrap() as u32)
        }
    }

    /// Locate a stable field in its current model dictionary, rejecting removed
    /// fields. Ordinary host property indices require no translation.
    pub fn model_position(&self, property: PropertyId) -> Result<u32, HeapError> {
        self.read_object(property.host)?
            .model_position(self, property.field)
    }

    pub(crate) fn prepare_model_dict_remove(
        &mut self,
        dict: Value,
        prepared: Value,
    ) -> Result<u32, HeapError> {
        if !self.is_model_dict(dict)? {
            return Ok(0);
        }
        let metadata = self.model_metadata(prepared)?;
        let fields = self.alloc_array(&[])?;
        self.set_field(metadata, ModelSlot::Fields as u32, fields)?;
        Ok(self.dict_len(dict)? - 1)
    }

    pub(in crate::heap) fn finish_model_dict_remove(
        &mut self,
        dict: Value,
        prepared: Value,
        removed: u32,
    ) -> Result<(), HeapError> {
        // Binding and activity metadata may be added between copy slices without
        // changing dictionary contents. Transfer it after the removed field retires.
        let metadata = self.object(self.key(prepared)?)?.model_metadata();
        for slot in [ModelSlot::Properties, ModelSlot::Versions] {
            let array = self.model_slot(dict, slot)?;
            if !array.same_bits(Value::NULL) {
                self.remove_model_metadata_position(array, removed)?;
            }
            self.set_field(metadata, slot as u32, array)?;
        }
        Ok(())
    }

    pub(crate) fn model_dict_remove_work(
        &self,
        dict: Value,
        removed: u32,
    ) -> Result<u64, HeapError> {
        if !self.is_model_dict(dict)? {
            return Ok(0);
        }
        let mut work = 0;
        for slot in [ModelSlot::Properties, ModelSlot::Versions] {
            let array = self.model_slot(dict, slot)?;
            if !array.same_bits(Value::NULL) {
                let len = self.sequence_len(array)?;
                if removed < len {
                    work += u64::from(len - removed - 1) * 2 + 1;
                }
            }
        }
        Ok(work)
    }

    fn remove_model_metadata_position(
        &mut self,
        array: Value,
        removed: u32,
    ) -> Result<(), HeapError> {
        let len = self.sequence_len(array)?;
        if removed >= len {
            return Ok(());
        }
        // These arrays are private. Shade moved edges before shifting them behind
        // an incremental GC cursor; no allocation or creator callback can intervene.
        for position in removed + 1..len {
            self.barrier(self.sequence_get(array, position)?)?;
        }
        let key = self.key(array)?;
        let object = self.objects.get_mut(key).unwrap();
        let Payload::Values(values) = &mut object.payload else {
            unreachable!()
        };
        for position in removed..len - 1 {
            values.set(position, values.get(position + 1).unwrap());
        }
        let (_, freed) = values.pop().unwrap();
        object.charged -= freed;
        self.changes.advance_content_version(object);
        object.structure_version = object.structure_version.wrapping_add(1);
        self.freed(freed);
        Ok(())
    }

    pub(crate) fn model_dict_remove_step(
        &mut self,
        dict: Value,
        prepared: Value,
        removed: u32,
        index: u32,
    ) -> Result<(), HeapError> {
        if !self.is_model_dict(dict)? {
            return Ok(());
        }
        if index < self.dict_len(dict)? - 1 {
            let source = index + u32::from(index >= removed);
            let field = self.model_field(dict, source)?;
            self.array_push(
                self.model_slot(prepared, ModelSlot::Fields)?,
                Value::int(i64::from(field)),
            )?;
        }
        Ok(())
    }

    pub(crate) fn model_append_bytes(&self, dict: Value) -> Result<u64, HeapError> {
        if !self.is_model_dict(dict)? {
            return Ok(0);
        }
        let fields = self.model_slot(dict, ModelSlot::Fields)?;
        if fields.same_bits(Value::NULL) {
            return Ok(0);
        }
        let Payload::Values(values) = &self.object(self.key(fields)?)?.payload else {
            return Err(HeapError::WrongKind);
        };
        Ok(values.growth(1))
    }

    pub(in crate::heap) fn append_model_position(&mut self, dict: Value) -> Result<(), HeapError> {
        if !self.is_model_dict(dict)? {
            return Ok(());
        }
        let fields = self.model_slot(dict, ModelSlot::Fields)?;
        if fields.same_bits(Value::NULL) {
            return Ok(());
        }
        let field = self.object(self.key(dict)?)?.observable_fields();
        self.array_push(fields, Value::int(i64::from(field)))
    }

    pub(in crate::heap) fn rollback_model_position(
        &mut self,
        dict: Value,
    ) -> Result<(), HeapError> {
        let fields = self.model_slot(dict, ModelSlot::Fields)?;
        if !fields.same_bits(Value::NULL) {
            self.array_pop(fields)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model(heap: &mut Heap, values: &[i64]) -> Value {
        let dict = heap.alloc_dict().unwrap();
        for (index, &value) in values.iter().enumerate() {
            heap.dict_store(
                dict,
                index as u32,
                Value::int(index as i64),
                Value::int(value),
            )
            .unwrap();
        }
        heap.observe_model_object(dict).unwrap();
        dict
    }

    fn reference(heap: &mut Heap, dict: Value, position: u32) -> Value {
        heap.alloc_property_ref(
            PropertyId {
                host: dict,
                field: heap.model_field(dict, position).unwrap(),
            },
            true,
        )
        .unwrap()
    }

    fn prepare_remove(heap: &mut Heap, dict: Value, position: u32) -> Value {
        let before = heap.info(dict).unwrap();
        let prepared = heap.alloc_dict().unwrap();
        let fields = heap.prepare_model_dict_remove(dict, prepared).unwrap();
        for index in 0..(before.len - 1).max(fields) {
            if index < before.len - 1 {
                let source = index + u32::from(index >= position);
                let (key, value) = heap.dict_entry(dict, source).unwrap();
                heap.dict_store(prepared, index, key, value).unwrap();
            }
            heap.model_dict_remove_step(dict, prepared, position, index)
                .unwrap();
        }
        prepared
    }

    fn remove(heap: &mut Heap, dict: Value, position: u32) -> Value {
        let before = heap.info(dict).unwrap();
        let result = heap.dict_entry(dict, position).unwrap().1;
        let prepared = prepare_remove(heap, dict, position);
        heap.commit_dict_remove(dict, prepared, position).unwrap();
        let after = heap.info(dict).unwrap();
        assert_ne!(before.content_version, after.content_version);
        assert_ne!(before.structure_version, after.structure_version);
        result
    }

    #[test]
    fn model_dict_remove_preserves_bindings_versions_and_claims_added_between_slices() {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let dict = model(&mut heap, &[10, 20, 30]);
        let prepared = prepare_remove(&mut heap, dict, 0);
        let before = heap.info(dict).unwrap();
        let upstream = model(&mut heap, &[20]);
        let reference = reference(&mut heap, upstream, 0);
        let retained = PropertyId {
            host: dict,
            field: 1,
        };
        let removed = PropertyId {
            host: dict,
            field: 0,
        };
        heap.bind_host_property(retained, reference).unwrap();
        heap.track_host_writes(dict).unwrap();
        let claim = heap.alloc_array(&[Value::int(42)]).unwrap();
        heap.set_property_claim(retained, claim).unwrap();
        heap.set_property_claim(removed, claim).unwrap();
        assert_eq!(
            heap.info(dict).unwrap().content_version,
            before.content_version
        );
        heap.commit_dict_remove(dict, prepared, 0).unwrap();
        assert!(heap.property_claim(retained).unwrap().same_bits(claim));
        assert!(heap.property_claim(removed).unwrap().same_bits(Value::NULL));
        assert_eq!(heap.host_write_version(dict, 1).unwrap(), 0);
        heap.dict_store(upstream, 0, Value::int(0), Value::int(21))
            .unwrap();
        assert_eq!(heap.dict_entry(dict, 0).unwrap().1.as_int(), Some(21));
        assert_eq!(heap.host_write_version(dict, 1).unwrap(), 1);
    }

    fn collect(heap: &mut Heap) {
        heap.begin_collection().unwrap();
        while heap.phase() != GcPhase::Idle {
            heap.gc_step(crate::GcBudget {
                units: 1,
                ..Default::default()
            })
            .unwrap();
        }
    }

    #[test]
    fn model_dict_metadata_stays_bounded_when_fields_are_replaced() {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let dict = model(&mut heap, &[0; 64]);
        heap.add_root(RootOwner(0), RootKind::Host, dict).unwrap();
        heap.track_host_writes(dict).unwrap();
        let mut early = None;
        for iteration in 0..2048 {
            remove(&mut heap, dict, 0);
            let next = 64 + iteration;
            heap.dict_store(dict, 63, Value::int(next), Value::int(next))
                .unwrap();
            let property = PropertyId {
                host: dict,
                field: heap.model_field(dict, 63).unwrap(),
            };
            heap.set_property_claim(property, Value::int(next)).unwrap();
            heap.record_host_write(dict, property.field).unwrap();
            if iteration % 64 == 63 {
                collect(&mut heap);
                if early.is_none() {
                    early = Some(heap.stats());
                }
            }
        }
        let early = early.unwrap();
        let after = heap.stats();
        eprintln!("model churn: early={early:?}; after={after:?}");
        assert_eq!(after.live_objects, early.live_objects);
        assert_eq!(after.payload_bytes, early.payload_bytes);
        assert_eq!(heap.dict_len(dict).unwrap(), 64);
        assert_eq!(heap.model_field(dict, 63).unwrap(), 2111);
        assert_eq!(heap.host_write_version(dict, 2111).unwrap(), 1);
    }

    #[test]
    fn model_dict_remove_preserves_metadata_moved_behind_the_gc_cursor() {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let dict = model(&mut heap, &[10, 20, 30]);
        heap.add_root(RootOwner(0), RootKind::Host, dict).unwrap();
        let retained = PropertyId {
            host: dict,
            field: 2,
        };
        let claim = heap.alloc_array(&[Value::int(42)]).unwrap();
        heap.set_property_claim(retained, claim).unwrap();
        let metadata = heap.property_metadata_array(dict).unwrap();
        let entry = heap.sequence_get(metadata, 2).unwrap();
        let key = heap.key(metadata).unwrap();
        heap.begin_collection().unwrap();
        while heap.object(key).unwrap().scan < 2 {
            assert_eq!(heap.phase(), GcPhase::Mark);
            heap.gc_step(crate::GcBudget {
                units: 1,
                ..Default::default()
            })
            .unwrap();
        }
        assert_ne!(
            heap.object(heap.key(entry).unwrap()).unwrap().mark,
            heap.gc.cycle
        );
        remove(&mut heap, dict, 0);
        while heap.phase() != GcPhase::Idle {
            heap.gc_step(crate::GcBudget {
                units: 1,
                ..Default::default()
            })
            .unwrap();
        }
        assert!(heap.property_claim(retained).unwrap().same_bits(claim));
        assert_eq!(heap.sequence_get(claim, 0).unwrap().as_int(), Some(42));
        assert_eq!(heap.model_field(dict, 1).unwrap(), 2);
    }

    #[test]
    fn model_dict_remove_retains_binding_sources_targets_and_retires_only_deleted_field() {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let dict = model(&mut heap, &[10, 20, 30]);
        let downstream = model(&mut heap, &[0, 0, 0]);
        let upstream = model(&mut heap, &[40]);
        let refs: Vec<_> = (0..3)
            .map(|index| reference(&mut heap, dict, index))
            .collect();
        for (field, &reference) in refs.iter().enumerate() {
            heap.bind_host_property(
                PropertyId {
                    host: downstream,
                    field: field as u32,
                },
                reference,
            )
            .unwrap();
        }
        let upstream_ref = reference(&mut heap, upstream, 0);
        heap.bind_host_property(
            PropertyId {
                host: dict,
                field: 2,
            },
            upstream_ref,
        )
        .unwrap();
        let held = heap
            .alloc_array(&[dict, downstream, upstream, refs[0], refs[1], refs[2]])
            .unwrap();
        let root = heap.add_root(RootOwner(0), RootKind::Host, held).unwrap();
        assert!(
            heap.model_slot(dict, ModelSlot::Fields)
                .unwrap()
                .same_bits(Value::NULL)
        );
        let deleted = PropertyId {
            host: dict,
            field: 1,
        };
        let claim = heap.alloc_array(&[Value::int(42)]).unwrap();
        heap.set_property_claim(deleted, claim).unwrap();
        assert_eq!(remove(&mut heap, dict, 1).as_int(), Some(20));
        assert!(heap.property_claim(deleted).unwrap().same_bits(Value::NULL));
        assert_eq!(
            heap.property_ref(refs[1]).unwrap_err(),
            HeapError::RetiredHost
        );
        assert_eq!(heap.property_ref(refs[2]).unwrap().0.field, 2);
        assert_eq!(heap.model_field(dict, 1).unwrap(), 2);
        collect(&mut heap);
        assert!(
            heap.info(claim).is_err(),
            "the deleted field releases its claim"
        );
        heap.dict_store(upstream, 0, Value::int(0), Value::int(41))
            .unwrap();
        assert_eq!(heap.dict_entry(dict, 1).unwrap().1.as_int(), Some(41));
        assert_eq!(heap.dict_entry(downstream, 2).unwrap().1.as_int(), Some(41));
        assert_eq!(heap.dict_entry(downstream, 1).unwrap().1.as_int(), Some(20));
        heap.dict_store(dict, 2, Value::int(1), Value::int(99))
            .unwrap();
        assert_eq!(heap.model_field(dict, 2).unwrap(), 3);
        assert_eq!(
            heap.property_ref(refs[1]).unwrap_err(),
            HeapError::RetiredHost
        );
        heap.dict_store(dict, 0, Value::int(0), Value::int(11))
            .unwrap();
        assert_eq!(heap.dict_entry(downstream, 0).unwrap().1.as_int(), Some(11));
        remove(&mut heap, dict, 1);
        heap.dict_store(upstream, 0, Value::int(0), Value::int(42))
            .unwrap();
        assert_eq!(heap.dict_entry(downstream, 2).unwrap().1.as_int(), Some(41));
        assert_eq!(heap.dict_entry(dict, 1).unwrap().1.as_int(), Some(99));
        heap.clear_collection(dict).unwrap();
        heap.dict_store(dict, 0, Value::int(0), Value::int(100))
            .unwrap();
        assert_eq!(
            heap.property_ref(refs[0]).unwrap_err(),
            HeapError::RetiredHost
        );
        heap.release_root(root).unwrap();
        collect(&mut heap);
        assert_eq!(
            heap.stats().live_objects,
            0,
            "removed fields and reverse links do not retain the old graph"
        );
    }

    #[test]
    fn model_dict_remove_mapping_and_connections_survive_snapshot_rebinding() {
        use crate::heap::snapshot::test_support::{frame_slots, roundtrip_heap};
        use crate::snapshot::SnapshotRegistry;
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let slots = frame_slots(&mut heap);
        let dict = model(&mut heap, &[10, 20, 30]);
        let reference = reference(&mut heap, dict, 2);
        let consumer = model(&mut heap, &[0]);
        heap.bind_host_property(
            PropertyId {
                host: consumer,
                field: 0,
            },
            reference,
        )
        .unwrap();
        remove(&mut heap, dict, 1);
        let held = heap.alloc_array(&[dict, consumer, reference]).unwrap();
        heap.add_root(RootOwner(0), RootKind::Host, held).unwrap();
        collect(&mut heap);
        let registry = SnapshotRegistry::default();
        let (mut restored, _restored_slots, map) = roundtrip_heap(&heap, &slots, &registry);
        let dict = map.value(dict).unwrap();
        let consumer = map.value(consumer).unwrap();
        let reference = map.value(reference).unwrap();
        assert_eq!(restored.property_ref(reference).unwrap().0.field, 2);
        restored
            .dict_store(dict, 1, Value::int(2), Value::int(42))
            .unwrap();
        assert_eq!(
            restored.dict_entry(consumer, 0).unwrap().1.as_int(),
            Some(42)
        );
        restored
            .dict_store(dict, 2, Value::int(1), Value::int(99))
            .unwrap();
        assert_eq!(restored.model_field(dict, 2).unwrap(), 3);
    }
}
