//! One admission and one commit for each field, subscript or iterator instruction.
//! Only operations that actually suspend publish a continuation on the caller.
use super::*;
use classes::FieldStorage;

pub(super) enum Exit {
    Budget,
    Suspend,
    Fault(FaultKind),
}

impl From<HeapError> for Exit {
    fn from(error: HeapError) -> Self {
        Self::Fault(heap_fault(error))
    }
}

impl From<FaultKind> for Exit {
    fn from(kind: FaultKind) -> Self {
        Self::Fault(kind)
    }
}

#[inline(always)]
fn admit(meter: &mut Meter, work: u64, allocation: u64) -> Result<(), Exit> {
    if meter.take(1, work, allocation) {
        Ok(())
    } else {
        Err(Exit::Budget)
    }
}

impl Vm {
    #[inline(always)]
    fn iter_advance(
        &mut self,
        frame: &mut ScriptFrame,
        [done, source, dest]: [u32; 3],
        meter: &mut Meter,
    ) -> Result<(), Exit> {
        let iterator = self.read(frame.regs, Reg(source as u8))?;
        let read = self.heap.read_object(iterator)?;
        if read.kind() == ObjectKind::Generator {
            admit(meter, iterators::ADVANCE_WORK, 0)?;
            self.generator_begin(
                frame,
                iterator,
                GeneratorAction::Advance {
                    done: Reg(done as u8),
                    value: Reg(dest as u8),
                },
            )?;
            return Err(Exit::Suspend);
        }
        let step = iterators::Iteration::peek(&self.heap, read)?;
        admit(
            meter,
            iterators::ADVANCE_WORK,
            step.cursor_bytes(&self.heap),
        )?;
        let (field, next) = step.cursor_update(&mut self.heap)?;
        self.write(frame.regs, Reg(done as u8), Value::bool(step.done))?;
        self.write(frame.regs, Reg(dest as u8), step.value)?;
        self.heap.set_field(iterator, field, next)?;
        Ok(())
    }

    #[inline(never)]
    pub(super) fn access(
        &mut self,
        frame: &mut ScriptFrame,
        meter: &mut Meter,
        opcode: u8,
        [a, b, c]: [u32; 3],
    ) -> Result<(), Exit> {
        if opcode == OP_ITER_ADVANCE {
            return self.iter_advance(frame, [a, b, c], meter);
        }
        let write = matches!(opcode, OP_SET_FIELD_IC | OP_INDEX_SET);
        let named = matches!(opcode, OP_GET_FIELD_IC | OP_SET_FIELD_IC);
        let receiver = Reg((if write { a } else { b }) as u8);
        let object = self.read(frame.regs, receiver)?;
        if write
            && !(if frame.context.derived {
                self.heap.derived_write_allowed(object)
            } else {
                frame.effects.0 & Effects::WRITE != 0
            })
        {
            return Err(FaultKind::Effect.into());
        }
        if object.tag() != ValueTag::Object {
            return Err(FaultKind::Type.into());
        }
        let read = self.heap.read_object(object)?;
        let kind = read.kind();
        if write && read.readonly_collection() {
            return Err(FaultKind::ReadOnly.into());
        }
        let data = Reg((if write { if named { b } else { c } } else { a }) as u8);
        let index = if named {
            Value::NULL
        } else {
            self.read(frame.regs, Reg((if write { b } else { c }) as u8))?
        };

        if kind == ObjectKind::Dict {
            let name = frame
                .member_symbol
                .map(|symbol| self.program.package().symbols[symbol.index()].as_str());
            let lookup = match name {
                Some(name) => (name.len() / 32) as u64,
                None => self.heap.dict_key_work(index)?,
            };
            let work = lookup + 1;
            if !meter.admits(1, work, 0) {
                return Err(Exit::Budget);
            }
            let version = named.then(|| read.info().structure_version);
            let hint = match version {
                Some(v) => self
                    .member_hints
                    .probe(frame.code.function, frame.pc, object, v),
                None => DictHint::Miss,
            };
            if let Some((position, current, hit, probe_work)) =
                self.heap.dict_point(read, index, name, hint, write)
            {
                if !hit && let Some(v) = version {
                    self.member_hints
                        .remember(frame.code.function, frame.pc, position, object, v);
                }
                if let Some(value) = current {
                    let total_work = work.saturating_add(probe_work);
                    if !meter.take(1, total_work, 0) {
                        meter.charge_rejected_probe(lookup.saturating_add(probe_work));
                        return Err(Exit::Budget);
                    }
                    if write {
                        let replacement = self.read(frame.regs, data)?;
                        self.heap
                            .dict_overwrite_plain(object, position, replacement)?;
                    } else {
                        self.write(frame.regs, data, value)?;
                    }
                    return Ok(());
                }
                let method = if write {
                    None
                } else {
                    name.and_then(|s| Builtin::lookup(ObjectKind::Dict, s))
                };
                let (growth, rehash) = if write && frame.effects.0 & Effects::ALLOCATE != 0 {
                    (
                        self.heap.append_growth(object, 2)?,
                        self.heap.dict_rehash_work(object, true)?,
                    )
                } else if method.is_some() {
                    (Values::allocation_bytes(2), 0)
                } else {
                    (0, 0)
                };
                let total_work = work.saturating_add(probe_work).saturating_add(rehash);
                if !meter.take(1, total_work, growth) {
                    meter.charge_rejected_probe(lookup.saturating_add(probe_work));
                    return Err(Exit::Budget);
                }
                if write {
                    if frame.effects.0 & Effects::ALLOCATE == 0 {
                        return Err(FaultKind::Effect.into());
                    }
                    let key = if named {
                        self.constants[c as usize]
                    } else {
                        index
                    };
                    self.heap
                        .dict_store(object, position, key, self.read(frame.regs, data)?)?;
                } else {
                    let value = self.bound_builtin(
                        object,
                        method.ok_or(FaultKind::MissingKey)?,
                        frame.effects,
                    )?;
                    self.write(frame.regs, data, value)?;
                }
                return Ok(());
            }
        }

        if matches!(
            kind,
            ObjectKind::Class | ObjectKind::Instance | ObjectKind::Super
        ) {
            let (name, lookup) = if let Some(symbol) = frame.member_symbol {
                (symbol, 0)
            } else {
                let len = if index.tag() == ValueTag::Object {
                    self.heap.read_object(index)?.len()
                } else {
                    0
                };
                let work = self.type_checks.symbol_work(len);
                if !meter.admits(1, work + 1, 0) {
                    return Err(Exit::Budget);
                }
                let symbol = self
                    .type_checks
                    .symbol(self.program.package(), &self.heap, index);
                let Ok(Some(name)) = symbol else {
                    admit(meter, work + 1, 0)?;
                    return Err(symbol
                        .err()
                        .map_or(FaultKind::MissingKey, heap_fault)
                        .into());
                };
                (name, work)
            };
            let before = meter.usage.instructions;
            let result = self.class_read_from(object, read, name);
            let result = (|| {
                let (target, property) = match result {
                    Ok(value) => value,
                    Err(kind) => {
                        admit(
                            meter,
                            lookup + self.class_member_cost(object).map_err(vm_fault)?,
                            0,
                        )?;
                        return Err(kind.into());
                    }
                };
                let work = lookup + target.work();
                if write {
                    self.set_class_field(frame, meter, target.storage(), data, work)
                } else {
                    let cached = self.cached_method(&target);
                    let allocation = if cached.is_none()
                        && matches!(target.storage(), FieldStorage::Method(_))
                    {
                        Values::allocation_bytes(3)
                    } else {
                        0
                    };
                    let extra = if self.heap.reactive_evaluating() {
                        target.work()
                    } else {
                        0
                    };
                    self.admit_field(frame, meter, property, (work + extra, allocation))?;
                    let value = self.class_value(target, frame.effects, cached)?;
                    self.write(frame.regs, data, value)?;
                    Ok(())
                }
            })();
            if lookup != 0 && meter.usage.instructions == before {
                meter.usage.work += lookup;
            }
            return result;
        }

        if !named
            && matches!(
                kind,
                ObjectKind::Array | ObjectKind::Tuple | ObjectKind::Bytes
            )
        {
            let (work, inv) = if write {
                (
                    self.heap.array_item_work(object)?,
                    if kind == ObjectKind::Array {
                        self.heap.reactive_invalidation_work(object, None)?
                    } else {
                        0
                    },
                )
            } else {
                (0, 0)
            };
            admit(
                meter,
                1 + work.saturating_add(inv),
                if write {
                    0
                } else {
                    self.heap.observation_growth(object, None)?
                },
            )?;
            meter.note_invalidation(inv);
            if write && kind != ObjectKind::Array {
                return Err(FaultKind::ReadOnly.into());
            }
            let pos = self
                .heap
                .as_int(index)
                .ok_or(FaultKind::Type)
                .and_then(|pos| {
                    u32::try_from(pos)
                        .ok()
                        .filter(|&p| p < read.len())
                        .ok_or(FaultKind::OutOfBounds)
                });
            if write {
                let value = self.read(frame.regs, data)?;
                self.heap.observe_write(object, None)?;
                self.heap.set_field(object, pos?, value)?;
            } else {
                // A caught bounds error also depends on the length. Record the
                // observation before returning either the element or the error.
                let value = pos.and_then(|pos| {
                    if kind == ObjectKind::Bytes {
                        Ok(Value::int(
                            self.heap.byte_slice(object).map_err(heap_fault)?[pos as usize] as i64,
                        ))
                    } else {
                        read.sequence_get(pos).map_err(heap_fault)
                    }
                });
                self.heap.observe_read(object, None)?;
                self.write(frame.regs, data, value?)?;
            }
            return Ok(());
        }

        if named && !write {
            let name = &self.program.package().symbols[c as usize];
            if kind == ObjectKind::PropertyRef {
                if name != "value" {
                    return Err(FaultKind::MissingKey.into());
                }
                let (property, _) = self.heap.property_ref(object)?;
                self.admit_field(frame, meter, Some(property), (1, 0))?;
                self.heap
                    .observe_read(property.host, Some(property.field))?;
                let value = self.heap.host_property(property)?;
                let value = self.heap.map_property_value(object, value)?;
                self.write(frame.regs, data, value)?;
                return Ok(());
            }
            if kind == ObjectKind::Host {
                let work = 1 + (name.len() as u64).div_ceil(32);
                if !meter.admits(1, work, 0) {
                    return Err(Exit::Budget);
                }
                let mut retired = false;
                let field = match read.host_fields() {
                    Ok(fields) => {
                        let fields_read = self.heap.dict_read(fields)?;
                        let version = fields_read.structure_version();
                        let hint =
                            self.member_hints
                                .probe(frame.code.function, frame.pc, fields, version);
                        let (found, hit) = fields_read.named_field_hinted(name, hint)?;
                        if !hit {
                            let entry = found.map_or(fields_read.len(), |(f, _)| f);
                            self.member_hints.remember(
                                frame.code.function,
                                frame.pc,
                                entry,
                                fields,
                                version,
                            );
                        }
                        found
                    }
                    Err(HeapError::RetiredHost) => {
                        retired = true;
                        None
                    }
                    Err(e) => return Err(e.into()),
                };
                if let Some((field, value)) = field {
                    let property = crate::PropertyId {
                        host: object,
                        field,
                    };
                    self.admit_field(frame, meter, Some(property), (work, 0))?;
                    self.heap.observe_read(object, Some(field))?;
                    self.write(frame.regs, data, value)?;
                } else {
                    let lookup = work + self.heap.host_method_work(object)?;
                    if !meter.admits(1, lookup, 0) {
                        return Err(Exit::Budget);
                    }
                    let symbol = frame.member_symbol.unwrap_or(SymbolId(c));
                    let function = match self.heap.shared_host_method(object, symbol) {
                        Ok(Some(function)) => function,
                        Ok(None) => {
                            admit(meter, lookup, 0)?;
                            return Err(if retired {
                                FaultKind::InvalidState
                            } else {
                                FaultKind::MissingKey
                            }
                            .into());
                        }
                        Err(error) => {
                            admit(meter, lookup, 0)?;
                            return Err(error.into());
                        }
                    };
                    let (binding_work, binding_allocation) =
                        self.host_binding_cost(object, function);
                    if !meter.take(1, lookup + binding_work, binding_allocation) {
                        admit(meter, work, 0)?;
                        let key = self.constants[c as usize];
                        self.start_host_method(frame, receiver, data, key)?;
                        return Err(Exit::Suspend);
                    }
                    let value = self.host_binding_value(object, function, frame.effects)?;
                    self.write(frame.regs, data, value)?;
                }
                return Ok(());
            }
            if matches!(
                kind,
                ObjectKind::Array
                    | ObjectKind::Tuple
                    | ObjectKind::String
                    | ObjectKind::Generator
                    | ObjectKind::Bytes
            ) {
                let method = Builtin::lookup(kind, name).ok_or(FaultKind::MissingKey)?;
                admit(meter, 1, Values::allocation_bytes(2))?;
                let value = self.bound_builtin(object, method, frame.effects)?;
                self.write(frame.regs, data, value)?;
                return Ok(());
            }
        }
        if named
            && matches!(
                kind,
                ObjectKind::FaultEnvelope
                    | ObjectKind::FaultStack
                    | ObjectKind::FaultCause
                    | ObjectKind::CoreError
            )
        {
            if write {
                return Err(FaultKind::ReadOnly.into());
            }
            let name = &self.program.package().symbols[c as usize];
            let (work, allocation) = self.heap.fault_member_cost(object, name)?;
            admit(meter, work, allocation)?;
            let value = self
                .heap
                .fault_member(object, name)?
                .ok_or(FaultKind::MissingKey)?;
            self.write(frame.regs, data, value)?;
            return Ok(());
        }

        // Model writes, host validators and structural keys retain their own
        // roots and version until the actual dictionary operation commits.
        admit(meter, 1, 0)?;
        let index = if named {
            self.constants[c as usize]
        } else {
            index
        };
        let (fields, action) = match kind {
            ObjectKind::Host => {
                let fields = match read.host_fields() {
                    Ok(fields) => fields,
                    Err(HeapError::RetiredHost) if !write => {
                        self.start_host_method(frame, receiver, data, index)?;
                        return Err(Exit::Suspend);
                    }
                    Err(error) => return Err(error.into()),
                };
                (
                    fields,
                    if write {
                        DictAction::SetHost {
                            object: receiver,
                            value: data,
                        }
                    } else {
                        DictAction::GetHost {
                            object: receiver,
                            dest: data,
                        }
                    },
                )
            }
            ObjectKind::Dict if write => (object, DictAction::Set(data)),
            ObjectKind::Dict if named => (
                object,
                DictAction::GetFieldIC {
                    dest: data,
                    symbol: SymbolId(c),
                },
            ),
            ObjectKind::Dict => (object, DictAction::Get(data)),
            _ => return Err(FaultKind::Type.into()),
        };
        self.start_dict(frame, fields, index, action)?;
        Err(Exit::Suspend)
    }

    #[inline]
    fn admit_field(
        &mut self,
        frame: &ScriptFrame,
        meter: &mut Meter,
        property: Option<crate::PropertyId>,
        cost: (u64, u64),
    ) -> Result<(), Exit> {
        let Some(property) = property else {
            return admit(meter, cost.0, cost.1);
        };
        use reactive::ReadAdmission;
        match self
            .admit_read(property, meter, 1, cost)
            .map_err(vm_fault)?
        {
            ReadAdmission::Budget => Err(Exit::Budget),
            ReadAdmission::Ready => Ok(()),
            ReadAdmission::Refresh(read) => {
                self.push_reactive_read(frame, read).map_err(vm_fault)?;
                Err(Exit::Suspend)
            }
        }
    }

    fn set_class_field(
        &mut self,
        frame: &ScriptFrame,
        meter: &mut Meter,
        field: FieldStorage,
        source: Reg,
        work: u64,
    ) -> Result<(), Exit> {
        let extra = |ty: Option<TypeId>| ty.map_or(0, |ty| self.type_checks.extra(ty));
        match field {
            FieldStorage::InstanceField {
                instance,
                offset,
                contract,
            } => {
                let (mutable, builtin, ty) = match contract {
                    Some(contract) => contract,
                    None => {
                        let contract = self.heap.instance_field_contract(instance, offset)?;
                        (contract.mutable, contract.ty, contract.type_id)
                    }
                };
                let inv = self
                    .heap
                    .reactive_invalidation_work(instance, Some(offset))?;
                admit(meter, work + extra(ty) + inv, 0)?;
                meter.note_invalidation(inv);
                let value = self.read(frame.regs, source)?;
                let read = self.heap.read_object(instance)?;
                let initialized = !read.field(offset)?.is_uninit();
                if initialized && !mutable {
                    return Err(FaultKind::ReadOnly.into());
                }
                if read.is_model() {
                    if initialized {
                        self.heap.write_host_property(
                            crate::PropertyId {
                                host: instance,
                                field: offset,
                            },
                            value,
                            true,
                        )?;
                    } else {
                        self.heap
                            .initialize_instance_field(instance, offset, value)?;
                    }
                } else {
                    if let Some(ty) = ty {
                        self.check_type(ty, value)?;
                    } else if !self.heap.accepts_builtin(builtin, value)? {
                        return Err(FaultKind::Type.into());
                    }
                    self.heap
                        .store_field_slot(self.heap.key(instance)?, offset, value)?;
                }
            }
            FieldStorage::StaticCell(cell) => {
                let info = self.heap.cell_info(cell)?;
                let inv = self.heap.reactive_invalidation_work(cell, Some(0))?;
                admit(meter, work + extra(info.contract.type_id) + inv, 0)?;
                meter.note_invalidation(inv);
                let value = self.read(frame.regs, source)?;
                if !self.heap.is_model_cell(cell)? {
                    self.check_cell_type(info.contract, value)?;
                }
                if info.initialized {
                    self.heap.cell_write(cell, value)?;
                } else {
                    self.heap.cell_initialize(cell, value)?;
                }
            }
            FieldStorage::Method(_) => {
                admit(meter, work, 0)?;
                return Err(FaultKind::ReadOnly.into());
            }
        }
        Ok(())
    }
}
