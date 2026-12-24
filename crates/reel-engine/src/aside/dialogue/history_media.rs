use crate::{
    aside::{AdapterError, text},
    reading::{HistoryMedia, PortraitValue},
};
use aside_vm::{Heap, ObjectKind, Value, ValueTag};
use std::sync::Arc;

const PORTRAIT_ITEMS: usize = 256;
const PORTRAIT_DEPTH: usize = 8;
const PORTRAIT_TEXT_BYTES: usize = 8192;

pub(in crate::aside) fn read(
    heap: &Heap,
    portrait: Value,
    voices: &super::voice::VoiceRequests,
) -> Result<Option<Arc<HistoryMedia>>, AdapterError> {
    if portrait.tag() == ValueTag::Null && voices.is_empty() {
        return Ok(None);
    }
    Ok(Some(Arc::new(HistoryMedia {
        voices: voices.iter().map(|voice| voice.source.clone()).collect(),
        portrait: if portrait.tag() == ValueTag::Null {
            Box::default()
        } else {
            read_data(heap, portrait)?
        },
        notes: Vec::new(),
    })))
}

pub(in crate::aside) fn read_data(
    heap: &Heap,
    value: Value,
) -> Result<Box<[PortraitValue]>, AdapterError> {
    let mut items = Vec::new();
    let mut text_left = PORTRAIT_TEXT_BYTES;
    collect(heap, value, 0, &mut text_left, &mut items)?;
    Ok(items.into_boxed_slice())
}

fn collect(
    heap: &Heap,
    value: Value,
    depth: usize,
    text_left: &mut usize,
    items: &mut Vec<PortraitValue>,
) -> Result<(), AdapterError> {
    if depth == PORTRAIT_DEPTH || items.len() == PORTRAIT_ITEMS {
        return Err(AdapterError::Input(
            "history portrait exceeds its data limit",
        ));
    }
    let item = match value.tag() {
        ValueTag::Null => PortraitValue::Null,
        ValueTag::Bool => PortraitValue::Bool(value.as_bool().unwrap()),
        ValueTag::Int => PortraitValue::Int(
            heap.as_int(value)
                .ok_or(aside_vm::HeapError::InvalidHandle)?,
        ),
        ValueTag::Float => PortraitValue::Float(value.as_float().unwrap()),
        ValueTag::Object => {
            let info = heap.info(value)?;
            match info.kind {
                ObjectKind::String => {
                    *text_left =
                        text_left
                            .checked_sub(info.len as usize)
                            .ok_or(AdapterError::Input(
                                "history portrait exceeds its text limit",
                            ))?;
                    PortraitValue::Text(text::read_string(heap, value)?)
                }
                ObjectKind::Array => {
                    let len = heap.sequence_len(value)?;
                    items.push(PortraitValue::Array(len));
                    for index in 0..len {
                        collect(
                            heap,
                            heap.sequence_get(value, index)?,
                            depth + 1,
                            text_left,
                            items,
                        )?;
                    }
                    return Ok(());
                }
                ObjectKind::Dict => {
                    let len = heap.dict_len(value)?;
                    items.push(PortraitValue::Dict(len));
                    for index in 0..len {
                        let (key, value) = heap.dict_entry(value, index)?;
                        if !heap
                            .info(key)
                            .is_ok_and(|info| info.kind == ObjectKind::String)
                        {
                            return Err(AdapterError::Input(
                                "history portrait keys must be strings",
                            ));
                        }
                        collect(heap, key, depth + 1, text_left, items)?;
                        collect(heap, value, depth + 1, text_left, items)?;
                    }
                    return Ok(());
                }
                _ => return Err(AdapterError::Input("history portrait requires plain data")),
            }
        }
    };
    items.push(item);
    Ok(())
}

pub(in crate::aside) fn portrait(
    heap: &mut Heap,
    media: Option<&HistoryMedia>,
) -> Result<Value, AdapterError> {
    let Some(media) = media.filter(|media| !media.portrait.is_empty()) else {
        return Ok(Value::NULL);
    };
    project_data(heap, &media.portrait)
}

pub(in crate::aside) fn project_data(
    heap: &mut Heap,
    data: &[PortraitValue],
) -> Result<Value, AdapterError> {
    let mut cursor = data.iter();
    let value = project(heap, &mut cursor, 0)?;
    if cursor.next().is_some() {
        return Err(AdapterError::Input("invalid saved history portrait"));
    }
    Ok(value)
}

fn project(
    heap: &mut Heap,
    items: &mut std::slice::Iter<'_, PortraitValue>,
    depth: usize,
) -> Result<Value, AdapterError> {
    let invalid = AdapterError::Input("invalid saved history portrait");
    if depth == PORTRAIT_DEPTH {
        return Err(invalid);
    }
    Ok(match items.next().ok_or(invalid)? {
        PortraitValue::Null => Value::NULL,
        PortraitValue::Bool(value) => Value::bool(*value),
        PortraitValue::Int(value) => heap.int(*value)?,
        PortraitValue::Float(value) => Value::float(*value),
        PortraitValue::Text(value) => heap.alloc_string(value)?,
        PortraitValue::Array(len) => {
            let array = heap.alloc_array(&[])?;
            for _ in 0..*len {
                let value = project(heap, items, depth + 1)?;
                heap.array_push(array, value)?;
            }
            heap.observe_readonly_collection(array)?;
            array
        }
        PortraitValue::Dict(len) => {
            let dict = heap.alloc_dict()?;
            for index in 0..*len {
                let Some(PortraitValue::Text(key)) = items.next() else {
                    return Err(AdapterError::Input("invalid saved history portrait key"));
                };
                let key = heap.alloc_string(key)?;
                let value = project(heap, items, depth + 1)?;
                heap.dict_store(dict, index, key, value)?;
            }
            heap.observe_readonly_collection(dict)?;
            dict
        }
    })
}
