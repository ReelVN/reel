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

pub(crate) struct Values {
    data: Vec<Value>,
    pub len: u32,
    // Verified and restored type IDs leave u32::MAX available.
    array_item: crate::bytecode::TypeId,
}

impl Default for Values {
    fn default() -> Self {
        Self {
            data: Vec::new(),
            len: 0,
            array_item: crate::bytecode::TypeId(u32::MAX),
        }
    }
}

impl Values {
    #[inline]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            data: Vec::with_capacity(capacity),
            len: 0,
            array_item: crate::bytecode::TypeId(u32::MAX),
        }
    }

    #[inline]
    pub fn array_item(&self) -> Option<crate::bytecode::TypeId> {
        (self.array_item.0 != u32::MAX).then_some(self.array_item)
    }

    #[inline]
    pub fn set_array_item(&mut self, item: crate::bytecode::TypeId) {
        self.array_item = item;
    }

    #[inline]
    pub fn allocation_bytes(len: u64) -> u64 {
        len.saturating_mul(size_of::<Value>() as u64)
    }

    #[inline]
    pub fn growth_bytes(len: u64, additional: u64) -> u64 {
        Self::allocation_bytes(len.saturating_add(additional)) - Self::allocation_bytes(len)
    }

    pub fn growth(&self, additional: u32) -> u64 {
        let end = self.len as u64 + u64::from(additional);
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
        self.len = self.data.len() as u32;
    }

    #[inline]
    pub fn extend_repeated(&mut self, value: Value, count: usize) {
        self.data.resize(self.data.len() + count, value);
        self.len = self.data.len() as u32;
    }

    #[inline]
    pub fn set(&mut self, index: u32, value: Value) {
        self.data[index as usize] = value;
    }

    #[inline]
    pub fn push(&mut self, value: Value) {
        self.data.push(value);
        self.len = self.data.len() as u32;
    }

    pub fn clear(&mut self) {
        self.data.clear();
        self.len = 0;
    }

    #[inline]
    pub fn pop(&mut self) -> Option<(Value, u64)> {
        let value = self.data.pop()?;
        self.len = self.data.len() as u32;
        let released = if self.data.is_empty() {
            Self::allocation_bytes(std::mem::take(&mut self.data).capacity() as u64)
        } else {
            0
        };
        Some((value, released))
    }
}

const SSO_CAP: usize = 23;

enum ByteStorage {
    Inline([u8; SSO_CAP]),
    Owned(Vec<u8>),
    Shared(Rc<crate::fault::CodeLease>, crate::bytecode::ConstId),
}

pub(crate) struct Bytes {
    storage: ByteStorage,
    pub len: u32,
}

impl Default for Bytes {
    fn default() -> Self {
        Self {
            storage: ByteStorage::Inline([0; SSO_CAP]),
            len: 0,
        }
    }
}

impl Bytes {
    #[inline]
    pub fn growth_bytes(len: u64, additional: u64) -> u64 {
        let new_len = len.saturating_add(additional);
        if new_len <= SSO_CAP as u64 {
            0
        } else if len <= SSO_CAP as u64 {
            new_len
        } else {
            additional
        }
    }

    pub fn growth(&self, additional: usize) -> u64 {
        let end = self.len as u64 + additional as u64;
        match &self.storage {
            ByteStorage::Owned(data) if end > data.capacity() as u64 => {
                let cap = data.capacity() as u64;
                end.max(cap * 2) - cap
            }
            ByteStorage::Inline(_) if end > SSO_CAP as u64 => end,
            _ => 0,
        }
    }

    pub fn grow(&mut self, bytes: u64) -> Result<(), HeapError> {
        let mut owned = Vec::new();
        let data = match &mut self.storage {
            ByteStorage::Owned(data) => data,
            ByteStorage::Inline(_) => &mut owned,
            ByteStorage::Shared(_, _) => unreachable!("immutable code bytes"),
        };
        data.try_reserve_exact(data.capacity() - data.len() + bytes as usize)
            .map_err(|_| HeapError::AllocationFailure)?;
        if let ByteStorage::Inline(buf) = &self.storage {
            owned.extend_from_slice(&buf[..self.len as usize]);
            self.storage = ByteStorage::Owned(owned);
        }
        Ok(())
    }

    #[inline]
    pub fn constant(code: Rc<crate::fault::CodeLease>, id: crate::bytecode::ConstId) -> Self {
        let len = code.constant_bytes(id).expect("bound byte constant").len() as u32;
        Self {
            storage: ByteStorage::Shared(code, id),
            len,
        }
    }

    #[inline]
    pub fn owned_chunks(&self) -> u64 {
        matches!(self.storage, ByteStorage::Owned(_)) as u64
    }

    #[inline]
    pub fn constant_id(&self) -> Option<crate::bytecode::ConstId> {
        match &self.storage {
            ByteStorage::Shared(_, id) => Some(*id),
            _ => None,
        }
    }

    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        match &self.storage {
            ByteStorage::Inline(buf) => &buf[..self.len as usize],
            ByteStorage::Owned(v) => v.as_slice(),
            ByteStorage::Shared(code, id) => code.constant_bytes(*id).expect("bound byte constant"),
        }
    }

    #[inline]
    pub fn append(&mut self, input: &[u8]) {
        let start = self.len as usize;
        let end = start + input.len();
        match &mut self.storage {
            ByteStorage::Inline(buf) => buf[start..end].copy_from_slice(input),
            ByteStorage::Owned(data) => data.extend_from_slice(input),
            ByteStorage::Shared(_, _) => unreachable!("immutable code bytes"),
        }
        self.len = end as u32;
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
        match &mut self.storage {
            ByteStorage::Inline(buf) => buf[start..start + input.len()].copy_from_slice(input),
            ByteStorage::Owned(v) => v[start..start + input.len()].copy_from_slice(input),
            ByteStorage::Shared(_, _) => unreachable!("mutable buffer"),
        }
    }
}

pub(crate) enum Payload {
    Cell(Box<crate::cell::CellState>),
    Fault(Box<crate::fault::FaultPayload>),
    Values(Values),
    Dict(Box<Dict>),
    Dependencies(Box<crate::dependencies::Dependencies>),
    Bytes(Bytes),
    Empty,
}

impl Payload {
    #[inline]
    pub fn has_edges(&self) -> bool {
        match self {
            Self::Cell(cell) => cell
                .value
                .is_some_and(|value| value.tag() == crate::ValueTag::Object),
            Self::Values(values) => values.len != 0,
            Self::Dict(dict) => dict.values.len != 0,
            Self::Dependencies(dependencies) => dependencies.values.len != 0,
            Self::Fault(_) => true,
            Self::Bytes(_) | Self::Empty => false,
        }
    }

    #[inline]
    pub fn edge_segment(&self, cursor: u32) -> Option<&[Value]> {
        let values = match self {
            Self::Values(values) => values,
            Self::Dict(dict) => &dict.values,
            Self::Dependencies(dependencies) => &dependencies.values,
            _ => return None,
        };
        (cursor < values.len).then(|| values.segment(cursor))
    }

    #[inline]
    pub fn edge(&self, cursor: u32) -> Option<Value> {
        match self {
            Self::Cell(v) if cursor == 0 => v.value,
            Self::Values(v) => v.get(cursor),
            Self::Dict(d) => d.values.get(cursor),
            Self::Dependencies(d) => d.values.get(cursor),
            Self::Fault(p) => p.edges.get(cursor as usize).copied(),
            _ => None,
        }
    }

    #[inline]
    pub fn len(&self) -> u32 {
        match self {
            Self::Cell(v) => u32::from(v.value.is_some()),
            Self::Values(v) => v.len,
            Self::Dict(d) => d.values.len,
            Self::Dependencies(d) => d.values.len,
            Self::Fault(_) => 3,
            Self::Bytes(b) => b.len,
            Self::Empty => 0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_remains_compact_and_contiguous() {
        assert!(
            size_of::<Payload>() <= 40,
            "Payload={}",
            size_of::<Payload>()
        );
        let mut values = Values::default();
        for index in 0..130 {
            values.push(Value::int(index));
        }
        assert_eq!(values.len, 130);
        assert_eq!(values.as_slice().len(), 130);
        assert_eq!(values.segment(0).len(), VALUE_CHUNK_LEN);
        for index in (0..130).rev() {
            assert_eq!(values.pop().unwrap().0.as_int(), Some(index));
        }
        assert_eq!(values.len, 0);

        let mut bytes = Bytes::default();
        bytes.append(b"hello ");
        bytes.append(b"world");
        assert_eq!(bytes.as_slice(), b"hello world");
        assert_eq!(bytes.segment(6), b"world");
    }
}
