//! Bounded, paint-only opacity ranges in the text's plain UTF-8 coordinates.
use super::*;
use reel_ui::core::RevealFadeRange;

const MAX_RANGES: u32 = 32;

fn range(heap: &Heap, value: Value) -> Result<RevealFadeRange, AdapterError> {
    if heap.dict_len(value)? != 4 {
        return Err(AdapterError::Input(
            "reveal_fades records require from, to, progress and step",
        ));
    }
    let mut fields = [Value::NULL; 4];
    let mut present = [false; 4];
    for index in 0..4 {
        let (key, value) = heap.dict_entry(value, index)?;
        let info = heap.info(key)?;
        if info.kind != ObjectKind::String || info.len > 8 {
            return Err(AdapterError::Input("unknown reveal_fades record field"));
        }
        let mut bytes = [0; 8];
        text::read_fixed_bytes(heap, key, &mut bytes[..info.len as usize])?;
        let field = match &bytes[..info.len as usize] {
            b"from" => 0,
            b"to" => 1,
            b"progress" => 2,
            b"step" => 3,
            _ => return Err(AdapterError::Input("unknown reveal_fades record field")),
        };
        fields[field] = value;
        present[field] = true;
    }
    if !present.into_iter().all(|field| field) {
        return Err(AdapterError::Input("missing reveal_fades record field"));
    }
    let byte_index = |value: Value| {
        value
            .as_int()
            .and_then(|index| usize::try_from(index).ok())
            .ok_or(AdapterError::Input(
                "reveal_fades bounds must be nonnegative byte indices",
            ))
    };
    let from = byte_index(fields[0])?;
    let to = byte_index(fields[1])?;
    if to < from {
        return Err(AdapterError::Input("reveal_fades requires from <= to"));
    }
    Ok(RevealFadeRange {
        from,
        to,
        progress: number(heap, fields[2])?,
        step: nonnegative(heap, fields[3])?,
    })
}

fn count(heap: &Heap, value: Value) -> Result<u32, AdapterError> {
    if value.tag() == ValueTag::Null {
        return Ok(0);
    }
    if heap.info(value)?.kind != ObjectKind::Array {
        return Err(AdapterError::Input("reveal_fades must be an array or null"));
    }
    let count = heap.sequence_len(value)?;
    if count > MAX_RANGES {
        return Err(AdapterError::Input(
            "reveal_fades supports at most 32 ranges",
        ));
    }
    Ok(count)
}

pub(super) fn validate(heap: &Heap, value: Value) -> Result<(), HeapError> {
    validation((|| {
        for index in 0..count(heap, value)? {
            range(heap, heap.sequence_get(value, index)?)?;
        }
        Ok(())
    })())
}

pub(super) fn project(
    heap: &Heap,
    value: Value,
    previous: Option<&Arc<[RevealFadeRange]>>,
) -> Result<Arc<[RevealFadeRange]>, AdapterError> {
    let count = count(heap, value)?;
    if count == 0 {
        return Ok(Arc::default());
    }
    let mut ranges = [RevealFadeRange {
        from: 0,
        to: 0,
        progress: 0.,
        step: 0.,
    }; MAX_RANGES as usize];
    for index in 0..count {
        ranges[index as usize] = range(heap, heap.sequence_get(value, index)?)?;
    }
    let ranges = &ranges[..count as usize];
    Ok(
        if let Some(previous) = previous.filter(|old| old.as_ref() == ranges) {
            previous.clone()
        } else {
            Arc::from(ranges)
        },
    )
}

pub(super) fn validate_text(text: &str, ranges: &[RevealFadeRange]) -> Result<(), AdapterError> {
    for range in ranges {
        if range.to > text.len()
            || !text.is_char_boundary(range.from)
            || !text.is_char_boundary(range.to)
        {
            return Err(AdapterError::Input(
                "reveal_fades bounds must be UTF-8 byte boundaries within the plain text",
            ));
        }
    }
    Ok(())
}
