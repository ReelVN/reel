//! Short immutable object borrows retain the ordinary handle and field checks.
use super::*;
use crate::class::{ClassSlot, State};

impl ObjectRead<'_> {
    #[inline]
    pub(crate) fn instance_class(self) -> Result<Value, HeapError> {
        match &self.object.payload {
            Payload::Instance { shape, .. } => Ok(shape.class()),
            _ => Err(HeapError::WrongKind),
        }
    }

    pub(crate) fn construction_state(self) -> Result<State, HeapError> {
        match &self.object.payload {
            Payload::Instance { state, .. } => Ok(*state),
            _ if self.kind() == ObjectKind::Class => {
                match self.field(ClassSlot::State as u32)?.as_int() {
                    Some(0) => Ok(State::Constructing),
                    Some(1) => Ok(State::Ready),
                    Some(2) => Ok(State::Failed),
                    _ => Err(HeapError::WrongKind),
                }
            }
            _ => Err(HeapError::WrongKind),
        }
    }
}

/// One validated object for synchronous read-only work. The heap borrow excludes
/// mutation, collection and object-slot reuse until the view's final use.
#[derive(Clone, Copy)]
pub(crate) struct ObjectRead<'a> {
    pub(super) object: &'a Object,
    pub(super) changes: &'a changes::Changes,
}

impl Heap {
    // Internal counters preserve all 64 bits, including when they outgrow an immediate.
    pub(super) fn counter(&self, value: Value) -> Result<u64, HeapError> {
        self.as_int(value)
            .map(|n| n as u64)
            .ok_or(HeapError::TypeMismatch)
    }

    pub(super) fn set_counter(
        &mut self,
        sequence: Value,
        offset: u32,
        n: u64,
    ) -> Result<(), HeapError> {
        let value = self.int(n as i64)?;
        self.set_field(sequence, offset, value)
    }

    /// Resolve full generation, retirement and GC cutoff once.
    #[inline]
    pub(crate) fn read_object(&self, value: Value) -> Result<ObjectRead<'_>, HeapError> {
        Ok(ObjectRead {
            object: self.object(self.key(value)?)?,
            changes: &self.changes,
        })
    }

    /// Length of an array, tuple or private dependency sequence, without traversal.
    pub fn sequence_len(&self, sequence: Value) -> Result<u32, HeapError> {
        Ok(self.read_object(sequence)?.sequence_payload()?.len())
    }

    /// One semantic sequence read; the caller owns the budget and retention.
    pub fn sequence_get(&self, sequence: Value, index: u32) -> Result<Value, HeapError> {
        self.read_object(sequence)?.sequence_get(index)
    }
}

impl<'a> ObjectRead<'a> {
    /// Contiguous fields of a record whose kind was already resolved.
    #[inline]
    pub(crate) fn record_values(self) -> Result<&'a [Value], HeapError> {
        let Payload::Values(values, _) = &self.object.payload else {
            return Err(HeapError::WrongKind);
        };
        Ok(values.as_slice())
    }

    #[inline]
    pub(crate) fn kind(self) -> ObjectKind {
        self.object.kind
    }

    #[inline]
    pub(crate) fn is_model(self) -> bool {
        self.object.model()
    }

    #[inline]
    pub(crate) fn readonly_collection(self) -> bool {
        self.object.readonly_collection()
    }

    #[inline]
    pub(crate) fn len(self) -> u32 {
        match &self.object.payload {
            Payload::Dict(dict) => dict.len(),
            _ => self.object.payload.len(),
        }
    }

    #[inline]
    pub(crate) fn info(self) -> ObjectInfo {
        ObjectInfo {
            kind: self.object.kind,
            len: self.len(),
            content_version: self.object.versions(self.changes).0,
            structure_version: self.object.versions(self.changes).1,
        }
    }

    /// Keep kind, logical bounds and Cell initialization checks for every field.
    #[inline]
    pub(crate) fn field(self, position: u32) -> Result<Value, HeapError> {
        let obj = self.object;
        if !obj.kind.values() || matches!(obj.payload, Payload::Dict(_)) {
            return Err(HeapError::WrongKind);
        }
        if let Payload::Cell(cell) = &obj.payload {
            if position != 0 {
                return Err(HeapError::OutOfBounds);
            }
            return cell.value.ok_or(HeapError::UninitializedCell);
        }
        obj.payload.edge(position).ok_or(HeapError::OutOfBounds)
    }

    #[inline]
    fn sequence_payload(&self) -> Result<&Payload, HeapError> {
        match self.kind() {
            ObjectKind::Array
            | ObjectKind::Tuple
            | ObjectKind::Dependencies
            | ObjectKind::ReactiveSubscribers => Ok(&self.object.payload),
            _ => Err(HeapError::WrongKind),
        }
    }

    #[inline]
    pub(crate) fn sequence_get(self, index: u32) -> Result<Value, HeapError> {
        self.sequence_payload()?
            .edge(index)
            .ok_or(HeapError::OutOfBounds)
    }

    #[inline]
    pub(crate) fn host_fields(self) -> Result<Value, HeapError> {
        if self.kind() != ObjectKind::Host {
            return Err(HeapError::WrongKind);
        }
        let fields = self.field(0)?;
        if fields.same_bits(Value::NULL) {
            return Err(HeapError::RetiredHost);
        }
        Ok(fields)
    }

    #[inline]
    pub(crate) fn host_payload_len(self) -> Result<u32, HeapError> {
        if self.kind() != ObjectKind::Host {
            return Err(HeapError::WrongKind);
        }
        self.len()
            .checked_sub(HOST_HEADER)
            .ok_or(HeapError::WrongKind)
    }

    #[inline]
    pub(crate) fn host_payload(self, index: u32) -> Result<Value, HeapError> {
        if index >= self.host_payload_len()? {
            return Err(HeapError::OutOfBounds);
        }
        self.field(index + HOST_HEADER)
    }

    /// Callable hosts retain their ordinary fields/retirement check.
    #[inline]
    pub(crate) fn host_call(self) -> Result<crate::bytecode::FunctionId, HeapError> {
        self.host_fields()?;
        self.object
            .extras(self.changes)
            .host_call
            .ok_or(HeapError::WrongKind)
    }
}

#[cfg(test)]
mod tests;
