use aside_host::FromValue;
use aside_vm::{Heap, HeapError, ObjectKind, Value};
use std::sync::Arc;

use super::AdapterError;

/// Keep editor choices and the VM's allocation-free string dispatch in sync.
macro_rules! word_options {
    ($choices:ident, $parse:ident, $vis:vis fn $read:ident -> $ty:ty { $($word:literal => $value:expr),+ $(,)? }) => {
        pub(in crate::aside) const $choices: &[&str] = &[$(match std::str::from_utf8($word) {
            Ok(word) => word,
            Err(_) => panic!("invalid UTF-8 in native option"),
        }),+];

        $vis fn $parse(word: &[u8]) -> Option<$ty> {
            match word {
                $($word => Some($value),)+
                _ => None,
            }
        }

        $vis fn $read(heap: &aside_vm::Heap, value: aside_vm::Value) -> Result<$ty, aside_vm::HeapError> {
            let mut bytes = [0; $crate::aside::text::longest_word($choices)];
            let word = $crate::aside::text::read_word(heap, value, &mut bytes)?;
            $parse(word).ok_or(aside_vm::HeapError::TypeMismatch)
        }
    };
}
pub(super) use word_options;

pub(super) const fn longest_word(choices: &[&str]) -> usize {
    let mut longest = 0;
    let mut index = 0;
    while index < choices.len() {
        let len = choices[index].len();
        if len > longest {
            longest = len;
        }
        index += 1;
    }
    longest
}

pub(super) fn enum_input<T>(
    value: Result<T, HeapError>,
    message: &'static str,
) -> Result<T, AdapterError> {
    value.map_err(|error| match error {
        HeapError::WrongKind | HeapError::TypeMismatch => AdapterError::Input(message),
        error => error.into(),
    })
}

/// Copy a validated fixed-size property through bounded borrowed heap segments.
/// The caller supplies the exact byte length; each segment respects the heap's
/// read limit, including limits smaller than the property itself.
pub(super) fn read_fixed_bytes(
    heap: &Heap,
    value: Value,
    mut output: &mut [u8],
) -> Result<(), aside_vm::HeapError> {
    let mut offset = 0;
    while !output.is_empty() {
        let segment = heap.byte_segment(value, offset)?;
        let count = segment.len().min(output.len());
        if count == 0 {
            return Err(aside_vm::HeapError::OutOfBounds);
        }
        output[..count].copy_from_slice(&segment[..count]);
        output = &mut output[count..];
        offset += count as u32;
    }
    Ok(())
}

/// Borrow the part of the caller's scratch space occupied by a short option.
pub(super) fn read_word<'a>(
    heap: &Heap,
    value: Value,
    scratch: &'a mut [u8],
) -> Result<&'a [u8], HeapError> {
    let info = heap.info(value)?;
    if info.kind != ObjectKind::String || info.len as usize > scratch.len() {
        return Err(HeapError::TypeMismatch);
    }
    let word = &mut scratch[..info.len as usize];
    read_fixed_bytes(heap, value, word)?;
    Ok(word)
}

pub(super) fn optional(heap: &Heap, value: Value) -> Result<Option<String>, AdapterError> {
    (value.tag() != aside_vm::ValueTag::Null)
        .then(|| read_string(heap, value))
        .transpose()
}

/// Use the host's segmented UTF-8 decoder, keeping Reel's argument diagnostics.
pub(super) fn read_string(heap: &Heap, value: Value) -> Result<String, AdapterError> {
    match String::from_value(heap, value) {
        Err(aside_host::Error::Heap(HeapError::TypeMismatch)) => {
            let message = if heap.info(value)?.kind == ObjectKind::String {
                "invalid UTF-8 string"
            } else {
                "expected immutable string"
            };
            Err(AdapterError::Input(message))
        }
        result => result.map_err(Into::into),
    }
}

/// Reuse projected immutable text when the VM bytes still match it.
pub(super) fn read_shared_string(
    heap: &Heap,
    value: Value,
    previous: &Arc<str>,
) -> Result<Arc<str>, AdapterError> {
    if matches_string(heap, value, previous)? {
        Ok(previous.clone())
    } else {
        read_string(heap, value).map(Arc::from)
    }
}

pub(super) fn matches_string(
    heap: &Heap,
    value: Value,
    expected: &str,
) -> Result<bool, AdapterError> {
    let info = heap.info(value)?;
    if info.kind != ObjectKind::String {
        return Err(AdapterError::Input("expected immutable string"));
    }
    Ok(info.len as usize == expected.len() && matches_at(heap, value, 0, expected.as_bytes())?)
}

/// Compare bytes in place, including across physical or VM segment boundaries.
pub(super) fn matches_at(
    heap: &Heap,
    value: Value,
    mut offset: u32,
    mut expected: &[u8],
) -> Result<bool, HeapError> {
    while !expected.is_empty() {
        let bytes = heap.byte_segment(value, offset)?;
        let count = bytes.len().min(expected.len());
        if count == 0 || bytes[..count] != expected[..count] {
            return Ok(false);
        }
        offset += count as u32;
        expected = &expected[count..];
    }
    Ok(true)
}
