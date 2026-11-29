//! Audio startup observation shares the existing media cue queue and wait adapter.
use super::*;

pub(super) fn is_start_cue(heap: &Heap, value: Value) -> bool {
    heap.host_payload(value, Slot::Tag as u32)
        .ok()
        .and_then(Value::as_int)
        == Some(START_CUE_TAG)
}

pub(super) fn observe(
    heap: &mut Heap,
    value: Value,
    backend: &dyn MediaBackend,
    id: MediaId,
) -> Result<bool, AdapterError> {
    if heap.host_payload(value, Slot::Started as u32)?.as_bool() == Some(false)
        && backend.started(id) == Ok(true)
    {
        heap.set_host_payload(value, Slot::Started as u32, Value::bool(true))?;
        return Ok(true);
    }
    Ok(false)
}

pub(super) fn validate(vm: &mut SessionVm, value: Value) -> Result<(), AdapterError> {
    let flag = vm.vm.heap().host_payload(value, Slot::Started as u32)?;
    if flag.as_bool().is_none() {
        return Err(AdapterError::Input(
            "startup cues currently require audio playback",
        ));
    }
    if flag.as_bool() == Some(false)
        && vm.vm.heap().host_payload(value, Slot::Result as u32)?.tag() == ValueTag::Null
    {
        let id = MediaId(
            vm.vm
                .heap()
                .host_payload(value, Slot::Id as u32)?
                .as_int()
                .unwrap() as u64,
        );
        // Maintenance may have collected a terminal before the VM publishes
        // it at the next reactive sample. The cue will settle at that boundary.
        if vm
            .media
            .live
            .iter()
            .any(|live| live.id == id && live.result.is_some())
        {
            return Ok(());
        }
        let backend = vm
            .media
            .backend
            .as_ref()
            .ok_or(AdapterError::Input("media backend missing"))?;
        // Explicit use must diagnose unsupported custom hosts. Ordinary playback
        // keeps working on hosts which do not implement this optional observation.
        let accepted = backend
            .started(id)
            .map_err(|error| AdapterError::Asset(error.into()))?;
        if accepted {
            vm.vm
                .heap_mut()
                .set_host_payload(value, Slot::Started as u32, Value::bool(true))?;
        }
    }
    Ok(())
}

pub(super) fn settle(heap: &mut Heap, cue: Value) -> Result<bool, AdapterError> {
    if response(heap, cue)?.is_some() {
        return Ok(true);
    }
    let owner = heap.host_payload(cue, Slot::Owner as u32)?;
    let source = heap.host_payload(cue, Slot::Id as u32)?;
    let started = heap
        .host_payload(source, Slot::Started as u32)?
        .as_bool()
        .ok_or(AdapterError::Input("startup cue source is not audio"))?;
    let retired = !super::super::scopes::owner_live(heap, owner);
    if !started
        && !retired
        && heap.host_payload(source, Slot::Result as u32)?.tag() == ValueTag::Null
    {
        return Ok(false);
    }
    // Once the producer's accepted start was observed, observer retirement
    // cannot rewrite that fact. Retirement only settles an unstarted wait false.
    heap.set_host_payload(cue, Slot::Result as u32, Value::bool(started))?;
    heap.set_host_payload(cue, Slot::Error as u32, Value::int(0))?;
    heap.set_host_payload(cue, Slot::Id as u32, Value::NULL)?;
    heap.set_host_payload(cue, Slot::Owner as u32, Value::NULL)?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_started_observed_latch_wins_retirement_before_cue_settlement() {
        for accepted in [false, true] {
            let mut heap = Heap::new(aside_vm::SessionEpoch(1), Default::default()).unwrap();
            let fields = heap.alloc_table().unwrap();
            let owner = heap.alloc_host(fields, &[], None).unwrap();
            let fields = heap.alloc_table().unwrap();
            let source = heap
                .alloc_host(
                    fields,
                    &[
                        Value::int(TAG),
                        Value::NULL,
                        Value::NULL,
                        Value::int(0),
                        Value::NULL,
                        Value::NULL,
                        Value::NULL,
                        Value::NULL,
                        Value::bool(accepted),
                    ],
                    None,
                )
                .unwrap();
            let fields = heap.alloc_table().unwrap();
            let cue = heap
                .alloc_host(
                    fields,
                    &[
                        Value::int(START_CUE_TAG),
                        source,
                        Value::NULL,
                        Value::int(0),
                        Value::float(0.),
                        Value::NULL,
                        owner,
                    ],
                    None,
                )
                .unwrap();
            heap.retire_host(owner).unwrap();
            assert!(settle(&mut heap, cue).unwrap());
            assert_eq!(
                heap.host_payload(cue, Slot::Result as u32)
                    .unwrap()
                    .as_bool(),
                Some(accepted)
            );
            assert!(settle(&mut heap, cue).unwrap());
            assert_eq!(
                heap.host_payload(cue, Slot::Result as u32)
                    .unwrap()
                    .as_bool(),
                Some(accepted)
            );
        }
    }
}
