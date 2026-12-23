//! Named fields on observable model dicts. A position follows dict order;
//! a property holds its stable field ID even if an earlier entry is removed.
use super::{AdapterError, text};
use arrayvec::ArrayString;
use aside_vm::{Heap, ObjectKind, Value};

// Motion construction and warp projection resolve channel names synchronously.
// Bound both the dict scan and each comparison, independently of VM read chunks.
const MAX_POSE_FIELDS: u32 = 64;
const MAX_NAME_BYTES: usize = 64;
pub(super) type PoseName = ArrayString<MAX_NAME_BYTES>;

pub(super) fn is_pose(heap: &Heap, value: Value) -> Result<bool, AdapterError> {
    if !heap.is_model_dict(value)? {
        return Ok(false);
    }
    if heap.dict_len(value)? > MAX_POSE_FIELDS {
        return Err(AdapterError::Input("pose model accepts at most 64 fields"));
    }
    Ok(true)
}

pub(super) fn pose_name(heap: &Heap, key: Value) -> Result<PoseName, AdapterError> {
    let info = heap.info(key)?;
    if info.kind != ObjectKind::String || !(1..=MAX_NAME_BYTES).contains(&(info.len as usize)) {
        return Err(AdapterError::Input(
            "pose field names require 1..64 UTF-8 bytes",
        ));
    }
    let mut bytes = [0; MAX_NAME_BYTES];
    let name = &mut bytes[..info.len as usize];
    text::read_fixed_bytes(heap, key, name)?;
    let name =
        std::str::from_utf8(name).map_err(|_| AdapterError::Input("invalid UTF-8 string"))?;
    Ok(PoseName::from(name).expect("validated pose name length"))
}

/// Ordinary restored models may use longer names and larger dicts. Only
/// pose construction and warp projection apply the synchronous pose limits.
pub(super) fn entry(
    heap: &Heap,
    model: Value,
    name: &str,
) -> Result<Option<(u32, Value)>, AdapterError> {
    let dict = heap.dict_read(model)?;
    for position in 0..dict.len() {
        let (key, value) = dict.entry(position)?;
        if heap
            .info(key)
            .is_ok_and(|info| info.kind == ObjectKind::String)
            && text::matches_string(heap, key, name)?
        {
            return Ok(Some((position, value)));
        }
    }
    Ok(None)
}

pub(super) fn field(heap: &Heap, model: Value, name: &str) -> Result<u32, AdapterError> {
    let (position, _) =
        entry(heap, model, name)?.ok_or(AdapterError::Input("unknown model field"))?;
    Ok(heap.model_field(model, position)?)
}
