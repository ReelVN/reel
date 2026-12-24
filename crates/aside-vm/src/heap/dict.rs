use super::*;
pub(crate) mod index;

/// Borrowed access to a dictionary's ordered entries, without allocation or copying.
/// The shared heap borrow keeps storage stable. Entries retain the same proposed
/// host-property values as [`Heap::dict_entry`].
pub struct DictRead<'a> {
    heap: &'a Heap,
    dict: Value,
    data: &'a Dict,
    content_version: u64,
}

impl DictRead<'_> {
    #[inline]
    fn key(&self, position: u32) -> Result<Value, HeapError> {
        let index = position.checked_mul(2).ok_or(HeapError::OutOfBounds)?;
        self.data.values.get(index).ok_or(HeapError::OutOfBounds)
    }
    pub(crate) fn named_field(&self, name: &str) -> Result<Option<(u32, Value)>, HeapError> {
        self.heap
            .dict_fast_find_str(self.data, name)
            .map(|field| Ok((field, self.value(field)?)))
            .transpose()
    }

    /// Number of key/value pairs in the dictionary.
    pub fn len(&self) -> u32 {
        self.data.len()
    }

    /// Whether the dictionary has no entries.
    pub fn is_empty(&self) -> bool {
        self.data.values.len == 0
    }

    /// Read an entry in insertion order, or return [`HeapError::OutOfBounds`].
    #[inline]
    pub fn entry(&self, position: u32) -> Result<(Value, Value), HeapError> {
        Ok((self.key(position)?, self.value(position)?))
    }

    /// Read only the value at an insertion-order position, retaining proposals
    /// and the same bounds checks as [`Self::entry`].
    #[inline]
    pub fn value(&self, position: u32) -> Result<Value, HeapError> {
        let index = position.checked_mul(2).ok_or(HeapError::OutOfBounds)?;
        let stored = self
            .data
            .values
            .get(index + 1)
            .ok_or(HeapError::OutOfBounds)?;
        Ok(self
            .heap
            .proposed_property(self.dict, position)
            .unwrap_or(stored))
    }
}

impl Heap {
    /// Clear a host-owned collection while retaining its identity and metadata.
    /// The detached payload is reclaimed by incremental GC. Like `array_push`,
    /// this trusted host operation may update a script-readonly collection.
    pub fn clear_collection(&mut self, target: Value) -> Result<(), HeapError> {
        let info = self.info(target)?;
        if !matches!(info.kind, ObjectKind::Array | ObjectKind::Dict) {
            return Err(HeapError::WrongKind);
        }
        if info.len == 0 {
            return Ok(());
        }
        let prepared = if info.kind == ObjectKind::Dict {
            self.alloc_dict()?
        } else {
            self.alloc_array_like(target)?
        };
        self.commit_collection(target, prepared)?;
        self.request_collection();
        Ok(())
    }

    /// Trusted-host commit of a private collection work buffer. Both objects
    /// must be rooted and have the same collection kind. Callers must not expose
    /// `prepared` to scripts; preparation crossing a mutable boundary requires
    /// checking the source content version. Kind validation precedes the swap.
    /// Target identity/metadata are retained and observers are invalidated once,
    /// without copying/freeing old edges. The old payload remains in `prepared`
    /// for incremental reclamation;
    /// callers release that root and may request collection after large trims.
    pub fn commit_collection(&mut self, target: Value, prepared: Value) -> Result<(), HeapError> {
        self.commit_collection_change(target, prepared, None)
    }

    pub(crate) fn commit_dict_remove(
        &mut self,
        target: Value,
        prepared: Value,
        position: u32,
    ) -> Result<(), HeapError> {
        self.commit_collection_change(target, prepared, Some(position))
    }

    fn commit_collection_change(
        &mut self,
        target: Value,
        prepared: Value,
        removed: Option<u32>,
    ) -> Result<(), HeapError> {
        let target_value = target;
        let prepared_value = prepared;
        let target = self.key(target)?;
        let prepared = self.key(prepared)?;
        let kind = self.object(target)?.kind;
        if !matches!(kind, ObjectKind::Array | ObjectKind::Dict)
            || self.object(prepared)?.kind != kind
        {
            return Err(HeapError::WrongKind);
        }
        if target == prepared {
            return Ok(());
        }
        if kind == ObjectKind::Array
            && self.array_item(target_value)? != self.array_item(prepared_value)?
        {
            return Err(HeapError::TypeMismatch);
        }
        // Removal only retains already adopted values; the prepared dictionary's
        // metadata contains its new position map and must remain private.
        if removed.is_none() {
            self.adopt_model_contents(target_value, prepared_value)?;
        }
        if self.is_model_dict(target_value)? {
            if let Some(position) = removed {
                self.disconnect_property(PropertyId {
                    host: target_value,
                    field: self.model_field(target_value, position)?,
                })?;
                self.finish_model_dict_remove(target_value, prepared_value, position)?;
                let old = self.object(target)?.model_metadata();
                let new = self.object(prepared)?.model_metadata();
                self.barrier(old)?;
                self.barrier(new)?;
                self.objects
                    .get_mut(target)
                    .unwrap()
                    .extras_mut()
                    .model_metadata = new;
                self.objects
                    .get_mut(prepared)
                    .unwrap()
                    .extras_mut()
                    .model_metadata = old;
            } else {
                self.disconnect_host_properties(target_value)?;
                self.reset_model_properties(target_value)?;
            }
            // A tracked property may disappear without a write to its value.
            self.host_retirement_revision = self.host_retirement_revision.wrapping_add(1);
        }
        let empty = || Payload::Values(crate::payload::Values::default());
        let a = self.objects.get_mut(target).unwrap();
        let payload = std::mem::replace(&mut a.payload, empty());
        let charge = a.charged;
        let b = self.objects.get_mut(prepared).unwrap();
        let payload = std::mem::replace(&mut b.payload, payload);
        let charge = std::mem::replace(&mut b.charged, charge);
        let a = self.objects.get_mut(target).unwrap();
        a.payload = payload;
        a.charged = charge;
        for key in [target, prepared] {
            let object = self.objects.get_mut(key).unwrap();
            self.changes.record_content_write(key, object);
            object.structure_version = object.structure_version.wrapping_add(1);
            if self.gc.phase == crate::GcPhase::Mark {
                object.scan = 0;
                object.metadata_scanned = false;
                object.reactive_scanned = false;
                object.mark = self.gc.cycle;
                if !object.queued {
                    object.queued = true;
                    self.gray.push_back(key);
                }
            }
        }
        self.invalidate_reactive(target_value, None)?;
        Ok(())
    }
    /// Return the number of entries in a dictionary.
    pub fn dict_len(&self, dict: Value) -> Result<u32, HeapError> {
        Ok(self.dict_read(dict)?.len())
    }
    /// Allocate an empty, insertion-ordered dictionary.
    pub fn alloc_dict(&mut self) -> Result<Value, HeapError> {
        self.ensure_object_slot()?;
        let bytes = size_of::<Dict>() as u64;
        self.ensure_bytes(bytes)?;
        Ok(self.allocate(ObjectKind::Dict, Payload::Dict(Box::default()), None, bytes))
    }

    /// Allocate a private dictionary from entries already resolved by the host.
    /// Keys must be valid and unique under Aside key equality. Positions and
    /// initial versions match appending each pair in order with `dict_store`.
    pub fn alloc_ordered_dict(&mut self, entries: &[(Value, Value)]) -> Result<Value, HeapError> {
        let count = u32::try_from(entries.len()).map_err(|_| HeapError::OutOfBounds)?;
        let slots = count.checked_mul(2).ok_or(HeapError::OutOfBounds)?;
        self.ensure_object_slot()?;
        let bytes = size_of::<Dict>() as u64 + Values::allocation_bytes(u64::from(slots));
        self.ensure_bytes(bytes)?;
        for &(key, value) in entries {
            self.barrier(key)?;
            self.barrier(value)?;
        }
        let mut values = Values::with_capacity(slots as usize);
        for &(key, value) in entries {
            values.push(key);
            values.push(value);
        }
        let index = self.build_dict_index(&values, count, 0, bytes)?;
        let bytes = bytes + index.allocation_size() as u64;
        let payload = Payload::Dict(Box::new(Dict { values, index }));
        let dict = self.allocate(ObjectKind::Dict, payload, None, bytes);
        let object = self.objects.get_mut(self.key(dict)?).unwrap();
        self.changes.initialize_dict(object, count);
        Ok(dict)
    }

    /// Read one key and value by insertion position, including proposed property values.
    pub fn dict_entry(&self, dict: Value, position: u32) -> Result<(Value, Value), HeapError> {
        self.dict_read(dict)?.entry(position)
    }
    /// Read a key for equality lookup without resolving the value's pending
    /// model-property proposal. Keys remain stable during value proposals.
    pub(crate) fn dict_key(&self, dict: Value, position: u32) -> Result<Value, HeapError> {
        self.dict_read(dict)?.key(position)
    }
    /// Validate a dictionary once and borrow its entries for repeated indexed reads.
    /// Allocation, mutation and GC require the shared borrow to end first.
    #[inline]
    pub fn dict_read(&self, dict: Value) -> Result<DictRead<'_>, HeapError> {
        let object = self.object(self.key(dict)?)?;
        let Payload::Dict(data) = &object.payload else {
            return Err(HeapError::WrongKind);
        };
        Ok(DictRead {
            heap: self,
            dict,
            data,
            content_version: object.content_version,
        })
    }
    /// Store at a position already resolved by the caller. Appended keys must
    /// be valid and unique under Aside key equality; overwrites retain the
    /// existing key and order. VM lookup validates keys before using this
    /// storage primitive; host adapters uphold the same dictionary invariant.
    pub fn dict_store(
        &mut self,
        dict: Value,
        position: u32,
        key_value: Value,
        value: Value,
    ) -> Result<(), HeapError> {
        if self.is_model_dict(dict)? {
            let property = PropertyId {
                host: dict,
                field: self.model_field(dict, position)?,
            };
            if position < self.dict_len(dict)? {
                return self.write_host_property(property, value, true);
            }
            if let Some(resolved) = self.resolve_binding(value)? {
                let before = self.info(dict)?;
                self.store_dict_entry(dict, position, key_value, resolved)?;
                if let Err(error) = self.bind_host_property(property, value) {
                    // No VM/GC step can observe the provisional field. Failed binding
                    // admission preserves the original entries and iterator versions.
                    let key = self.key(dict)?;
                    let object = self.objects.get_mut(key).unwrap();
                    let Payload::Dict(dict_data) = &mut object.payload else {
                        unreachable!()
                    };
                    let entries = &mut dict_data.values;
                    let freed = entries.pop().unwrap().1
                        + entries.pop().unwrap().1
                        + std::mem::take(&mut dict_data.index).allocation_size() as u64;
                    object.charged -= freed;
                    let extras = object.extras_mut();
                    extras.observable_fields -= 1;
                    extras.observable_writable -= 1;
                    object.content_version = before.content_version;
                    object.structure_version = before.structure_version;
                    self.freed(freed);
                    self.rollback_model_position(dict)?;
                    return Err(error);
                }
                return Ok(());
            }
        }
        self.store_dict_entry(dict, position, key_value, value)
    }

    pub(super) fn store_dict_entry(
        &mut self,
        dict: Value,
        position: u32,
        key_value: Value,
        value: Value,
    ) -> Result<(), HeapError> {
        let key = self.key(dict)?;
        let object = self.object(key)?;
        let Payload::Dict(dict_data) = &object.payload else {
            return Err(HeapError::WrongKind);
        };
        let values = &dict_data.values;
        let model = object.model;
        // A plain field dictionary can still publish changes through its host.
        let observable =
            model || object.observable_fields() != 0 || object.property_owner().is_some();
        let index = position.checked_mul(2).ok_or(HeapError::OutOfBounds)?;
        if index > values.len {
            return Err(HeapError::OutOfBounds);
        }
        let append = index == values.len;
        let extra = if append {
            values.len.checked_add(2).ok_or(HeapError::OutOfBounds)?;
            values.growth(2)
        } else {
            0
        };
        let mapping_bytes = if append && model {
            self.model_append_bytes(dict)?
        } else {
            0
        };
        self.barrier(key_value)?;
        self.barrier(value)?;
        let hash = if append && position + 1 >= crate::payload::dict::HASH_THRESHOLD {
            self.reserve_dict_index(key, position + 1, extra + mapping_bytes)?;
            self.fast_key_hash(key_value)
        } else {
            None
        };
        if model {
            self.adopt_model_value_reserving(dict, value, extra + mapping_bytes)?;
        }
        self.grow_payload(key, extra)?;
        if append && model {
            self.append_model_position(dict)?;
        }
        let object = self.objects.get_mut(key).unwrap();
        let Payload::Dict(dict_data) = &mut object.payload else {
            unreachable!()
        };
        let values = &mut dict_data.values;
        if append {
            values.push(key_value);
            values.push(value);
            if let Some(hash) = hash {
                dict_data
                    .index
                    .insert_unique(hash, position, |_| unreachable!("reserved index"));
            }
            object.structure_version = object.structure_version.wrapping_add(1);
            if object.model {
                let extras = object.extras_mut();
                extras.observable_fields += 1;
                extras.observable_writable += 1;
            }
        } else {
            values.set(index + 1, value);
        }
        self.changes.record_content_write(key, object);
        if observable {
            let field = if model {
                self.model_field(dict, position)?
            } else {
                position
            };
            self.invalidate_reactive(dict, Some(field))?;
        }
        Ok(())
    }

    /// Replace an existing property slot after complete graph preparation.
    /// Adoption and capacity checks precede publication in prepare_properties.
    pub(super) fn store_prepared_property_value(
        &mut self,
        dict: Value,
        position: u32,
        value: Value,
    ) -> Result<(), HeapError> {
        let key = self.key(dict)?;
        let field = self.model_field(dict, position)?;
        self.barrier(value)?;
        let object = self.objects.get_mut(key).unwrap();
        let Payload::Dict(dict_data) = &mut object.payload else {
            unreachable!()
        };
        let values = &mut dict_data.values;
        values.set(position * 2 + 1, value);
        self.changes.record_content_write(key, object);
        self.invalidate_reactive(dict, Some(field))
    }
}

/// A borrowed-key, allocation-free own-slot lookup. Retain the dictionary
/// through a host root or the native ticket for the cursor's lifetime.
/// It never follows delegates or invokes hooks. Drop the cursor to cancel it.
#[derive(Debug)]
pub struct DictStringLookup<'a> {
    dict: Value,
    key: &'a str,
    version: u64,
    entry: u32,
    offset: Option<u32>,
    result: Option<Option<Value>>,
}
/// State of a sliced string key lookup in a dictionary.
#[derive(Clone, Copy, Debug)]
pub enum DictLookupStatus {
    /// Call [`Heap::dict_own_string_step`] again with more work.
    Pending,
    /// A matching value, including null, or `None` for a missing key.
    Complete(Option<Value>),
}
/// Work charged and result produced in one lookup step.
#[derive(Clone, Copy, Debug)]
pub struct DictLookupProgress {
    /// Units consumed from this step's budget.
    pub work: u32,
    /// Whether the lookup needs another step.
    pub status: DictLookupStatus,
}
impl Heap {
    /// Begin an own-key lookup against the dictionary's current content version.
    pub fn dict_own_string_lookup<'a>(
        &self,
        dict: Value,
        key: &'a str,
    ) -> Result<DictStringLookup<'a>, HeapError> {
        Ok(DictStringLookup {
            dict,
            key,
            version: self.dict_read(dict)?.content_version,
            entry: 0,
            offset: None,
            result: None,
        })
    }
    /// Each examined entry, compared byte, and completion costs one work unit.
    /// An existing short-text index can skip unrelated entries. Its bounded hash
    /// and logarithmic probe are charged before access; smaller grants scan normally.
    /// No allocation or whole-string comparison occurs.
    /// Any content mutation invalidates the cursor, including value overwrites.
    /// Complete(Some(NULL)) means a present null, distinct from Complete(None).
    pub fn dict_own_string_step(
        &self,
        cursor: &mut DictStringLookup<'_>,
        budget: u32,
    ) -> Result<DictLookupProgress, HeapError> {
        let entries = self.dict_read(cursor.dict)?;
        if entries.content_version != cursor.version {
            return Err(HeapError::ConcurrentModification);
        }
        let len = entries.len();
        let mut work = 0;
        while work < budget && cursor.result.is_none() {
            if cursor.offset.is_none() && cursor.entry == 0 {
                if let Some(pos) = self.dict_fast_find_str(entries.data, cursor.key) {
                    work += 1;
                    cursor.entry = pos;
                    cursor.result = Some(Some(entries.value(pos)?));
                    break;
                } else {
                    work += 1;
                    cursor.entry = len;
                    cursor.result = Some(None);
                    break;
                }
            }
            work += 1;
            if cursor.entry == len {
                cursor.result = Some(None);
                break;
            }
            let key = entries.key(cursor.entry)?;
            if let Some(offset) = cursor.offset {
                if offset as usize == cursor.key.len() {
                    cursor.result = Some(Some(entries.value(cursor.entry)?));
                    break;
                }
                let mut byte = [0];
                self.read_bytes(key, offset, &mut byte)?;
                if byte[0] == cursor.key.as_bytes()[offset as usize] {
                    cursor.offset = Some(offset + 1);
                } else {
                    cursor.entry += 1;
                    cursor.offset = None;
                }
            } else if key.tag() == crate::ValueTag::Object {
                let key_info = self.info(key)?;
                if key_info.kind == ObjectKind::String && key_info.len as usize == cursor.key.len()
                {
                    cursor.offset = Some(0);
                } else {
                    cursor.entry += 1;
                }
            } else {
                cursor.entry += 1;
            }
        }
        Ok(DictLookupProgress {
            work,
            status: match cursor.result {
                Some(result) => DictLookupStatus::Complete(result),
                None => DictLookupStatus::Pending,
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn borrowed_dict_reads_cross_chunks_without_allocation() {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let dict = heap.alloc_dict().unwrap();
        assert!(heap.dict_read(dict).unwrap().is_empty());
        let count = crate::VALUE_CHUNK_LEN as u32 + 3;
        for index in 0..count {
            heap.dict_store(
                dict,
                index,
                Value::int(i64::from(index)),
                Value::int(i64::from(index) * 3),
            )
            .unwrap();
        }
        let charge = heap.stats().charged_bytes;
        let allocations = allocation_counter::measure(|| {
            let view = heap.dict_read(dict).unwrap();
            assert_eq!(view.len(), count);
            for index in 0..count {
                let (key, value) = view.entry(index).unwrap();
                assert_eq!(key.as_int(), Some(i64::from(index)));
                assert!(heap.dict_key(dict, index).unwrap().same_bits(key));
                assert_eq!(value.as_int(), Some(i64::from(index) * 3));
                assert_eq!(view.value(index).unwrap().as_int(), value.as_int());
            }
            for index in [count, u32::MAX] {
                assert!(matches!(view.entry(index), Err(HeapError::OutOfBounds)));
                assert!(matches!(
                    heap.dict_key(dict, index),
                    Err(HeapError::OutOfBounds)
                ));
                assert!(matches!(view.value(index), Err(HeapError::OutOfBounds)));
            }
        });
        assert_eq!(allocations.count_total, 0);
        assert_eq!(heap.stats().charged_bytes, charge);
        heap.dict_store(dict, 0, Value::int(0), Value::int(71))
            .unwrap();
        assert_eq!(
            heap.dict_read(dict).unwrap().entry(0).unwrap().1.as_int(),
            Some(71)
        );
        let array = heap.alloc_array(&[]).unwrap();
        assert!(matches!(heap.dict_read(array), Err(HeapError::WrongKind)));
    }

    #[test]
    fn ordered_dict_construction_matches_appends_during_marking() {
        let mut measurements = Vec::new();
        for bulk in [false, true] {
            let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
            let text = heap.alloc_string("field").unwrap();
            let child = heap.alloc_array(&[Value::int(42)]).unwrap();
            let mut entries: Vec<_> = (0..crate::VALUE_CHUNK_LEN as i64)
                .map(|index| (Value::int(index), Value::NULL))
                .collect();
            entries.push((text, child));

            heap.begin_collection().unwrap();
            let revision = heap.mutation_revision();
            let before = heap.stats();
            let mut dict = Value::NULL;
            let allocations = allocation_counter::measure(|| {
                if bulk {
                    dict = heap.alloc_ordered_dict(&entries).unwrap();
                } else {
                    dict = heap.alloc_dict().unwrap();
                    for (index, &(key, value)) in entries.iter().enumerate() {
                        heap.dict_store(dict, index as u32, key, value).unwrap();
                    }
                }
            });
            let after = heap.stats();
            assert_eq!(
                after.payload_bytes - before.payload_bytes,
                allocations.bytes_current as u64
            );
            let info = heap.info(dict).unwrap();
            measurements.push((
                heap.mutation_revision() - revision,
                info.content_version,
                info.structure_version,
            ));
            heap.add_root(RootOwner(1), RootKind::Host, dict).unwrap();
            while heap.phase() != GcPhase::Idle {
                heap.gc_step(crate::GcBudget::default()).unwrap();
            }
            let view = heap.dict_read(dict).unwrap();
            for (index, &(key, value)) in entries.iter().enumerate() {
                let (actual_key, actual_value) = view.entry(index as u32).unwrap();
                assert!(actual_key.same_bits(key));
                assert!(actual_value.same_bits(value));
            }
            assert_eq!(heap.sequence_get(child, 0).unwrap().as_int(), Some(42));
            assert_eq!(heap.info(text).unwrap().kind, ObjectKind::String);
        }
        assert_eq!(measurements[0], measurements[1]);
    }

    #[test]
    fn borrowed_dict_reads_keep_proposed_host_values_separate_from_storage() {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let dict = heap.alloc_dict().unwrap();
        for (index, value) in [7, 9].into_iter().enumerate() {
            heap.dict_store(
                dict,
                index as u32,
                Value::int(index as i64),
                Value::int(value),
            )
            .unwrap();
        }
        let host = heap.alloc_host(dict, &[], None).unwrap();
        heap.observe_host_properties(host, 2, 0).unwrap();
        heap.push_property_value(PropertyId { host, field: 0 }, Value::int(42))
            .unwrap();
        heap.validating_properties = true;
        {
            let view = heap.dict_read(dict).unwrap();
            assert_eq!(view.entry(0).unwrap().1.as_int(), Some(42));
            assert_eq!(view.value(0).unwrap().as_int(), Some(42));
            assert_eq!(view.entry(1).unwrap().1.as_int(), Some(9));
        }
        heap.validating_properties = false;
        heap.property_work.clear();
        assert_eq!(
            heap.dict_read(dict).unwrap().entry(0).unwrap().1.as_int(),
            Some(7)
        );
    }

    #[test]
    fn committing_into_a_black_object_requeues_moved_white_edges_without_allocation() {
        let mut heap = Heap::new(SessionEpoch(1), HeapLimits::default()).unwrap();
        let target = heap.alloc_array(&[]).unwrap();
        let child = heap.alloc_array(&[Value::int(42)]).unwrap();
        let prepared = heap.alloc_array(&[child]).unwrap();
        heap.add_root(RootOwner(1), RootKind::Host, target).unwrap();
        heap.add_root(RootOwner(1), RootKind::Host, prepared)
            .unwrap();
        heap.begin_collection().unwrap();
        let key = heap.key(target).unwrap();
        loop {
            heap.gc_step(crate::GcBudget {
                units: 1,
                ..Default::default()
            })
            .unwrap();
            let object = heap.objects.get(key).unwrap();
            if object.mark == heap.gc.cycle && !object.queued {
                break;
            }
        }
        assert_ne!(
            heap.objects.get(heap.key(child).unwrap()).unwrap().mark,
            heap.gc.cycle
        );
        let charge = heap.stats().charged_bytes;
        let allocations =
            allocation_counter::measure(|| heap.commit_collection(target, prepared).unwrap());
        assert_eq!(allocations.count_total, 0);
        assert_eq!(heap.stats().charged_bytes, charge);
        while heap.phase() != crate::GcPhase::Idle {
            heap.gc_step(crate::GcBudget::default()).unwrap();
        }
        assert!(heap.sequence_get(target, 0).unwrap().same_bits(child));
        assert_eq!(heap.sequence_get(child, 0).unwrap().as_int(), Some(42));
        assert_eq!(heap.sequence_len(prepared).unwrap(), 0);
    }
}
