//! Shared identity and ordering for keyed list rows, pages and tabs.
use aside_vm::{Heap, HeapError, ObjectKind, Value, ValueTag};
use std::cmp::Ordering;

pub(super) mod sort;

// The index stores whole records. Only their leading key is shared.
pub(super) const ENTRY_KEY: u32 = 0;

fn entry_key(heap: &Heap, entry: Value) -> Result<Value, HeapError> {
    heap.sequence_get(entry, ENTRY_KEY)
}

pub(super) fn find(
    heap: &Heap,
    entries: Value,
    key: Value,
    chunk: usize,
) -> Result<Option<Value>, HeapError> {
    let (mut low, mut high) = (0, heap.sequence_len(entries)?);
    while low < high {
        let mid = low + (high - low) / 2;
        let candidate = heap.sequence_get(entries, mid)?;
        match compare(heap, entry_key(heap, candidate)?, key, chunk)? {
            Ordering::Less => low = mid + 1,
            Ordering::Greater => high = mid,
            Ordering::Equal => return Ok(Some(candidate)),
        }
    }
    Ok(None)
}

enum Comparison {
    Known(Ordering),
    Strings {
        common_len: u32,
        length_order: Ordering,
    },
}

// Only distinct strings need a byte comparison. Lookup finishes it in one
// call, while sorting can suspend at any byte under the native work grant.
fn compare_identity(heap: &Heap, a: Value, b: Value) -> Result<Comparison, HeapError> {
    if a.same_bits(b) {
        return Ok(Comparison::Known(Ordering::Equal));
    }
    let order = (a.tag() as u32).cmp(&(b.tag() as u32));
    if order != Ordering::Equal {
        return Ok(Comparison::Known(order));
    }
    let order = match a.tag() {
        ValueTag::Null => Ordering::Equal,
        ValueTag::Bool => a.as_bool().cmp(&b.as_bool()),
        ValueTag::Int => a.as_int().cmp(&b.as_int()),
        ValueTag::Float => {
            let (a, b) = (a.as_float().unwrap(), b.as_float().unwrap());
            if a == b {
                Ordering::Equal
            } else {
                a.total_cmp(&b)
            }
        }
        ValueTag::Object => {
            let left = heap.info(a)?;
            let right = heap.info(b)?;
            match (
                left.kind == ObjectKind::String,
                right.kind == ObjectKind::String,
            ) {
                (true, true) => {
                    return Ok(Comparison::Strings {
                        common_len: left.len.min(right.len),
                        length_order: left.len.cmp(&right.len),
                    });
                }
                (false, false) => heap.handle(a)?.key.cmp(&heap.handle(b)?.key),
                (a_text, b_text) => a_text.cmp(&b_text),
            }
        }
    };
    Ok(Comparison::Known(order))
}

/// Scalars retain their type, strings compare by content and other objects by
/// identity. Opaque engine IDs and author-owned records need no surrogate key.
pub(super) fn compare(
    heap: &Heap,
    a: Value,
    b: Value,
    chunk: usize,
) -> Result<Ordering, HeapError> {
    let (common_len, length_order) = match compare_identity(heap, a, b)? {
        Comparison::Known(order) => return Ok(order),
        Comparison::Strings {
            common_len,
            length_order,
        } => (common_len, length_order),
    };
    let mut offset = 0;
    let (mut left, mut right) = ([0; 256], [0; 256]);
    while offset < common_len {
        let count = ((common_len - offset) as usize).min(chunk).min(left.len());
        heap.read_bytes(a, offset, &mut left[..count])?;
        heap.read_bytes(b, offset, &mut right[..count])?;
        match left[..count].cmp(&right[..count]) {
            Ordering::Equal => offset += count as u32,
            order => return Ok(order),
        }
    }
    Ok(length_order)
}
