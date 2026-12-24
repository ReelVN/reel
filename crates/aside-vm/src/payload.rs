//! Flat heap payloads backed by contiguous `Vec` storage.
use crate::{HeapError, Value};
use std::rc::Rc;
pub(crate) mod dict;
pub(crate) use dict::Dict;

pub const VALUE_CHUNK_LEN: usize = 64;
pub const BYTE_CHUNK_LEN: usize = 1024;
pub const CHUNK_METADATA_BYTES: u64 = 0;
pub const VALUE_CHUNK_BYTES: u64 = VALUE_CHUNK_LEN as u64 * size_of::<Value>() as u64;
pub const BYTE_CHUNK_BYTES: u64 = BYTE_CHUNK_LEN as u64;

#[derive(Default)]
pub(crate) struct Values {
    data: Vec<Value>,
}

impl Values {
    #[inline]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            data: Vec::with_capacity(capacity),
        }
    }

    #[inline]
    pub fn len(&self) -> u32 {
        self.data.len() as u32
    }
    pub fn into_fields(self) -> Box<[Value]> {
        self.data.into_boxed_slice()
    }

    pub fn capacity_bytes(&self) -> u64 {
        Self::allocation_bytes(self.data.capacity() as u64)
    }

    #[inline]
    pub fn allocation_bytes(len: u64) -> u64 {
        len.saturating_mul(size_of::<Value>() as u64)
    }

    pub fn growth(&self, additional: u32) -> u64 {
        let end = self.len() as u64 + u64::from(additional);
        let cap = self.data.capacity() as u64;
        if end <= cap {
            return 0;
        }
        Self::allocation_bytes(end.max(4).max(cap * 2) - cap)
    }

    pub fn grow(&mut self, bytes: u64) -> Result<(), HeapError> {
        let capacity = self.data.capacity() + (bytes / size_of::<Value>() as u64) as usize;
        self.data
            .try_reserve_exact(capacity - self.data.len())
            .map_err(|_| HeapError::AllocationFailure)
    }

    #[inline]
    pub fn owned_chunks(&self) -> u64 {
        u64::from(self.data.capacity() != 0)
    }

    #[inline]
    pub fn get(&self, index: u32) -> Option<Value> {
        self.data.get(index as usize).copied()
    }

    #[allow(dead_code)]
    #[inline]
    pub fn as_slice(&self) -> &[Value] {
        self.data.as_slice()
    }

    #[inline]
    pub fn segment(&self, offset: u32) -> &[Value] {
        let start = offset as usize;
        if start >= self.data.len() {
            return &[];
        }
        let end = (start + VALUE_CHUNK_LEN).min(self.data.len());
        &self.data[start..end]
    }

    #[inline]
    pub fn write_slice(&mut self, offset: u32, input: &[Value]) {
        let start = offset as usize;
        self.data[start..start + input.len()].copy_from_slice(input);
    }

    #[inline]
    pub fn extend_from_slice(&mut self, input: &[Value]) {
        self.data.extend_from_slice(input);
    }

    #[inline]
    pub fn extend_repeated(&mut self, value: Value, count: usize) {
        self.data.resize(self.data.len() + count, value);
    }

    #[inline]
    pub fn set(&mut self, index: u32, value: Value) {
        self.data[index as usize] = value;
    }

    #[inline]
    pub fn push(&mut self, value: Value) {
        self.data.push(value);
    }

    pub fn clear(&mut self) {
        self.data.clear();
    }

    #[inline]
    pub fn pop(&mut self) -> Option<(Value, u64)> {
        let value = self.data.pop()?;
        let released = if self.data.is_empty() {
            Self::allocation_bytes(std::mem::take(&mut self.data).capacity() as u64)
        } else {
            0
        };
        Some((value, released))
    }
}

// The short alternative fits in the spare space of an owned Vec.
const SSO_CAP: usize = 15;

pub(crate) enum Bytes {
    Inline([u8; SSO_CAP], u8),
    Owned(Vec<u8>),
    Shared(Rc<crate::fault::CodeLease>, crate::bytecode::ConstId),
}

impl Default for Bytes {
    fn default() -> Self {
        Self::Inline([0; SSO_CAP], 0)
    }
}

impl Bytes {
    #[inline]
    pub fn len(&self) -> u32 {
        self.as_slice().len() as u32
    }

    pub fn capacity_bytes(&self) -> u64 {
        match self {
            Self::Owned(data) => data.capacity() as u64,
            _ => 0,
        }
    }

    pub fn growth(&self, additional: usize) -> u64 {
        let end = u64::from(self.len()) + additional as u64;
        match self {
            Self::Owned(data) if end > data.capacity() as u64 => {
                let cap = data.capacity() as u64;
                end.max(cap * 2) - cap
            }
            Self::Inline(..) if end > SSO_CAP as u64 => end,
            _ => 0,
        }
    }

    pub fn grow(&mut self, bytes: u64) -> Result<(), HeapError> {
        let mut owned = Vec::new();
        let data = match self {
            Self::Owned(data) => data,
            Self::Inline(..) => &mut owned,
            Self::Shared(..) => unreachable!("immutable code bytes"),
        };
        data.try_reserve_exact(data.capacity() - data.len() + bytes as usize)
            .map_err(|_| HeapError::AllocationFailure)?;
        if let Self::Inline(buf, len) = self {
            owned.extend_from_slice(&buf[..*len as usize]);
            *self = Self::Owned(owned);
        }
        Ok(())
    }

    #[inline]
    pub fn constant(code: Rc<crate::fault::CodeLease>, id: crate::bytecode::ConstId) -> Self {
        Self::Shared(code, id)
    }

    #[inline]
    pub fn owned_chunks(&self) -> u64 {
        matches!(self, Self::Owned(_)) as u64
    }

    #[inline]
    pub fn constant_id(&self) -> Option<crate::bytecode::ConstId> {
        match self {
            Self::Shared(_, id) => Some(*id),
            _ => None,
        }
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        match self {
            Self::Inline(buf, len) => &buf[..*len as usize],
            Self::Owned(v) => v.as_slice(),
            Self::Shared(code, id) => code.constant_bytes(*id).expect("bound byte constant"),
        }
    }

    #[inline]
    pub fn append(&mut self, input: &[u8]) {
        match self {
            Self::Inline(buf, len) => {
                let start = *len as usize;
                buf[start..start + input.len()].copy_from_slice(input);
                *len += input.len() as u8;
            }
            Self::Owned(data) => data.extend_from_slice(input),
            Self::Shared(..) => unreachable!("immutable code bytes"),
        }
    }

    #[inline]
    pub fn read(&self, offset: u32, output: &mut [u8]) -> usize {
        let src = self.as_slice();
        let start = (offset as usize).min(src.len());
        let count = output.len().min(src.len() - start);
        output[..count].copy_from_slice(&src[start..start + count]);
        count
    }

    #[inline]
    pub fn segment(&self, offset: u32) -> &[u8] {
        let src = self.as_slice();
        let start = offset as usize;
        if start >= src.len() {
            return &[];
        }
        let end = (start + BYTE_CHUNK_LEN).min(src.len());
        &src[start..end]
    }

    #[inline]
    pub(crate) fn overwrite(&mut self, offset: u32, input: &[u8]) {
        let start = offset as usize;
        match self {
            Self::Inline(buf, _) => buf[start..start + input.len()].copy_from_slice(input),
            Self::Owned(v) => v[start..start + input.len()].copy_from_slice(input),
            Self::Shared(..) => unreachable!("mutable buffer"),
        }
    }
}

pub(crate) enum Payload {
    BigInt(i64),
    Cell(Box<crate::cell::CellState>),
    Fault(Box<crate::fault::FaultPayload>),
    Values(Values, crate::bytecode::TypeId),
    Instance {
        shape: crate::class::ShapeId,
        state: crate::class::State,
        fields: Box<[Value]>,
    },
    Dict(Box<Dict>),
    Dependencies(Box<crate::dependencies::Dependencies>),
    Bytes(Bytes),
    Empty,
}

impl Payload {
    pub fn capacity_bytes(&self) -> u64 {
        match self {
            Self::Values(v, _) => v.capacity_bytes(),
            Self::Instance { fields, .. } => std::mem::size_of_val(&**fields) as u64,
            Self::Bytes(b) => b.capacity_bytes(),
            Self::Cell(_) => crate::cell::CELL_BYTES,
            Self::Fault(_) => crate::fault::FAULT_NODE_BYTES,
            Self::Dict(d) => {
                size_of::<Dict>() as u64 + d.entry_bytes() + d.index.allocation_size() as u64
            }
            Self::Dependencies(d) => {
                size_of::<crate::dependencies::Dependencies>() as u64
                    + d.values.capacity_bytes()
                    + d.index_reserved
                    + d.ancestor_reserved
            }
            Self::BigInt(_) | Self::Empty => 0,
        }
    }

    #[inline]
    pub fn values(data: Values) -> Self {
        Self::Values(data, crate::bytecode::TypeId(u32::MAX))
    }

    #[inline]
    pub fn array_item(&self) -> Option<crate::bytecode::TypeId> {
        match self {
            Self::Values(_, ty) if ty.0 != u32::MAX => Some(*ty),
            _ => None,
        }
    }

    #[inline]
    pub fn has_edges(&self) -> bool {
        match self {
            Self::Cell(cell) => cell.value.is_some_and(|value| value.reference().is_some()),
            Self::Values(values, _) => values.len() != 0,
            Self::Instance { .. } => true,
            Self::Dict(dict) => !dict.entries.is_empty(),
            Self::Dependencies(dependencies) => dependencies.values.len() != 0,
            Self::Fault(_) => true,
            Self::BigInt(_) | Self::Bytes(_) | Self::Empty => false,
        }
    }

    #[inline]
    pub fn edge_segment(&self, cursor: u32) -> Option<&[Value]> {
        let values = match self {
            Self::Values(values, _) => values,
            Self::Instance { fields, .. } if cursor < fields.len() as u32 => {
                return Some(&fields[cursor as usize..]);
            }
            Self::Dependencies(dependencies) => &dependencies.values,
            _ => return None,
        };
        (cursor < values.len()).then(|| values.segment(cursor))
    }

    #[inline]
    pub fn edge(&self, cursor: u32) -> Option<Value> {
        match self {
            Self::Cell(v) if cursor == 0 => v.value,
            Self::Values(v, _) => v.get(cursor),
            Self::Instance { fields, .. } => fields.get(cursor as usize).copied(),
            Self::Dict(d) => d.edge(cursor),
            Self::Dependencies(d) => d.values.get(cursor),
            Self::Fault(p) => p.edges.get(cursor as usize).copied(),
            _ => None,
        }
    }

    #[inline]
    pub fn len(&self) -> u32 {
        match self {
            Self::Cell(v) => u32::from(v.value.is_some()),
            Self::Values(v, _) => v.len(),
            Self::Instance { fields, .. } => fields.len() as u32,
            Self::Dict(d) => d.len() * 2,
            Self::Dependencies(d) => d.values.len(),
            Self::Fault(_) => 3,
            Self::Bytes(b) => b.len(),
            Self::BigInt(_) | Self::Empty => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_remains_compact_and_contiguous() {
        assert!(
            size_of::<Payload>() <= 32,
            "Payload={}",
            size_of::<Payload>()
        );
        let mut values = Values::default();
        for index in 0..130 {
            values.push(Value::int(index));
        }
        assert_eq!(values.len(), 130);
        assert_eq!(values.as_slice().len(), 130);
        assert_eq!(values.segment(0).len(), VALUE_CHUNK_LEN);
        for index in (0..130).rev() {
            assert_eq!(values.pop().unwrap().0.as_int(), Some(index));
        }
        assert_eq!(values.len(), 0);

        let mut bytes = Bytes::default();
        bytes.append(b"hello ");
        bytes.append(b"world");
        assert_eq!(bytes.as_slice(), b"hello world");
        assert_eq!(bytes.segment(6), b"world");
    }
}
