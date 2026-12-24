//! Synchronous general instructions retain the scalar block's roots and cursor.
use super::*;

struct Borrowed<'a, 'b> {
    registers: &'a mut RegisterWindow<'b>,
    environment: &'a EnvironmentWindow<'b>,
}
impl body_operations::Operands for Borrowed<'_, '_> {
    fn read(&self, register: u32) -> Result<Value, HeapError> {
        self.registers.read(register)
    }
    fn write(&mut self, register: u32, value: Value) -> Result<(), HeapError> {
        self.registers.write(register, value)
    }
    fn environment(&self, index: u32) -> Result<Value, HeapError> {
        self.registers.read_environment(self.environment, index)
    }
    fn heap_read(&self) -> &Heap {
        self.registers.heap_read()
    }
    fn cell_initialize(&mut self, cell: Value, value: Value) -> Result<(), HeapError> {
        self.registers.cell_initialize(cell, value)
    }
    fn cell_write(&mut self, cell: Value, value: Value) -> Result<(), HeapError> {
        self.registers.cell_write(cell, value)
    }
    fn set_iterator_field(
        &mut self,
        iterator: Value,
        field: u32,
        value: Value,
    ) -> Result<(), HeapError> {
        self.registers.set_iterator_field(iterator, field, value)
    }
}

impl Block<'_> {
    // Match general dispatch's attempted phase, then its exact opcode admission.
    // Failed admission retains the fetched instruction at the original PC.
    fn admit_general(
        &mut self,
        meter: &mut Meter,
        _opcode: Opcode,
        work: u64,
        allocation: u64,
    ) -> bool {
        if !meter.take(1, work, allocation) {
            return false;
        }
        self.cursor.instruction = None;
        true
    }

    #[inline(never)]
    pub(super) fn synchronous_step(
        &mut self,
        meter: &mut Meter,
        decoded: BodyInstruction,
    ) -> Result<Exit, VmError> {
        let BodyInstruction {
            instruction,
            opcode,
            next,
        } = decoded;
        let [a, b, c] = instruction.operands;
        let result = match opcode {
            Opcode::BindInit | Opcode::BindWrite => {
                let binding = &self.program.package().functions[self.cursor.function.index()]
                    .bindings[a as usize];
                let work = 1 + self.types.extra(binding.ty);
                if !self.admit_general(meter, opcode, work, 0) {
                    return Ok(Exit::Budget);
                }
                body_operations::bind(
                    &mut Borrowed {
                        registers: &mut self.registers,
                        environment: self.environment.as_ref().unwrap(),
                    },
                    self.program,
                    self.types,
                    binding,
                    (self.header.context, self.header.effects),
                    opcode,
                    b,
                )
            }
            Opcode::CaptureRead => {
                if !self.admit_general(meter, opcode, 1, 0) {
                    return Ok(Exit::Budget);
                }
                body_operations::capture(
                    &mut Borrowed {
                        registers: &mut self.registers,
                        environment: self.environment.as_ref().unwrap(),
                    },
                    self.header.closure,
                    a,
                    b,
                )
            }
            Opcode::IterAdvance => {
                // Only inspect before admission. Generators may push a frame,
                // and invalid or stale iterators retain the checked fault path.
                let Ok(iterator) = self.registers.peek(b) else {
                    return Ok(Exit::General(opcode));
                };
                let heap = self.registers.heap_read();
                let Ok(step) = heap
                    .read_object(iterator)
                    .and_then(|read| iterators::Iteration::peek(heap, read))
                else {
                    return Ok(Exit::General(opcode));
                };
                if !self.admit_general(meter, opcode, iterators::ADVANCE_WORK, 0) {
                    return Ok(Exit::Budget);
                }
                self.registers.count_peek_read();
                step.advance(
                    &mut Borrowed {
                        registers: &mut self.registers,
                        environment: self.environment.as_ref().unwrap(),
                    },
                    iterator,
                    a,
                    c,
                )
            }
            Opcode::Eq | Opcode::Ne => {
                // Structural object comparisons retain their original cursors,
                // roots and per-step budgets in general continuation dispatch.
                let Ok(left) = self.registers.peek(b) else {
                    return Ok(Exit::General(opcode));
                };
                let Ok(right) = self.registers.peek(c) else {
                    return Ok(Exit::General(opcode));
                };
                let left_obj = left.tag() == ValueTag::Object;
                let right_obj = right.tag() == ValueTag::Object;
                if left_obj && right_obj {
                    return self.synchronous_object_eq(meter, decoded, left, right);
                }
                if !self.admit_general(meter, opcode, 1, 0) {
                    return Ok(Exit::Budget);
                }
                self.registers.count_peek_pair();
                if left_obj || right_obj {
                    self.registers
                        .write(a, Value::bool(opcode == Opcode::Ne))
                        .map_err(heap_fault)
                } else {
                    binary(opcode, left, right)
                        .and_then(|value| self.registers.write(a, value).map_err(heap_fault))
                }
            }
            Opcode::MemberGet => return self.synchronous_field(meter, decoded),
            Opcode::MemberSet => return self.synchronous_member_set(meter, decoded),
            Opcode::GlobalRead => return self.synchronous_global_read(meter, decoded),
            Opcode::IndexGet => return self.synchronous_index_get(meter, decoded),
            Opcode::IndexSet => return self.synchronous_index_set(meter, decoded),
            _ => unreachable!("only synchronous Body candidates enter this block"),
        };
        match result {
            Ok(()) => {
                self.cursor.advance(next);
                Ok(Exit::Done)
            }
            Err(kind) => Ok(Exit::Fault(kind)),
        }
    }

    #[inline(never)]
    fn synchronous_field(
        &mut self,
        meter: &mut Meter,
        decoded: BodyInstruction,
    ) -> Result<Exit, VmError> {
        let [destination, source, name] = decoded.instruction.operands;
        let opcode = decoded.opcode;
        // Speculation is read-only and uncounted. The checked general path owns
        // errors, methods, dictionaries and refreshes that require another script frame.
        let Ok(object) = self.registers.peek(source) else {
            return Ok(Exit::General(opcode));
        };
        let (target, work) = {
            let heap = self.registers.heap_read();
            let Ok(read) = heap.read_object(object) else {
                return Ok(Exit::General(opcode));
            };
            if read.kind() == ObjectKind::Dict {
                let name_str = &self.program.package().symbols[name as usize];
                if let Some(value) = heap.dict_plain_get_str(object, name_str) {
                    if !self.admit_general(meter, opcode, 1, 0) {
                        return Ok(Exit::Budget);
                    }
                    self.registers.count_peek_read();
                    return match self.registers.write(destination, value).map_err(heap_fault) {
                        Ok(()) => {
                            self.cursor.advance(decoded.next);
                            Ok(Exit::Done)
                        }
                        Err(kind) => Ok(Exit::Fault(kind)),
                    };
                }
                return Ok(Exit::General(opcode));
            }
            if !matches!(
                read.kind(),
                ObjectKind::Class | ObjectKind::Instance | ObjectKind::Super
            ) {
                return Ok(Exit::General(opcode));
            }
            let context = classes::ClassReadContext {
                heap,
                class_member_hints: self.class_hints,
                class_ic: self.class_ic,
            };
            let Ok((target, property)) = context.class_read_from(
                object,
                read,
                SymbolId(name),
                Some((self.cursor.function, self.cursor.pc)),
            ) else {
                return Ok(Exit::General(opcode));
            };
            let work = target.work() * if heap.reactive_evaluating() { 2 } else { 1 };
            let storage = target.storage();
            if matches!(storage, classes::FieldStorage::Method) {
                return self.synchronous_method(meter, decoded, target, work);
            }
            if let Some(property) = property {
                match heap.reactive_derived_source(property) {
                    Ok(None) => {}
                    _ => return Ok(Exit::General(opcode)),
                }
            }
            (storage, work)
        };
        self.cursor.member_symbol = Some(SymbolId(name));
        self.registers.count_peek_read();
        if !self.admit_general(meter, opcode, work, Values::allocation_bytes(3)) {
            return Ok(Exit::Budget);
        }
        let value = match target {
            classes::FieldStorage::InstanceField {
                instance, offset, ..
            } => self.registers.observed_instance_field(instance, offset),
            classes::FieldStorage::StaticCell(cell) => self.registers.observed_cell_value(cell),
            classes::FieldStorage::Method => unreachable!(),
        };
        let result = value
            .map_err(heap_fault)
            .and_then(|value| value.ok_or(FaultKind::UninitializedField))
            .and_then(|value| self.registers.write(destination, value).map_err(heap_fault));
        match result {
            Ok(()) => {
                self.cursor.advance(decoded.next);
                Ok(Exit::Done)
            }
            Err(kind) => Ok(Exit::Fault(kind)),
        }
    }

    #[inline(never)]
    fn synchronous_method(
        &mut self,
        meter: &mut Meter,
        decoded: BodyInstruction,
        target: classes::ClassRead,
        work: u64,
    ) -> Result<Exit, VmError> {
        let [destination, _, name] = decoded.instruction.operands;
        let opcode = decoded.opcode;
        if self.header.effects.0 & Effects::ALLOCATE == 0 {
            return Ok(Exit::General(opcode));
        }
        let callable = {
            let heap = self.registers.heap_read();
            let direct = target.method_cache().and_then(|(closure_raw, owner_raw)| {
                let (_, receiver_raw) = target.receiver().object_parts()?;
                let raw = self.method_bindings.get(method_bindings::MethodKey::script(
                    closure_raw,
                    receiver_raw,
                    owner_raw,
                ))?;
                let value = Value::object(heap.id(), raw);
                heap.read_object(value).is_ok().then_some(value)
            });
            if let Some(callable) = direct {
                callable
            } else {
                let context = classes::ClassReadContext {
                    heap,
                    class_member_hints: self.class_hints,
                    class_ic: self.class_ic,
                };
                match context.cached_script_method(
                    target.receiver(),
                    target.member(),
                    self.method_bindings,
                ) {
                    Ok(Some(callable)) => callable,
                    _ => return Ok(Exit::General(opcode)),
                }
            }
        };
        self.cursor.member_symbol = Some(SymbolId(name));
        self.registers.count_peek_read();
        if !self.admit_general(meter, opcode, work, Values::allocation_bytes(3)) {
            return Ok(Exit::Budget);
        }
        *self.script_binding_hits += 1;
        let result = self.registers
                .write(destination, callable)
                .map_err(heap_fault);
        match result {
            Ok(()) => {
                self.cursor.advance(decoded.next);
                Ok(Exit::Done)
            }
            Err(kind) => Ok(Exit::Fault(kind)),
        }
    }

    #[inline(never)]
    fn synchronous_member_set(
        &mut self,
        meter: &mut Meter,
        decoded: BodyInstruction,
    ) -> Result<Exit, VmError> {
        let [object_reg, value_reg, name] = decoded.instruction.operands;
        let opcode = decoded.opcode;
        if self.header.context.derived || self.header.effects.0 & Effects::WRITE == 0 {
            return Ok(Exit::General(opcode));
        }
        let Ok(object) = self.registers.peek(object_reg) else {
            return Ok(Exit::General(opcode));
        };
        let Ok(value) = self.registers.peek(value_reg) else {
            return Ok(Exit::General(opcode));
        };
        let (target_write, work) = {
            let heap = self.registers.heap_read();
            let Ok(read) = heap.read_object(object) else {
                return Ok(Exit::General(opcode));
            };
            if read.kind() == ObjectKind::Dict {
                let name_str = &self.program.package().symbols[name as usize];
                if let Some(pos) = heap.dict_plain_overwrite_str(object, name_str) {
                    if !self.admit_general(meter, opcode, 1, 0) {
                        return Ok(Exit::Budget);
                    }
                    self.registers.count_peek_pair();
                    return match self
                        .registers
                        .dict_overwrite_plain(object, pos, value)
                        .map_err(heap_fault)
                    {
                        Ok(()) => {
                            self.cursor.advance(decoded.next);
                            Ok(Exit::Done)
                        }
                        Err(kind) => Ok(Exit::Fault(kind)),
                    };
                }
                return Ok(Exit::General(opcode));
            }
            if !matches!(
                read.kind(),
                ObjectKind::Class | ObjectKind::Instance | ObjectKind::Super
            ) {
                return Ok(Exit::General(opcode));
            }
            let context = classes::ClassReadContext {
                heap,
                class_member_hints: self.class_hints,
                class_ic: self.class_ic,
            };
            let Ok((target, _)) = context.class_read_from(
                object,
                read,
                SymbolId(name),
                Some((self.cursor.function, self.cursor.pc)),
            ) else {
                return Ok(Exit::General(opcode));
            };
            match target.storage() {
                classes::FieldStorage::InstanceField {
                    instance,
                    offset,
                    contract,
                } => {
                    let Ok(inst_read) = heap.read_object(instance) else {
                        return Ok(Exit::General(opcode));
                    };
                    if inst_read.is_model() {
                        return Ok(Exit::General(opcode));
                    }
                    let Ok(current) = inst_read.field(crate::class::INSTANCE_HEADER_LEN + offset)
                    else {
                        return Ok(Exit::General(opcode));
                    };
                    if current.is_uninit() {
                        return Ok(Exit::General(opcode));
                    }
                    let (mutable, builtin_ty, type_id) = match contract {
                        Some(cached) => cached,
                        None => {
                            let Ok(c) = heap.instance_field_contract(instance, offset) else {
                                return Ok(Exit::General(opcode));
                            };
                            (c.mutable, c.ty, c.type_id)
                        }
                    };
                    if !mutable {
                        return Ok(Exit::General(opcode));
                    }
                    let accepted = match type_id {
                        Some(ty) => self.types.accepts(self.program.package(), heap, ty, value),
                        None => heap.accepts_builtin(builtin_ty, value),
                    };
                    if !matches!(accepted, Ok(true)) {
                        return Ok(Exit::General(opcode));
                    }
                    let extra = type_id.map_or(0, |ty| self.types.extra(ty));
                    (
                        classes::FieldStorage::InstanceField {
                            instance,
                            offset,
                            contract,
                        },
                        target.work() + extra,
                    )
                }
                classes::FieldStorage::StaticCell(cell) => {
                    if !matches!(heap.is_model_cell(cell), Ok(false)) {
                        return Ok(Exit::General(opcode));
                    }
                    let Ok(info) = heap.cell_info(cell) else {
                        return Ok(Exit::General(opcode));
                    };
                    if !info.initialized {
                        return Ok(Exit::General(opcode));
                    }
                    let accepted = match info.contract.type_id {
                        Some(ty) => self.types.accepts(self.program.package(), heap, ty, value),
                        None => heap.accepts_builtin(info.contract.ty, value),
                    };
                    if !matches!(accepted, Ok(true)) {
                        return Ok(Exit::General(opcode));
                    }
                    let extra = info.contract.type_id.map_or(0, |ty| self.types.extra(ty));
                    (
                        classes::FieldStorage::StaticCell(cell),
                        target.work() + extra,
                    )
                }
                classes::FieldStorage::Method => return Ok(Exit::General(opcode)),
            }
        };
        self.cursor.member_symbol = Some(SymbolId(name));
        if !self.admit_general(meter, opcode, work, Values::allocation_bytes(3)) {
            return Ok(Exit::Budget);
        }
        self.registers.count_peek_pair();
        let write_result = match target_write {
            classes::FieldStorage::InstanceField {
                instance, offset, ..
            } => self
                .registers
                .write_plain_instance_field(instance, offset, value),
            classes::FieldStorage::StaticCell(cell) => self.registers.cell_write(cell, value),
            classes::FieldStorage::Method => unreachable!(),
        };
        match write_result.map_err(heap_fault) {
            Ok(()) => {
                self.cursor.advance(decoded.next);
                Ok(Exit::Done)
            }
            Err(kind) => Ok(Exit::Fault(kind)),
        }
    }

    #[inline(never)]
    fn synchronous_object_eq(
        &mut self,
        meter: &mut Meter,
        decoded: BodyInstruction,
        left: Value,
        right: Value,
    ) -> Result<Exit, VmError> {
        let [dest, _, _] = decoded.instruction.operands;
        let opcode = decoded.opcode;
        let (equal, work, extra_steps) = {
            let heap = self.registers.heap_read();
            let Ok(l) = heap.read_object(left) else {
                return Ok(Exit::General(opcode));
            };
            let Ok(r) = heap.read_object(right) else {
                return Ok(Exit::General(opcode));
            };
            let lk = l.kind();
            let rk = r.kind();
            if !matches!(
                lk,
                ObjectKind::Tuple | ObjectKind::String | ObjectKind::Bytes
            ) {
                (left.same_bits(right), 1u64, 0u8)
            } else if matches!(lk, ObjectKind::String | ObjectKind::Bytes) {
                if lk != rk || l.len() != r.len() {
                    (false, 4, 3)
                } else if l.len() <= 1024 {
                    let Ok(a) = heap.byte_slice(left) else {
                        return Ok(Exit::General(opcode));
                    };
                    let Ok(b) = heap.byte_slice(right) else {
                        return Ok(Exit::General(opcode));
                    };
                    (a == b, 1, 0)
                } else {
                    return Ok(Exit::General(opcode));
                }
            } else {
                return Ok(Exit::General(opcode));
            }
        };
        if extra_steps == 0 {
            if !self.admit_general(meter, opcode, 1, 0) {
                return Ok(Exit::Budget);
            }
        } else {
            if !meter.admits_short_steps(extra_steps) || !meter.admits(1, work, 0) {
                return Ok(Exit::General(opcode));
            }
            assert!(meter.take_fused_instruction(work, extra_steps));
            self.cursor.instruction = None;
        }
        self.registers.count_peek_pair();
        let value = Value::bool((opcode == Opcode::Eq) == equal);
        match self.registers.write(dest, value).map_err(heap_fault) {
            Ok(()) => {
                self.cursor.advance(decoded.next);
                Ok(Exit::Done)
            }
            Err(kind) => Ok(Exit::Fault(kind)),
        }
    }

    #[inline(never)]
    fn synchronous_global_read(
        &mut self,
        meter: &mut Meter,
        decoded: BodyInstruction,
    ) -> Result<Exit, VmError> {
        let [dest, desc_index, _] = decoded.instruction.operands;
        let opcode = decoded.opcode;
        let Descriptor::Global { module, global } = self.program.package().functions
            [self.cursor.function.index()]
        .descriptors[desc_index as usize] else {
            return Ok(Exit::General(opcode));
        };
        let Ok(binding) = self.program.global_binding(module, global) else {
            return Ok(Exit::General(opcode));
        };
        let Ok(cell) = self
            .registers
            .peek_environment(&self.globals, binding.offset)
        else {
            return Ok(Exit::General(opcode));
        };
        let Ok(value) = self.registers.heap_read().cell_read(cell) else {
            return Ok(Exit::General(opcode));
        };
        if !self.admit_general(meter, opcode, 1, 0) {
            return Ok(Exit::Budget);
        }
        self.registers.count_peek_read();
        match self.registers.write(dest, value).map_err(heap_fault) {
            Ok(()) => {
                self.cursor.advance(decoded.next);
                Ok(Exit::Done)
            }
            Err(kind) => Ok(Exit::Fault(kind)),
        }
    }

    #[inline(never)]
    fn synchronous_index_get(
        &mut self,
        meter: &mut Meter,
        decoded: BodyInstruction,
    ) -> Result<Exit, VmError> {
        let [dest, object_reg, index_reg] = decoded.instruction.operands;
        let opcode = decoded.opcode;
        let Ok(object) = self.registers.peek(object_reg) else {
            return Ok(Exit::General(opcode));
        };
        let Ok(index_val) = self.registers.peek(index_reg) else {
            return Ok(Exit::General(opcode));
        };
        let value = {
            let heap = self.registers.heap_read();
            if heap.reactive_evaluating() {
                return Ok(Exit::General(opcode));
            }
            let Ok(info) = heap.info(object) else {
                return Ok(Exit::General(opcode));
            };
            match info.kind {
                ObjectKind::Dict => {
                    let Some(value) = heap.dict_plain_get(object, index_val) else {
                        return Ok(Exit::General(opcode));
                    };
                    value
                }
                ObjectKind::Array | ObjectKind::Tuple => {
                    let Some(index) = index_val.as_int().and_then(|value| u32::try_from(value).ok())
                    else {
                        return Ok(Exit::General(opcode));
                    };
                    if index >= info.len {
                        return Ok(Exit::General(opcode));
                    }
                    let Ok(value) = heap.get_field(object, index) else {
                        return Ok(Exit::General(opcode));
                    };
                    value
                }
                ObjectKind::Bytes => {
                    let Some(index) = index_val.as_int().and_then(|value| u32::try_from(value).ok())
                    else {
                        return Ok(Exit::General(opcode));
                    };
                    if index >= info.len {
                        return Ok(Exit::General(opcode));
                    }
                    let mut byte = [0];
                    if heap.read_bytes(object, index, &mut byte).is_err() {
                        return Ok(Exit::General(opcode));
                    }
                    Value::int(i64::from(byte[0]))
                }
                _ => return Ok(Exit::General(opcode)),
            }
        };
        if !self.admit_general(meter, opcode, 1, 0) {
            return Ok(Exit::Budget);
        }
        self.registers.count_peek_pair();
        match self.registers.write(dest, value).map_err(heap_fault) {
            Ok(()) => {
                self.cursor.advance(decoded.next);
                Ok(Exit::Done)
            }
            Err(kind) => Ok(Exit::Fault(kind)),
        }
    }

    #[inline(never)]
    fn synchronous_index_set(
        &mut self,
        meter: &mut Meter,
        decoded: BodyInstruction,
    ) -> Result<Exit, VmError> {
        let [object_reg, index_reg, value_reg] = decoded.instruction.operands;
        let opcode = decoded.opcode;
        if self.header.context.derived || self.header.effects.0 & Effects::WRITE == 0 {
            return Ok(Exit::General(opcode));
        }
        let Ok(object) = self.registers.peek(object_reg) else {
            return Ok(Exit::General(opcode));
        };
        let Ok(index_val) = self.registers.peek(index_reg) else {
            return Ok(Exit::General(opcode));
        };
        let Ok(value) = self.registers.peek(value_reg) else {
            return Ok(Exit::General(opcode));
        };
        let dict_target = {
            let heap = self.registers.heap_read();
            heap.dict_plain_set_lookup(object, index_val)
        };
        if let Some((pos, len)) = dict_target {
            let extra = if pos == len {
                Values::growth_bytes(u64::from(len) * 2, 2)
            } else {
                0
            };
            if !self.admit_general(meter, opcode, 1, extra) {
                return Ok(Exit::Budget);
            }
            self.registers.count_peek_pair();
            self.registers.count_peek_read();
            let result = if pos < len {
                self.registers.dict_overwrite_plain(object, pos, value)
            } else {
                self.registers.dict_store(object, pos, index_val, value)
            };
            return match result.map_err(heap_fault) {
                Ok(()) => {
                    self.cursor.advance(decoded.next);
                    Ok(Exit::Done)
                }
                Err(kind) => Ok(Exit::Fault(kind)),
            };
        }
        let Some(index) = index_val.as_int().and_then(|value| u32::try_from(value).ok()) else {
            return Ok(Exit::General(opcode));
        };
        let work = {
            let heap = self.registers.heap_read();
            let Ok(info) = heap.info(object) else {
                return Ok(Exit::General(opcode));
            };
            if info.kind != ObjectKind::Array || index >= info.len {
                return Ok(Exit::General(opcode));
            }
            if !matches!(heap.collection_is_readonly(object), Ok(false)) {
                return Ok(Exit::General(opcode));
            }
            let Ok(item_work) = heap.array_item_work(object) else {
                return Ok(Exit::General(opcode));
            };
            1 + item_work
        };
        if !self.admit_general(meter, opcode, work, 0) {
            return Ok(Exit::Budget);
        }
        self.registers.count_peek_pair();
        self.registers.count_peek_read();
        let result = self
            .registers
            .observe_write(object, None)
            .and_then(|()| self.registers.set_field(object, index, value))
            .map_err(heap_fault);
        match result {
            Ok(()) => {
                self.cursor.advance(decoded.next);
                Ok(Exit::Done)
            }
            Err(kind) => Ok(Exit::Fault(kind)),
        }
    }
}
