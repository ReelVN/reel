//! Array mutations, packed arguments, and private typed array builders.
use super::*;
use crate::typed_data::{DataType, Registry, SchemaError, data_type};

enum ArrayWrite<'a> {
    Copy { start: u32, values: &'a [Value] },
    AppendRepeated { value: Value, count: u32 },
}

impl Heap {
    /// Append a value after checking the element type and available heap capacity.
    pub fn array_push(&mut self, target: Value, value: Value) -> Result<(), HeapError> {
        self.push_array_value::<true>(target, value)
    }
    fn push_array_value<const CHECK_CONTRACT: bool>(
        &mut self,
        target: Value,
        value: Value,
    ) -> Result<(), HeapError> {
        let key = self.key(target)?;
        let obj = self.object(key)?;
        if obj.kind != ObjectKind::Array {
            return Err(HeapError::WrongKind);
        }
        let Payload::Values(values) = &obj.payload else {
            unreachable!()
        };
        values.len.checked_add(1).ok_or(HeapError::OutOfBounds)?;
        if CHECK_CONTRACT {
            self.check_array_items(values.array_item(), std::slice::from_ref(&value))?;
        }
        let extra = values.growth(1);
        self.adopt_model_value_reserving(target, value, extra)?;
        self.barrier(value)?;
        self.grow_payload(key, extra)?;
        let obj = self.objects.get_mut(key).unwrap();
        if let Payload::Values(values) = &mut obj.payload {
            values.push(value);
        }
        self.changes.record_content_write(key, obj);
        obj.structure_version = obj.structure_version.wrapping_add(1);
        self.invalidate_reactive(target, None)?;
        Ok(())
    }
    /// Packed arguments use alternating name/value entries. Validate shape at
    /// every use: bytecode verification does not prove a private ArgsNew origin.
    pub(crate) fn packed_array_len(&self, target: Value) -> Result<u32, HeapError> {
        let obj = self.object(self.key(target)?)?;
        if !matches!(&obj.payload, Payload::Values(values) if obj.kind == ObjectKind::Array && values.array_item().is_none())
        {
            return Err(HeapError::WrongKind);
        }
        let len = obj.payload.len();
        if len % 2 != 0 {
            return Err(HeapError::TypeMismatch);
        }
        Ok(len)
    }
    /// Publish a complete pair or leave the array untouched. Shape, arithmetic,
    /// allocation and both values are checked before any payload mutation.
    pub(crate) fn packed_pair_push(
        &mut self,
        target: Value,
        name: Value,
        value: Value,
    ) -> Result<(), HeapError> {
        let len = self.packed_array_len(target)?;
        len.checked_add(2).ok_or(HeapError::OutOfBounds)?;
        let key = self.key(target)?;
        let Payload::Values(values) = &self.object(key)?.payload else {
            unreachable!()
        };
        let extra = values.growth(2);
        self.barrier(name)?;
        self.barrier(value)?;
        self.grow_payload(key, extra)?;
        let obj = self.objects.get_mut(key).unwrap();
        let Payload::Values(values) = &mut obj.payload else {
            unreachable!()
        };
        values.push(name);
        values.push(value);
        self.changes.record_content_write(key, obj);
        obj.structure_version = obj.structure_version.wrapping_add(1);
        Ok(())
    }

    /// Remove the final element, returning `None` if the array is empty.
    pub fn array_pop(&mut self, target: Value) -> Result<Option<Value>, HeapError> {
        let key = self.key(target)?;
        let obj = self.object(key)?;
        if obj.kind != ObjectKind::Array {
            return Err(HeapError::WrongKind);
        }
        let value = obj
            .payload
            .len()
            .checked_sub(1)
            .and_then(|n| obj.payload.edge(n));
        // A removed edge returned to the caller is conservatively shaded during marking.
        if let Some(v) = value {
            self.barrier(v)?;
        }
        let obj = self.objects.get_mut(key).unwrap();
        let Payload::Values(values) = &mut obj.payload else {
            unreachable!()
        };
        let Some((value, freed)) = values.pop() else {
            return Ok(None);
        };
        obj.charged -= freed;
        self.changes.record_content_write(key, obj);
        obj.structure_version = obj.structure_version.wrapping_add(1);
        self.charge_delta(freed, 0)?;
        self.invalidate_reactive(target, None)?;
        Ok(Some(value))
    }

    /// Exchange two array elements while preserving live references during collection.
    pub fn array_swap(&mut self, target: Value, a: u32, b: u32) -> Result<(), HeapError> {
        let key = self.key(target)?;
        if self.object(key)?.kind != ObjectKind::Array {
            return Err(HeapError::WrongKind);
        }
        let left = self.get_field(target, a)?;
        let right = self.get_field(target, b)?;
        // Shade both before moving an unscanned edge behind the persistent cursor.
        self.barrier(left)?;
        self.barrier(right)?;
        let obj = self.objects.get_mut(key).unwrap();
        if let Payload::Values(values) = &mut obj.payload {
            values.set(a, right);
            values.set(b, left);
        }
        self.changes.record_content_write(key, obj);
        obj.structure_version = obj.structure_version.wrapping_add(1);
        self.invalidate_reactive(target, None)?;
        Ok(())
    }

    /// Construct an empty array with an element type from the admitted code.
    pub(crate) fn alloc_typed_array(
        &mut self,
        item: crate::bytecode::TypeId,
    ) -> Result<Value, HeapError> {
        if item.index() >= self.typed_array_base() && self.portable_item(item).is_none() {
            return Err(HeapError::TypeMismatch);
        }
        let array = self.alloc_array(&[])?;
        let key = self.key(array)?;
        let Payload::Values(values) = &mut self.objects.get_mut(key).unwrap().payload else {
            unreachable!()
        };
        values.set_array_item(item);
        self.has_typed_arrays = true;
        Ok(array)
    }

    /// Read the object's element contract without walking its elements.
    pub(crate) fn array_item(
        &self,
        array: Value,
    ) -> Result<Option<crate::bytecode::TypeId>, HeapError> {
        if array.tag() != crate::ValueTag::Object {
            return Ok(None);
        }
        let object = self.object(self.key(array)?)?;
        if let Payload::Values(values) = &object.payload {
            return Ok(values.array_item());
        }
        Ok(None)
    }

    /// Start an unpublished work buffer with the receiver's element contract.
    pub(crate) fn alloc_array_like(&mut self, array: Value) -> Result<Value, HeapError> {
        match self.array_item(array)? {
            Some(item) => self.alloc_typed_array(item),
            None => self.alloc_array(&[]),
        }
    }

    pub(crate) fn array_item_work(&self, array: Value) -> Result<u64, HeapError> {
        if !self.has_typed_arrays {
            return Ok(0);
        }
        Ok(match self.array_item(array)? {
            Some(item) => self.portable_item(item).map_or_else(
                || self.code.as_ref().unwrap().checks.extra(item) + 1,
                |item| item.work,
            ),
            None => 0,
        })
    }

    pub(super) fn check_array_items(
        &self,
        item: Option<crate::bytecode::TypeId>,
        values: &[Value],
    ) -> Result<(), HeapError> {
        if let Some(item) = item {
            let portable = self.portable_item(item);
            for &value in values {
                let accepted = if let Some(portable) = portable {
                    portable.accepts(self, value)?
                } else {
                    let code = self.code.as_ref().unwrap();
                    code.checks.accepts(code.package(), self, item, value)?
                };
                if !accepted {
                    return Err(HeapError::TypeMismatch);
                }
            }
        }
        Ok(())
    }

    /// Capture the object's element type independently of the package's numbering.
    pub fn array_data_type(
        &self,
        array: Value,
        registry: Option<&Registry>,
    ) -> Result<Option<DataType>, SchemaError> {
        let Some(item) = self.array_item(array)? else {
            return Ok(None);
        };
        if let Some(portable) = self.portable_item(item) {
            return Ok(Some(portable.shape.element.clone()));
        }
        let code = self.code.as_ref().unwrap();
        let ty = if let Some(registry) = registry {
            registry.data_type(code.package(), item)?
        } else {
            data_type(code.package(), item)?
        };
        Ok(Some(ty))
    }

    /// Allocate a private graph-restore shell using the current type with this stable contract.
    pub fn alloc_restored_array(
        &mut self,
        element: &DataType,
        registry: Option<&Registry>,
    ) -> Result<Value, SchemaError> {
        let item = self.resolve_array_item(element, registry)?;
        Ok(self.alloc_typed_array(item)?)
    }

    /// Fill a private graph-restore shell before referenced objects are complete.
    /// The embedding restore must validate every element before publishing the graph.
    pub fn push_restored_array_value(
        &mut self,
        array: Value,
        value: Value,
    ) -> Result<(), HeapError> {
        self.push_array_value::<false>(array, value)
    }

    /// Validate one element in a completed but still private restored graph.
    pub fn validate_restored_array_element(
        &self,
        array: Value,
        index: u32,
    ) -> Result<(), HeapError> {
        let item = self.array_item(array)?;
        let value = self.sequence_get(array, index)?;
        self.check_array_items(item, std::slice::from_ref(&value))
    }

    /// Borrow a bounded suffix of one array storage block for the current step.
    /// Never allocates or traverses other blocks. The borrow excludes mutation
    /// and GC; callers retain the array in their ordinary VM roots across steps.
    /// At most max_mutation_values elements are exposed. The suffix at len is empty.
    pub fn array_segment(&self, array: Value, offset: u32) -> Result<&[Value], HeapError> {
        let object = self.object(self.key(array)?)?;
        if object.kind != ObjectKind::Array {
            return Err(HeapError::WrongKind);
        }
        let Payload::Values(values) = &object.payload else {
            unreachable!()
        };
        if offset > values.len {
            return Err(HeapError::OutOfBounds);
        }
        let segment = values.segment(offset);
        Ok(&segment[..segment.len().min(self.limits.max_mutation_values as usize)])
    }
    /// Overwrite/append a contiguous prefix in a private, unobserved plain array.
    /// Returns the actual element count, limited by max_mutation_values; callers
    /// charge that many work units and resume the remaining input themselves.
    /// Bounds, incoming handles and chunk capacity are validated before mutation.
    /// Each copied object receives the normal GC insertion barrier. Actual chunk
    /// growth is charged; one content version is published for the written prefix
    /// and one structure version when it grows. Empty input changes no versions.
    /// Models, property-owned, watched or subscribed arrays return WrongKind;
    /// their public mutations must keep using the ordinary observable APIs.
    pub fn array_write(
        &mut self,
        array: Value,
        start: u32,
        input: &[Value],
    ) -> Result<usize, HeapError> {
        let input = &input[..input.len().min(self.limits.max_mutation_values as usize)];
        for &value in input {
            self.validate_value(value)?;
        }
        self.write_private_array(
            array,
            ArrayWrite::Copy {
                start,
                values: input,
            },
        )
    }

    pub(crate) fn array_append_repeated(
        &mut self,
        array: Value,
        value: Value,
        count: u32,
    ) -> Result<usize, HeapError> {
        let count = count.min(self.limits.max_mutation_values);
        if count != 0 {
            self.validate_value(value)?;
        }
        self.write_private_array(array, ArrayWrite::AppendRepeated { value, count })
    }

    fn private_array(&self, key: HeapKey) -> Result<(&Values, u32), HeapError> {
        let object = self.object(key)?;
        if object.kind != ObjectKind::Array
            || object.model
            || object.watched
            || object.observable_fields() != 0
            || object.property_owner().is_some()
            || !object.reactive_subscribers().same_bits(Value::NULL)
        {
            return Err(HeapError::WrongKind);
        }
        let Payload::Values(values) = &object.payload else {
            unreachable!()
        };
        Ok((values, object.scan))
    }

    /// Move an existing item toward its final index in a private array. Each
    /// call shifts at most max_mutation_values neighbors and returns the
    /// item's new index. Resume there if the destination is farther away.
    /// Both indices must exist. The operation preserves capacity and length.
    pub fn array_move(&mut self, array: Value, from: u32, to: u32) -> Result<u32, HeapError> {
        let key = self.key(array)?;
        let (values, scan) = self.private_array(key)?;
        if from >= values.len || to >= values.len {
            return Err(HeapError::OutOfBounds);
        }
        if from == to {
            return Ok(from);
        }

        let limit = self.limits.max_mutation_values;
        let end = to.clamp(from.saturating_sub(limit), from.saturating_add(limit));
        let item = values.get(from).unwrap();
        // No new edges enter the array. Only one previously unscanned edge
        // can move behind the incremental collector's cursor in a rotation.
        if from < scan && scan <= end {
            self.shade(values.get(scan).unwrap());
        } else if end < scan && scan <= from {
            self.shade(item);
        }

        let object = self.objects.get_mut(key).unwrap();
        let Payload::Values(values) = &mut object.payload else {
            unreachable!()
        };
        if from < end {
            for index in from..end {
                values.set(index, values.get(index + 1).unwrap());
            }
        } else {
            for index in (end..from).rev() {
                values.set(index + 1, values.get(index).unwrap());
            }
        }
        values.set(end, item);
        self.changes.advance_content_version(object);
        object.structure_version = object.structure_version.wrapping_add(1);
        Ok(end)
    }

    fn write_private_array(
        &mut self,
        array: Value,
        write: ArrayWrite<'_>,
    ) -> Result<usize, HeapError> {
        let key = self.key(array)?;
        let (values, _) = self.private_array(key)?;
        let old = values.len;
        let (start, count, roots) = match &write {
            ArrayWrite::Copy { start, values } => (*start, values.len(), *values),
            ArrayWrite::AppendRepeated { value, count } => {
                (old, *count as usize, std::slice::from_ref(value))
            }
        };
        if start > old {
            return Err(HeapError::OutOfBounds);
        }
        let end = start
            .checked_add(count as u32)
            .ok_or(HeapError::OutOfBounds)?;
        if count == 0 {
            return Ok(0);
        }
        self.check_array_items(values.array_item(), roots)?;
        self.grow_payload(key, values.growth(end.saturating_sub(old)))?;
        // The entry points validate the incoming values before reserving storage.
        for &value in roots {
            self.shade(value);
        }
        let object = self.objects.get_mut(key).unwrap();
        let Payload::Values(values) = &mut object.payload else {
            unreachable!()
        };
        match write {
            ArrayWrite::Copy { values: input, .. } => {
                let existing = count.min((old - start) as usize);
                values.write_slice(start, &input[..existing]);
                values.extend_from_slice(&input[existing..count]);
            }
            ArrayWrite::AppendRepeated { value, .. } => values.extend_repeated(value, count),
        }
        self.changes.advance_content_version(object);
        if end > old {
            object.structure_version = object.structure_version.wrapping_add(1);
        }
        Ok(count)
    }
}

#[cfg(test)]
mod tests;
