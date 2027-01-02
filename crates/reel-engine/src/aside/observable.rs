//! Shared read-only observable records and collections for author services.
use super::AdapterError;

use aside_vm::{Heap, HeapError, RootHandle, RootKind, RootOwner, RootToken, PropertyId, Value};
use hashbrown::HashMap;

/// Static field names are shared by live records, without keeping retired
/// records or their schemas alive. Restore starts a fresh weak cache.
#[derive(Clone, Default)]
pub(super) struct SchemaKeys(HashMap<&'static str, RootHandle>);

impl SchemaKeys {
    pub fn key(&mut self, heap: &mut Heap, name: &'static str) -> Result<Value, HeapError> {
        if let Some(&handle) = self.0.get(name)
            && let Ok(value) = heap.import_handle(handle)
        {
            return Ok(value);
        }
        let value = heap.alloc_string(name)?;
        self.0.insert(name, heap.handle(value)?);
        Ok(value)
    }

    pub fn record(
        &mut self,
        heap: &mut Heap,
        fields: &[(&'static str, Value)],
        payload: &[Value],
    ) -> Result<Value, AdapterError> {
        record_with_keys(heap, fields, payload, |heap, name| self.key(heap, name))
    }
}

/// Invalidate derived reads of a host value that has no VM payload of its own.
pub(super) fn changed(heap: &mut Heap, root: Option<RootToken>) -> Result<(), AdapterError> {
    if let Some(root) = root {
        let host = heap.root_value(root)?;
        let old = heap
            .host_property(PropertyId { host, field: 0 })?
            .as_bool()
            .unwrap();
        publish(heap, host, 0, Value::bool(!old))?;
    }
    Ok(())
}

pub(super) fn observe(
    heap: &mut Heap,
    owner: RootOwner,
    revision: &mut Option<RootToken>,
) -> Result<(), AdapterError> {
    let host = if let Some(root) = *revision {
        heap.root_value(root)?
    } else {
        let host = record(heap, &[("revision", Value::bool(false))], &[])?;
        *revision = Some(heap.add_root(owner, RootKind::Host, host)?);
        host
    };
    Ok(heap.observe_read(host, Some(0))?)
}

pub(super) fn record(
    heap: &mut Heap,
    fields: &[(&'static str, Value)],
    payload: &[Value],
) -> Result<Value, AdapterError> {
    record_with_keys(heap, fields, payload, |heap, name| heap.alloc_string(name))
}

fn record_with_keys(
    heap: &mut Heap,
    fields: &[(&'static str, Value)],
    payload: &[Value],
    mut key: impl FnMut(&mut Heap, &'static str) -> Result<Value, HeapError>,
) -> Result<Value, AdapterError> {
    let dict = heap.alloc_dict()?;
    for (i, &(name, value)) in fields.iter().enumerate() {
        let key = key(heap, name)?;
        heap.dict_store(dict, i as u32, key, value)?;
    }
    let value = heap.alloc_host(dict, payload, None)?;
    heap.observe_host_properties(value, 0, fields.len() as u32)?;
    Ok(value)
}
pub(super) fn array(heap: &mut Heap) -> Result<Value, AdapterError> {
    let value = heap.alloc_array(&[])?;
    heap.observe_readonly_collection(value)?;
    Ok(value)
}
pub(super) fn publish(
    heap: &mut Heap,
    host: Value,
    field: u32,
    value: Value,
) -> Result<(), AdapterError> {
    let property = PropertyId { host, field };
    if !heap.host_property(property)?.same_bits(value) {
        heap.publish_host_property(property, value)?;
    }
    Ok(())
}
