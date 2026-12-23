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
        #[cfg(feature = "execution-counts")]
        self.execution_counts.step(&ScriptPhase::Body);
        if !meter.take(1, work, allocation) {
            return false;
        }
        self.cursor.instruction = None;
        instruction_admitted!(self, _opcode);
        execution_count!(self, BytecodeExecutions, 1);
        true
    }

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
                if left.tag() == ValueTag::Object || right.tag() == ValueTag::Object {
                    return Ok(Exit::General(opcode));
                }
                if !self.admit_general(meter, opcode, 1, 0) {
                    return Ok(Exit::Budget);
                }
                self.registers.count_peek_pair();
                binary(opcode, left, right)
                    .and_then(|value| self.registers.write(a, value).map_err(heap_fault))
            }
            Opcode::MemberGet => return self.synchronous_field(meter, decoded),
            Opcode::MemberSet => return self.synchronous_member_set(meter, decoded),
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
            if !matches!(
                read.kind(),
                ObjectKind::Class | ObjectKind::Instance | ObjectKind::Super
            ) {
                return Ok(Exit::General(opcode));
            }
            let context = classes::ClassReadContext {
                heap,
                class_member_hints: self.class_hints,
                #[cfg(feature = "profiling")]
                profile: self.profile,
            };
            let Ok((target, property)) = context.class_read_from(
                object,
                read,
                SymbolId(name),
                Some((self.cursor.function, self.cursor.pc)),
                #[cfg(feature = "profiling")]
                true,
            ) else {
                return Ok(Exit::General(opcode));
            };
            let work = target.work() * if heap.reactive_evaluating() { 2 } else { 1 };
            let Some(cell) = target.cell() else {
                return self.synchronous_method(meter, decoded, target, work);
            };
            if let Some(property) = property {
                match heap.reactive_derived_source(property) {
                    Ok(None) => {}
                    _ => return Ok(Exit::General(opcode)),
                }
            }
            (cell, work)
        };
        self.cursor.member_symbol = Some(SymbolId(name));
        self.registers.count_peek_read();
        execution_count!(self, MemberGetClassCosts, 1);
        if !self.admit_general(meter, opcode, work, Values::allocation_bytes(3)) {
            return Ok(Exit::Budget);
        }
        let result = part_cost!(
            self.profile,
            ClassFieldValue,
            self.registers.observed_cell_value(target)
        )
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
            let context = classes::ClassReadContext {
                heap,
                class_member_hints: self.class_hints,
                #[cfg(feature = "profiling")]
                profile: self.profile,
            };
            match context.cached_script_method(
                target.receiver(),
                target.member(),
                self.method_bindings,
            ) {
                Ok(Some(callable)) => callable,
                _ => return Ok(Exit::General(opcode)),
            }
        };
        self.cursor.member_symbol = Some(SymbolId(name));
        self.registers.count_peek_read();
        execution_count!(self, MemberGetClassCosts, 1);
        if !self.admit_general(meter, opcode, work, Values::allocation_bytes(3)) {
            return Ok(Exit::Budget);
        }
        *self.script_binding_hits += 1;
        let result = part_cost!(
            self.profile,
            MethodScriptHit,
            self.registers
                .write(destination, callable)
                .map_err(heap_fault)
        );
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
        let (cell, work) = {
            let heap = self.registers.heap_read();
            let Ok(read) = heap.read_object(object) else {
                return Ok(Exit::General(opcode));
            };
            if !matches!(
                read.kind(),
                ObjectKind::Class | ObjectKind::Instance | ObjectKind::Super
            ) {
                return Ok(Exit::General(opcode));
            }
            let context = classes::ClassReadContext {
                heap,
                class_member_hints: self.class_hints,
                #[cfg(feature = "profiling")]
                profile: self.profile,
            };
            let Ok((target, _)) = context.class_read_from(
                object,
                read,
                SymbolId(name),
                Some((self.cursor.function, self.cursor.pc)),
                #[cfg(feature = "profiling")]
                true,
            ) else {
                return Ok(Exit::General(opcode));
            };
            let Some(cell) = target.cell() else {
                return Ok(Exit::General(opcode));
            };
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
            (cell, target.work() + extra)
        };
        self.cursor.member_symbol = Some(SymbolId(name));
        if !self.admit_general(meter, opcode, work, Values::allocation_bytes(3)) {
            return Ok(Exit::Budget);
        }
        self.registers.count_peek_pair();
        match self.registers.cell_write(cell, value).map_err(heap_fault) {
            Ok(()) => {
                self.cursor.advance(decoded.next);
                Ok(Exit::Done)
            }
            Err(kind) => Ok(Exit::Fault(kind)),
        }
    }
}
