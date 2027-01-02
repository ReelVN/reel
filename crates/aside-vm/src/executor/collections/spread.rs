//! Shallow captures resume without allocating per-element state. The source
//! and destination versions cover mutations by other tasks between slices.
use super::*;

#[derive(Clone, Copy)]
pub(in crate::executor) enum CaptureKind {
    Elements,
    PositionalArguments,
    NamedArguments,
    Children,
}

#[derive(Clone, Copy)]
pub(in crate::executor) struct SpreadCapture {
    pub kind: CaptureKind,
    pub index: u32,
    pub len: u32,
    pub version: u64,
    pub destination_version: u64,
}

#[derive(Clone, Copy)]
pub(in crate::executor) enum DictFinish {
    Instruction,
    Build {
        dest: Reg,
        descriptor: DescriptorId,
        field: u32,
    },
}

#[derive(Clone, Copy)]
pub(in crate::executor) struct DictSpread {
    pub source: Reg,
    pub index: u32,
    pub len: u32,
    pub version: u64,
    pub destination_version: u64,
    pub prefix_len: u32,
    finish: DictFinish,
}

impl Vm {
    pub(in crate::executor) fn push_child(
        &mut self,
        target: Value,
        child: Value,
    ) -> Result<(), FaultKind> {
        if child.same_bits(Value::NULL) {
            return Ok(());
        }
        if !self.heap.is_composable_host(child).map_err(heap_fault)? {
            return Err(FaultKind::Type);
        }
        self.heap.array_push(target, child).map_err(heap_fault)
    }

    pub(in crate::executor) fn spread_step(
        &mut self,
        s: &mut ScriptFrame,
        mut work: SpreadCapture,
        meter: &mut Meter,
    ) -> Result<bool, VmError> {
        let target = self.value(s.env, 1)?;
        let source = self.value(s.env, 2)?;
        let destination = self.heap.info(target)?;
        let changed = destination.content_version != work.destination_version
            || self.heap.info(source)?.content_version != work.version;
        let current_child =
            if !changed && work.index < work.len && matches!(work.kind, CaptureKind::Children) {
                Some(self.heap.sequence_get(source, work.index)?)
            } else {
                None
            };
        let extra = if !changed
            && work.index < work.len
            && !current_child.is_some_and(|child| child.same_bits(Value::NULL))
        {
            self.heap.append_growth(
                target,
                match work.kind {
                    CaptureKind::Elements | CaptureKind::Children => 1,
                    CaptureKind::PositionalArguments | CaptureKind::NamedArguments => 2,
                },
            )?
        } else {
            0
        };
        let (contract, inv) = if !changed
            && work.index < work.len
            && matches!(work.kind, CaptureKind::Elements | CaptureKind::Children)
        {
            let inv = if current_child.is_some_and(|child| child.same_bits(Value::NULL)) {
                0
            } else {
                self.heap.reactive_invalidation_work(target, None)?
            };
            (self.heap.array_item_work(target)?, inv)
        } else {
            (0, 0)
        };
        if !meter.take(0, 2 + contract.saturating_add(inv), extra) {
            return Ok(false);
        }
        meter.note_invalidation(inv);
        if changed {
            self.collection_fault(s, FaultKind::ConcurrentModification)?;
        } else if work.index == work.len {
            self.clear(s.env, 1)?;
            self.clear(s.env, 2)?;
            s.pc = s.instruction_end;
            s.set_pending(None);
        } else {
            let (name, value) = if matches!(work.kind, CaptureKind::NamedArguments) {
                let pair = self.heap.dict_entry(source, work.index)?;
                if !self.is_text(pair.0, ObjectKind::String) {
                    self.collection_fault(s, FaultKind::Type)?;
                    return Ok(true);
                }
                pair
            } else if let Some(child) = current_child {
                (Value::int(-1), child)
            } else {
                (Value::int(-1), self.heap.sequence_get(source, work.index)?)
            };
            let result = match work.kind {
                CaptureKind::Elements => self.heap.array_push(target, value).map_err(heap_fault),
                CaptureKind::PositionalArguments | CaptureKind::NamedArguments => self
                    .heap
                    .packed_pair_push(target, name, value)
                    .map_err(heap_fault),
                CaptureKind::Children => self.push_child(target, value),
            };
            match result {
                Ok(()) => {
                    work.index += 1;
                    work.destination_version = self.heap.info(target)?.content_version;
                    // Self-spread copies the original length exactly once.
                    if source.same_bits(target) {
                        work.version = work.destination_version;
                    }
                    s.set_pending(Some(Pending::Spread(work)));
                }
                Err(kind) => self.collection_fault(s, kind)?,
            }
        }
        Ok(true)
    }

    pub(in crate::executor) fn start_dict_spread(
        &mut self,
        s: &mut ScriptFrame,
        dict: Value,
        source: Reg,
        finish: DictFinish,
    ) -> Result<(), FaultKind> {
        let value = self.read(s.regs, source)?;
        if !self.is_text(dict, ObjectKind::Dict) || !self.is_text(value, ObjectKind::Dict) {
            return Err(FaultKind::Type);
        }
        let info = self.heap.info(value).map_err(heap_fault)?;
        let destination = self.heap.info(dict).map_err(heap_fault)?;
        self.put(s.env, 1, dict).map_err(vm_fault)?;
        s.set_pending(Some(Pending::DictSpread(DictSpread {
            source,
            index: 0,
            len: if value.same_bits(dict) { 0 } else { info.len },
            version: info.content_version,
            destination_version: destination.content_version,
            prefix_len: destination.len,
            finish,
        })));
        Ok(())
    }

    pub(in crate::executor) fn dict_spread_step(
        &mut self,
        s: &mut ScriptFrame,
        mut work: DictSpread,
        meter: &mut Meter,
    ) -> Result<bool, VmError> {
        let target = self.value(s.env, 1)?;
        let source = self.value(s.regs, work.source.operand())?;
        let destination = self.heap.info(target)?;
        let changed = destination.content_version != work.destination_version
            || self.heap.info(source)?.content_version != work.version;
        let (extra, rehash, inv) = if !changed && work.prefix_len == 0 && work.index < work.len {
            (
                self.heap.append_growth(target, 2)?,
                self.heap.dict_rehash_work(target, true)?,
                self.heap.reactive_invalidation_work(target, Some(u32::MAX))?,
            )
        } else {
            (0, 0, 0)
        };
        if !meter.take(0, 2 + rehash.saturating_add(inv), extra) {
            return Ok(false);
        }
        meter.note_invalidation(inv);
        if changed {
            self.collection_fault(s, FaultKind::ConcurrentModification)?;
        } else if work.index == work.len {
            self.clear(s.env, 2)?;
            match work.finish {
                DictFinish::Instruction => {
                    self.clear(s.env, 1)?;
                    s.pc = s.instruction_end;
                    s.set_pending(None);
                }
                DictFinish::Build {
                    dest,
                    descriptor,
                    field,
                } => {
                    self.next_dict_field(s, dest, descriptor, field)?;
                }
            }
        } else {
            let (key, value) = self.heap.dict_entry(source, work.index)?;
            if work.prefix_len == 0 {
                // A dictionary already contains unique, valid keys. Copy into an
                // empty destination without scanning its growing prefix.
                match self.heap.dict_store(target, work.index, key, value) {
                    Ok(()) => {
                        work.index += 1;
                        work.destination_version = self.heap.info(target)?.content_version;
                        s.set_pending(Some(Pending::DictSpread(work)));
                    }
                    Err(error) => self.collection_fault(s, heap_fault(error))?,
                }
            } else {
                self.put(s.env, 2, key)?;
                s.set_dict_work(Some(DictWork {
                    action: DictAction::Spread(work),
                    entry: 0,
                    version: destination.content_version,
                    matched: false,
                }));
                s.set_pending(Some(Pending::Dictionary));
            }
        }
        Ok(true)
    }
}
