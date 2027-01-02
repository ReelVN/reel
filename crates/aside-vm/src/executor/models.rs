//! Resumable data graph copying, owned by the calling native activation.
use super::*;
use crate::class::State;
use std::collections::HashMap;

#[derive(Clone, Copy)]
struct CopyObject {
    source: Value,
    target: Value,
    kind: ObjectKind,
    version: u64,
    index: u32,
}

pub(super) struct ModelCopy {
    pub(super) frame: FrameId,
    roots: Value,
    result: Value,
    objects: Vec<CopyObject>,
    identities: HashMap<crate::RootHandle, usize>,
    cursor: usize,
    validating: bool,
    charge: u64,
    usage: HeapBudgetUsage,
}

impl Drop for ModelCopy {
    fn drop(&mut self) {
        drop(std::mem::take(&mut self.objects));
        drop(std::mem::take(&mut self.identities));
        self.usage.refund(self.charge);
    }
}

pub(super) struct ModelCopySnapshot {
    frame: FrameId,
    roots: Value,
    result: Value,
    objects: Vec<CopyObject>,
    identities: HashMap<crate::RootHandle, usize>,
    cursor: usize,
    validating: bool,
}

impl ModelCopySnapshot {
    pub(super) fn retained_bytes(&self) -> u64 {
        (size_of::<Self>()
            + self.objects.len() * size_of::<CopyObject>()
            + self.identities.len() * size_of::<(crate::RootHandle, usize)>()) as u64
    }

    pub(super) fn required_bytes(&self) -> u64 {
        (self.objects.len() * size_of::<CopyObject>()
            + 2 * (self.identities.len() + 1) * (size_of::<(crate::RootHandle, usize)>() + 1)
            + 64) as u64
    }

    pub(super) fn restore(&self, usage: &HeapBudgetUsage) -> Result<ModelCopy, HeapError> {
        let mut objects = Vec::new();
        objects
            .try_reserve_exact(self.objects.len())
            .map_err(|_| HeapError::AllocationFailure)?;
        objects.extend_from_slice(&self.objects);
        let mut identities = HashMap::new();
        identities
            .try_reserve(self.identities.len())
            .map_err(|_| HeapError::AllocationFailure)?;
        for (&k, &v) in &self.identities {
            identities.insert(k, v);
        }
        let charge = (objects.capacity() * size_of::<CopyObject>()
            + 2 * (identities.capacity() + 1) * (size_of::<(crate::RootHandle, usize)>() + 1)
            + 64) as u64;
        usage.ensure(charge)?;
        usage.charge(charge);
        Ok(ModelCopy {
            frame: self.frame,
            roots: self.roots,
            result: self.result,
            objects,
            identities,
            cursor: self.cursor,
            validating: self.validating,
            charge,
            usage: usage.clone(),
        })
    }
}

impl ModelCopy {
    pub(super) fn snapshot(&self) -> ModelCopySnapshot {
        ModelCopySnapshot {
            frame: self.frame,
            roots: self.roots,
            result: self.result,
            objects: self.objects.clone(),
            identities: self.identities.clone(),
            cursor: self.cursor,
            validating: self.validating,
        }
    }

    pub(super) fn charged_bytes(&self) -> u64 {
        self.charge
    }

    fn new(heap: &mut Heap, frame: FrameId, defaults: Value) -> Result<Self, HeapError> {
        let mut copy = Self {
            frame,
            roots: heap.alloc_array(&[])?,
            result: Value::NULL,
            objects: Vec::new(),
            identities: HashMap::new(),
            cursor: 0,
            validating: false,
            charge: 0,
            usage: heap.usage.clone(),
        };
        copy.result = copy.copy_value(heap, defaults)?;
        Ok(copy)
    }

    fn reserve(&mut self) -> Result<(), HeapError> {
        if self.objects.len() < self.objects.capacity()
            && self.identities.len() < self.identities.capacity()
        {
            return Ok(());
        }
        let count = (self.objects.len() * 2).max(8);
        // Include both the old and replacement hash allocation during growth.
        let stride = size_of::<CopyObject>() + 4 * size_of::<(crate::RootHandle, usize)>() + 32;
        self.usage.ensure((count * stride + 64) as u64)?;
        self.objects
            .try_reserve_exact(count - self.objects.len())
            .map_err(|_| HeapError::AllocationFailure)?;
        let map_result = self.identities.try_reserve(count - self.identities.len());
        // std's hash table load factor and control bytes fit within two slots per entry.
        let charge = (self.objects.capacity() * size_of::<CopyObject>()
            + 2 * (self.identities.capacity() + 1) * (size_of::<(crate::RootHandle, usize)>() + 1)
            + 64) as u64;
        self.usage.charge(charge - self.charge);
        self.charge = charge;
        map_result.map_err(|_| HeapError::AllocationFailure)
    }

    fn copy_value(&mut self, heap: &mut Heap, value: Value) -> Result<Value, HeapError> {
        if value.tag() != crate::ValueTag::Object {
            return Ok(value);
        }
        let info = heap.info(value)?;
        if matches!(info.kind, ObjectKind::String | ObjectKind::Bytes) {
            return Ok(value);
        }
        if info.kind == ObjectKind::Host && heap.is_immutable_host(value)? {
            return Ok(value);
        }
        let identity = heap.handle(value)?;
        if let Some(&index) = self.identities.get(&identity) {
            return Ok(self.objects[index].target);
        }
        self.reserve()?;
        let target = match info.kind {
            ObjectKind::Dict => heap.alloc_dict()?,
            ObjectKind::Array | ObjectKind::Tuple => heap.alloc_array_like(value)?,
            ObjectKind::TextBuffer => heap.alloc_text_buffer("")?,
            ObjectKind::ByteBuffer => heap.alloc_byte_buffer(&[])?,
            ObjectKind::Instance => {
                let (class, count) = heap.instance_data(value)?;
                heap.alloc_instance(class, count, State::Ready)?
            }
            ObjectKind::Cell => {
                let cell = heap.cell_info(value)?;
                if !cell.initialized {
                    return Err(HeapError::UninitializedCell);
                }
                heap.alloc_language_cell(cell.contract)?
            }
            _ => return Err(HeapError::WrongKind),
        };
        heap.array_push(self.roots, value)?;
        heap.array_push(self.roots, target)?;
        self.identities.insert(identity, self.objects.len());
        self.objects.push(CopyObject {
            source: value,
            target,
            kind: info.kind,
            version: info.content_version,
            index: 0,
        });
        Ok(target)
    }

    fn step(&mut self, heap: &mut Heap) -> Result<bool, HeapError> {
        if self.cursor == self.objects.len() {
            if self.validating {
                return Ok(true);
            }
            self.validating = true;
            self.cursor = 0;
            return Ok(false);
        }
        let mut item = self.objects[self.cursor];
        let info = heap.info(item.source)?;
        if info.content_version != item.version {
            return Err(HeapError::ConcurrentModification);
        }
        if self.validating {
            heap.observe_model_object(item.target)?;
            self.cursor += 1;
            return Ok(false);
        }
        let len = if item.kind == ObjectKind::Cell {
            1
        } else {
            info.len
        };
        if item.index == len {
            if item.kind == ObjectKind::Tuple {
                heap.seal_tuple(item.target)?;
            }
            self.cursor += 1;
            return Ok(false);
        }
        match item.kind {
            ObjectKind::Instance => {
                let value =
                    self.copy_value(heap, heap.instance_field_value(item.source, item.index)?)?;
                heap.store_instance_field_value(item.target, item.index, value)?;
                item.index += 1;
            }
            ObjectKind::Cell => {
                let value = self.copy_value(heap, heap.cell_read(item.source)?)?;
                heap.cell_initialize(item.target, value)?;
                item.index += 1;
            }
            ObjectKind::Dict => {
                let (key, value) = heap.dict_entry(item.source, item.index)?;
                let key = self.copy_value(heap, key)?;
                let value = self.copy_value(heap, value)?;
                heap.dict_store(item.target, item.index, key, value)?;
                item.index += 1;
            }
            ObjectKind::Array | ObjectKind::Tuple => {
                let value = heap.sequence_get(item.source, item.index)?;
                let value = self.copy_value(heap, value)?;
                heap.array_push(item.target, value)?;
                item.index += 1;
            }
            ObjectKind::TextBuffer | ObjectKind::ByteBuffer => {
                let mut bytes = [0; crate::BYTE_CHUNK_LEN];
                let segment = heap.byte_segment(item.source, item.index)?;
                let len = segment.len().min(bytes.len());
                bytes[..len].copy_from_slice(&segment[..len]);
                heap.append_buffer(item.target, &bytes[..len], item.kind)?;
                item.index += len as u32;
            }
            _ => unreachable!("copy_value admits data objects"),
        }
        self.objects[self.cursor] = item;
        Ok(false)
    }
}

impl Vm {
    /// Implement a native `model(defaults)` using its existing NativeFrame and
    /// continuation roots. `work` bounds copied edges/chunks and validation steps.
    /// The host keeps this synchronous task selected until completion (GC may run).
    /// Cancellation releases both roots and the charged identity map with the frame.
    pub fn respond_model(&mut self, ticket: HostTicket, work: u32) -> Result<u32, VmError> {
        self.select_task(ticket.task)?;
        let native = self.ticket(ticket)?;
        let result = (|| -> Result<(u32, bool), HeapError> {
            if matches!(ticket.input, NativeInput::Entry) {
                let defaults = native.bound.read_from(&self.active.stack, 0)?;
                self.active.model_copy = Some(ModelCopy::new(&mut self.heap, native.id, defaults)?);
            }
            let copy = self
                .active
                .model_copy
                .as_mut()
                .ok_or(HeapError::WrongKind)?;
            let mut used = 0;
            while used < work {
                used += 1;
                if copy.step(&mut self.heap)? {
                    return Ok((used, true));
                }
            }
            Ok((used, false))
        })();
        match result {
            Ok((used, complete)) => {
                let copy = self.active.model_copy.as_ref().unwrap();
                let value = copy.result;
                let roots = copy.roots;
                if complete {
                    self.respond(ticket, HostResponse::Ready(value))?;
                    self.active.model_copy = None;
                } else {
                    self.respond(
                        ticket,
                        HostResponse::Continue(Continuation {
                            version: 1,
                            stage: 0,
                            values: &[roots],
                            faults: FaultRetention::Preserve,
                        }),
                    )?;
                }
                Ok(used)
            }
            Err(error) => {
                self.active.model_copy = None;
                self.respond_language_error(ticket, heap_fault(error), Value::NULL)?;
                Ok(work)
            }
        }
    }
}
