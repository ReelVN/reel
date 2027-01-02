//! Lazy literal materialization. The weak cache never participates in tracing;
//! all builders and parent cursors are ordinary rooted values.
use super::*;
use slotmap::Key;
#[cfg(test)]
mod tests;

#[derive(Clone, Copy)]
pub(super) struct ConstantWork {
    pub dest: Reg,
    pub id: ConstId,
    pub index: u32,
}

pub(super) enum ConstantStep {
    Blocked,
    Pending,
    Ready(Value),
    Fault(FaultKind),
}

/// Constant admission and execution share one weak-cache resolution. A plan
/// stays within its current VM step, which cannot run the collector.
pub(super) enum ConstantLoad {
    Ready(Value),
    BigInt(i64),
    Bytes(ConstId, ObjectKind),
    Text(ConstId, u32, u32),
    Loaded(ConstId, Result<String, HeapError>),
    Tuple(ConstId),
}

impl ConstantLoad {
    pub(super) fn allocation_bytes(&self, heap: &Heap) -> u64 {
        heap.object_allocation_bytes(self.objects()) + self.payload()
    }

    fn payload(&self) -> u64 {
        if let Self::Text(_, _, len) = self {
            u64::from(*len)
        } else {
            0
        }
    }

    // Fetch before committing either half of a table entry or advancing any cursor.
    pub(super) fn fetch(self, vm: &Vm) -> Result<Self, VmError> {
        if let Self::Text(id, offset, len) = self {
            let text = match vm.heap.ensure_bytes(u64::from(len)) {
                Ok(()) => Ok(vm.program.read_text(offset, len).map_err(VmError::Source)?),
                Err(error) => Err(error),
            };
            return Ok(Self::Loaded(id, text));
        }
        Ok(self)
    }

    fn objects(&self) -> usize {
        match self {
            Self::Ready(_) => 0,
            Self::BigInt(_) | Self::Bytes(..) | Self::Text(..) | Self::Loaded(..) => 1,
            Self::Tuple(_) => 2,
        }
    }
}

pub(super) fn scalar_constant(constant: &Const) -> Option<Value> {
    Some(match constant {
        Const::Null => Value::NULL,
        Const::Bool(value) => Value::bool(*value),
        Const::Int(value) => Value::try_int(*value)?,
        Const::FloatBits(bits) => Value::float(f64::from_bits(*bits)),
        _ => return None,
    })
}

impl Vm {
    pub(super) fn plan_constant(&self, id: ConstId) -> ConstantLoad {
        let constant = &self.program.package().constants[id.index()];
        if let Some(value) = scalar_constant(constant) {
            return ConstantLoad::Ready(value);
        }
        let (slot, missing) = match constant {
            Const::Int(value) => return ConstantLoad::BigInt(*value),
            Const::Text { offset, len } => (id.byte_slot(), ConstantLoad::Text(id, *offset, *len)),
            Const::Utf8(_) => (id.byte_slot(), ConstantLoad::Bytes(id, ObjectKind::String)),
            Const::Bytes(_) => (id.byte_slot(), ConstantLoad::Bytes(id, ObjectKind::Bytes)),
            Const::Tuple(_) => (self.program.tuple_slot(id), ConstantLoad::Tuple(id)),
            _ => unreachable!("immediate constants return above"),
        };
        // Object lookup checks both generation and liveness after the GC cutoff.
        let Some((cached, key)) = self.constant_cache.data[slot] else {
            return missing;
        };
        if cached != id || self.heap.object(key).is_err() {
            return missing;
        }
        ConstantLoad::Ready(Value::object(key.data().as_ffi()))
    }

    fn materialize_constant(&mut self, load: ConstantLoad) -> Result<Option<Value>, HeapError> {
        match load {
            ConstantLoad::Ready(value) => {
                // A weak hit can reintroduce a value after the final stack scan.
                self.heap.shade_value(value);
                Ok(Some(value))
            }
            ConstantLoad::BigInt(n) => self.heap.int(n).map(Some),
            ConstantLoad::Text(..) => unreachable!("fetched before committing the step"),
            ConstantLoad::Loaded(id, text) => {
                let value = self.heap.adopt_immutable(
                    ObjectKind::String,
                    crate::payload::Bytes::Owned(text?.into_bytes()),
                )?;
                self.constant_cache.data[id.byte_slot()] = Some((id, self.heap.key(value)?));
                Ok(Some(value))
            }
            ConstantLoad::Bytes(id, kind) => {
                let value = self
                    .heap
                    .alloc_constant_bytes(kind, self.program.clone(), id)?;
                self.constant_cache.data[id.byte_slot()] = Some((id, self.heap.key(value)?));
                Ok(Some(value))
            }
            ConstantLoad::Tuple(_) => Ok(None),
        }
    }

    pub(super) fn constant_step(
        &mut self,
        roots: StackSlice,
        slots: [u32; 2],
        work: &mut ConstantWork,
        meter: &mut Meter,
    ) -> Result<ConstantStep, VmError> {
        let ConstantWork { id, index, .. } = *work;
        let Const::Tuple(elements) = &self.program.package().constants[id.index()] else {
            unreachable!("tuple construction")
        };
        let next = elements
            .get(index as usize)
            .map(|&child| self.plan_constant(child));
        let parents = self.value(roots, slots[1])?;
        let depth = self.heap.info(parents)?.len;
        let allocation = match &next {
            Some(ConstantLoad::Tuple(_)) => {
                self.heap.append_growth(parents, 3)? + self.heap.object_allocation_bytes(1)
            }
            Some(load) => {
                let builder = self.value(roots, slots[0])?;
                self.heap.append_growth(builder, 1)? + load.allocation_bytes(&self.heap)
            }
            None if depth != 0 => {
                let parent = self.heap.get_field(parents, depth - 3)?;
                self.heap.append_growth(parent, 1)?
            }
            None => 0,
        };
        if !meter.admits(0, 8, allocation) {
            return Ok(ConstantStep::Blocked);
        }
        let next = next.map(|load| load.fetch(self)).transpose()?;
        meter.commit(0, 8, allocation);
        Ok(match self.constant_step_inner(roots, slots, work, next) {
            Ok(Some(value)) => ConstantStep::Ready(value),
            Ok(None) => ConstantStep::Pending,
            Err(kind) => ConstantStep::Fault(kind),
        })
    }

    fn constant_step_inner(
        &mut self,
        roots: StackSlice,
        slots: [u32; 2],
        work: &mut ConstantWork,
        next: Option<ConstantLoad>,
    ) -> Result<Option<Value>, FaultKind> {
        let ConstantWork { dest, id, index } = *work;
        let builder = self.value(roots, slots[0]).map_err(vm_fault)?;
        let parents = self.value(roots, slots[1]).map_err(vm_fault)?;
        if let Some(load) = next {
            if let ConstantLoad::Tuple(child) = load {
                self.heap.array_push(parents, builder).map_err(heap_fault)?;
                self.heap
                    .array_push(parents, Value::int(i64::from(id.0)))
                    .map_err(heap_fault)?;
                self.heap
                    .array_push(parents, Value::int(i64::from(index + 1)))
                    .map_err(heap_fault)?;
                let nested = self.heap.alloc_array(&[]).map_err(heap_fault)?;
                self.put(roots, slots[0], nested).map_err(vm_fault)?;
                *work = ConstantWork {
                    dest,
                    id: child,
                    index: 0,
                };
            } else {
                let value = self
                    .materialize_constant(load)
                    .map_err(heap_fault)?
                    .expect("leaf or cached tuple");
                self.heap.array_push(builder, value).map_err(heap_fault)?;
                *work = ConstantWork {
                    dest,
                    id,
                    index: index + 1,
                };
            }
            return Ok(None);
        }
        self.heap.seal_tuple(builder).map_err(heap_fault)?;
        self.constant_cache.data[self.program.tuple_slot(id)] =
            Some((id, self.heap.key(builder).map_err(heap_fault)?));
        if self.heap.info(parents).map_err(heap_fault)?.len == 0 {
            return Ok(Some(builder));
        } else {
            let index = self
                .heap
                .array_pop(parents)
                .map_err(heap_fault)?
                .expect("constant parent cursor")
                .as_int()
                .unwrap() as u32;
            let id = ConstId(
                self.heap
                    .array_pop(parents)
                    .map_err(heap_fault)?
                    .expect("constant parent cursor")
                    .as_int()
                    .unwrap() as u32,
            );
            let parent = self
                .heap
                .array_pop(parents)
                .map_err(heap_fault)?
                .expect("constant parent cursor");
            self.heap.array_push(parent, builder).map_err(heap_fault)?;
            self.put(roots, slots[0], parent).map_err(vm_fault)?;
            *work = ConstantWork { dest, id, index };
        }
        Ok(None)
    }

    pub(super) fn finish_constant(
        &mut self,
        roots: StackSlice,
        slots: [u32; 2],
    ) -> Result<(), VmError> {
        self.clear(roots, slots[0])?;
        self.clear(roots, slots[1])
    }

    /// Only an uncached aggregate needs temporary roots and a construction cursor.
    pub(super) fn start_constant(
        &mut self,
        load: ConstantLoad,
        roots: StackSlice,
        slots: [u32; 2],
    ) -> Result<Option<Value>, FaultKind> {
        if let Some(value) = self.materialize_constant(load).map_err(heap_fault)? {
            return Ok(Some(value));
        }
        let builder = self.heap.alloc_array(&[]).map_err(heap_fault)?;
        self.put(roots, slots[0], builder).map_err(vm_fault)?;
        let parents = self.heap.alloc_array(&[]).map_err(heap_fault)?;
        self.put(roots, slots[1], parents).map_err(vm_fault)?;
        Ok(None)
    }

    /// The builder stays private until all entries have been written.
    pub(super) fn literal_step(
        &mut self,
        s: &mut ScriptFrame,
        dest: Reg,
        descriptor: DescriptorId,
        index: u32,
        meter: &mut Meter,
    ) -> Result<bool, VmError> {
        let package = self.program.package();
        let Descriptor::Literal { keys, values, .. } =
            &self.functions.descriptors(s.code.function.index())[descriptor.index()]
        else {
            unreachable!()
        };
        let builder = self.value(s.env, 1)?;
        let Some(&id) = values.get(index as usize) else {
            if !meter.take(0, 1, 0) {
                return Ok(false);
            }
            self.put(s.regs, dest.operand(), builder)?;
            self.clear(s.env, 1)?;
            s.pc = s.instruction_end;
            s.set_pending(None);
            return Ok(true);
        };
        let saved = self.is_initialized(s.env, 2);
        let load = if saved {
            ConstantLoad::Ready(self.value(s.env, 2)?)
        } else {
            self.plan_constant(id)
        };
        let key_id = keys.get(index as usize);
        let key = key_id.map(|&k| self.plan_constant(k));
        let (work, growth) = if let Some(id) = key_id {
            let len = match &package.constants[id.index()] {
                Const::Utf8(s) => s.len() as u64,
                Const::Text { len, .. } => u64::from(*len),
                _ => 0,
            };
            let rehash = self.heap.dict_rehash_work(builder, true)?;
            (len + 3 + rehash, self.heap.append_growth(builder, 2)?)
        } else {
            (
                2 + self.heap.array_item_work(builder)?,
                self.heap.append_growth(builder, 1)?,
            )
        };
        let objects = load.objects() + key.as_ref().map_or(0, ConstantLoad::objects);
        let bytes = load.payload() + key.as_ref().map_or(0, ConstantLoad::payload);
        let allocation = growth + self.heap.object_allocation_bytes(objects) + bytes;
        if !meter.admits(0, work, allocation) {
            return Ok(false);
        }
        if bytes > 0
            && let Err(error) = self.heap.ensure_bytes(bytes)
        {
            meter.commit(0, work, allocation);
            self.collection_fault(s, heap_fault(error))?;
            return Ok(true);
        }
        let first = load.allocation_bytes(&self.heap);
        let load = load.fetch(self)?;
        let key = match key.map(|k| k.fetch(self)).transpose() {
            Ok(key) => key,
            Err(error) => {
                // An uncached long string must survive a suspended key read.
                if matches!(load, ConstantLoad::Loaded(..)) {
                    meter.commit(0, 0, first);
                    match self.materialize_constant(load) {
                        Ok(Some(value)) => self.put(s.env, 2, value)?,
                        Ok(None) => unreachable!(),
                        Err(e) => {
                            self.collection_fault(s, heap_fault(e))?;
                            return Ok(true);
                        }
                    }
                }
                return Err(error);
            }
        };
        meter.commit(0, work, allocation);
        if saved {
            self.clear(s.env, 2)?;
        }
        let result = self.materialize_constant(load).and_then(|value| {
            let value = value.expect("verified scalar");
            if let Some(key) = key {
                let key = self
                    .materialize_constant(key)?
                    .expect("verified scalar key");
                let (pos, probe_work) = self
                    .heap
                    .dict_index_candidate(builder, key)?
                    .expect("verified key type");
                meter.charge_extra_work(probe_work);
                self.heap.dict_store(builder, pos, key, value)
            } else {
                self.heap.array_push(builder, value)
            }
        });
        match result {
            Ok(()) => {
                s.set_pending(Some(Pending::Literal {
                    dest,
                    descriptor,
                    index: index + 1,
                }))
            }
            Err(error) => self.collection_fault(s, heap_fault(error))?,
        }
        Ok(true)
    }

    pub(super) fn execute_constant(
        &mut self,
        script: &mut ScriptFrame,
        dest: Reg,
        id: ConstId,
        load: ConstantLoad,
        next: Pc,
    ) -> Result<bool, FaultKind> {
        if let Some(value) = self.start_constant(load, script.env, [1, 2])? {
            self.write(script.regs, dest, value)?;
            script.pc = next;
        } else {
            script.set_pending(Some(Pending::Constant(ConstantWork { dest, id, index: 0 })));
        }
        Ok(false)
    }
}
