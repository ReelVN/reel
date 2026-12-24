//! Constant-space range and sequence cursors share the ordinary iterator protocol.
use super::*;
use crate::heap::ObjectRead;

pub(super) const ADVANCE_WORK: u64 = 5;

pub(super) struct Iteration {
    pub done: bool,
    pub value: Value,
    next: Option<i64>,
    chain_next: Option<Value>,
}

impl Vm {
    pub(super) fn iterator_new(&mut self, source: Value) -> Result<Value, HeapError> {
        self.heap.observe_read(source, None)?;
        let info = self.heap.info(source)?;
        if info.kind == ObjectKind::Generator {
            return Ok(source);
        }
        let cursor = if matches!(info.kind, ObjectKind::FaultStack | ObjectKind::FaultCause) {
            self.heap.fault_sequence_head(source)?
        } else if info.kind == ObjectKind::Range {
            self.heap.get_field(source, 0)?
        } else {
            self.heap.sequence_len(source)?;
            Value::int(0)
        };
        let version = self.heap.int(info.structure_version as i64)?;
        self.heap
            .alloc_record(ObjectKind::Iterator, &[source, cursor, version])
    }
}

impl Iteration {
    /// Inspect the next element without advancing the cursor or publishing roots.
    pub(super) fn peek(heap: &Heap, iterator: ObjectRead<'_>) -> Result<Self, HeapError> {
        if iterator.kind() != ObjectKind::Iterator {
            return Err(HeapError::WrongKind);
        }
        let source = iterator.field(0)?;
        let source = if source.tag() == ValueTag::Null {
            None
        } else {
            Some(heap.read_object(source)?)
        };
        if source.is_some_and(|source| {
            matches!(
                source.kind(),
                ObjectKind::FaultStack | ObjectKind::FaultCause
            )
        }) {
            let current = iterator.field(1)?;
            let done = current.tag() == ValueTag::Null;
            return Ok(Iteration {
                done,
                value: current,
                next: None,
                chain_next: Some(if done {
                    Value::NULL
                } else {
                    heap.fault_sequence_next(current)?
                }),
            });
        }
        let current = iterator.field(1)?;
        let cursor = heap.as_int(current).ok_or(HeapError::WrongKind)?;
        let (done, value, next) = match source {
            None => (true, Value::NULL, None),
            Some(source) if source.kind() == ObjectKind::Range => {
                let end = heap.as_int(source.field(1)?).ok_or(HeapError::WrongKind)?;
                let inclusive = source.field(2)?.as_bool().ok_or(HeapError::WrongKind)?;
                let done = cursor > end || (!inclusive && cursor == end);
                (
                    done,
                    if done { Value::NULL } else { current },
                    cursor.checked_add(1),
                )
            }
            Some(source) => {
                let info = source.info();
                let version = heap
                    .as_int(iterator.field(2)?)
                    .ok_or(HeapError::WrongKind)? as u64;
                if info.structure_version != version {
                    return Err(HeapError::ConcurrentModification);
                }
                let index = u32::try_from(cursor).map_err(|_| HeapError::OutOfBounds)?;
                let done = index == info.len;
                (
                    done,
                    if done {
                        Value::NULL
                    } else {
                        source.sequence_get(index)?
                    },
                    Some(cursor + 1),
                )
            }
        };
        Ok(Iteration {
            done,
            value,
            next,
            chain_next: None,
        })
    }
    pub(super) fn cursor_bytes(&self, heap: &Heap) -> u64 {
        if !self.done && self.next.is_some_and(|n| Value::try_int(n).is_none()) {
            heap.object_allocation_bytes(1)
        } else {
            0
        }
    }

    pub(super) fn cursor_update(&self, heap: &mut Heap) -> Result<(u32, Value), HeapError> {
        if let Some(next) = self.chain_next {
            return Ok((1, next));
        }
        Ok(match (self.done, self.next) {
            (false, Some(next)) => (1, heap.int(next)?),
            _ => (0, Value::NULL),
        })
    }
}
