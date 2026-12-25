//! Unified fuel-metered canonical Body interpreter loop operating directly on
//! contiguous `TaskState.stack` slices and resident `CodePage` byte slices.
use super::*;
mod access;
use access::Exit;

#[derive(Clone, Copy)]
pub(super) enum ScalarStep {
    Done,
    Body(Opcode),
    Budget,
}

// Opcode byte constants for single jump-table dispatch.
const OP_LOAD_CONST: u8 = Opcode::LoadConst as u8;
const OP_LOAD_INT16: u8 = Opcode::LoadInt16 as u8;
const OP_ADD_INT_IMM: u8 = Opcode::AddIntImm as u8;
const OP_LT_INT_IMM: u8 = Opcode::LtIntImm as u8;
const OP_MOVE: u8 = Opcode::Move as u8;
const OP_CLEAR: u8 = Opcode::Clear as u8;
const OP_CLEAR2: u8 = Opcode::Clear2 as u8;
const OP_CLEAR3: u8 = Opcode::Clear3 as u8;
const OP_BIND_INIT: u8 = Opcode::BindInit as u8;
const OP_BIND_READ: u8 = Opcode::BindRead as u8;
const OP_BIND_WRITE: u8 = Opcode::BindWrite as u8;
const OP_CELL_READ: u8 = Opcode::CellRead as u8;
const OP_CAPTURE_READ: u8 = Opcode::CaptureRead as u8;
const OP_GLOBAL_READ: u8 = Opcode::GlobalRead as u8;
const OP_JUMP: u8 = Opcode::Jump as u8;
const OP_BRANCH_BOOL: u8 = Opcode::BranchBool as u8;
const OP_BRANCH_NULL: u8 = Opcode::BranchNull as u8;
const OP_BRANCH_PROVIDED: u8 = Opcode::BranchProvided as u8;
const OP_FOR_RANGE_INIT: u8 = Opcode::ForRangeInit as u8;
const OP_FOR_RANGE_STEP: u8 = Opcode::ForRangeStep as u8;
const OP_ADD: u8 = Opcode::Add as u8;
const OP_SUB: u8 = Opcode::Sub as u8;
const OP_MUL: u8 = Opcode::Mul as u8;
const OP_DIV: u8 = Opcode::Div as u8;
const OP_REM: u8 = Opcode::Rem as u8;
const OP_BIT_AND: u8 = Opcode::BitAnd as u8;
const OP_BIT_OR: u8 = Opcode::BitOr as u8;
const OP_BIT_XOR: u8 = Opcode::BitXor as u8;
const OP_SHL: u8 = Opcode::Shl as u8;
const OP_SHR: u8 = Opcode::Shr as u8;
const OP_LT: u8 = Opcode::Lt as u8;
const OP_LE: u8 = Opcode::Le as u8;
const OP_GT: u8 = Opcode::Gt as u8;
const OP_GE: u8 = Opcode::Ge as u8;
const OP_EQ: u8 = Opcode::Eq as u8;
const OP_NE: u8 = Opcode::Ne as u8;
const OP_EQ_NUMBER: u8 = Opcode::EqNumber as u8;
const OP_NEG: u8 = Opcode::Neg as u8;
const OP_POS: u8 = Opcode::Pos as u8;
const OP_NOT: u8 = Opcode::Not as u8;
const OP_BIT_NOT: u8 = Opcode::BitNot as u8;
const OP_GET_FIELD_IC: u8 = Opcode::GetFieldIC as u8;
const OP_SET_FIELD_IC: u8 = Opcode::SetFieldIC as u8;
const OP_INDEX_GET: u8 = Opcode::IndexGet as u8;
const OP_INDEX_SET: u8 = Opcode::IndexSet as u8;
const OP_ITER_ADVANCE: u8 = Opcode::IterAdvance as u8;
const OP_RETURN: u8 = Opcode::Return as u8;

#[inline(always)]
pub(super) fn write_val(stack: &mut [Value], base: usize, r: u32, v: Value) {
    stack[base + r as usize] = v;
}

impl Vm {
    #[inline(always)]
    fn local_work(&self, op: u8, function: usize, a: u32) -> u64 {
        match op {
            OP_BIND_INIT | OP_BIND_WRITE => {
                let binding = &self.program.package().functions[function].bindings[a as usize];
                1 + self.type_checks.extra(binding.ty)
            }
            OP_ITER_ADVANCE => iterators::ADVANCE_WORK,
            OP_CLEAR2 => 2,
            OP_CLEAR3 => 3,
            _ => 1,
        }
    }

    /// Run verified instructions until a suspension or a slice boundary.
    /// Executes scalar ops, synchronous field/index/dict/binding ops, and
    /// inline script Call/Return directly against `TaskState.stack` and
    /// resident `CodePage` slices using a local fuel counter.
    #[allow(unused_assignments)]
    pub(super) fn run_body_loop(
        &mut self,
        meter: &mut Meter,
        now: &mut dyn FnMut() -> u64,
    ) -> Result<ScalarStep, VmError> {
        let Some(Frame::Script(mut frame)) = self.active.frames.data.last().copied() else {
            unreachable!()
        };
        let mut func_id = frame.code.function;
        let mut func_idx = func_id.index();
        let mut pc = frame.pc.0;
        let mut reg_base = frame.regs.base as usize;
        let mut cached_inst = frame
            .instruction
            .filter(|_| frame.instruction_pc == frame.pc);
        let mut cached_end = frame.instruction_end.0;
        let mut code_start = self.program.package().functions[func_idx].code.start() as usize;

        let has_deadline = meter.budget.deadline_ns.is_some();
        let mut executed: u64 = 0;

        let compute_fuel = |meter: &Meter, first: bool| -> u64 {
            let rem_inst = u64::from(meter.budget.instructions - meter.usage.instructions);
            let rem_work = meter.budget.work - meter.usage.work;
            let rem = rem_inst.min(rem_work);
            if meter.budget.deadline_ns.is_some() {
                rem.min(u64::from(meter.clock_steps) + u64::from(first))
            } else {
                rem
            }
        };

        let mut fuel = compute_fuel(meter, true);
        let mut first_step = true;

        macro_rules! flush_fuel {
            () => {
                if executed != 0 {
                    meter.usage.instructions += executed as u32;
                    meter.usage.work += executed;
                    if has_deadline {
                        let used = executed - u64::from(first_step);
                        meter.clock_steps -= used as u8;
                        first_step = false;
                    }
                    meter.usage.required_work = 0;
                    meter.usage.required_allocation = 0;
                    executed = 0;
                }
            };
        }

        macro_rules! sync_frame_pc {
            ($inst:expr, $end:expr, $sym:expr) => {
                if let Some(Frame::Script(stored)) = self.active.frames.data.last_mut() {
                    stored.pc = Pc(pc);
                    stored.instruction = $inst;
                    stored.instruction_pc = Pc(pc);
                    stored.instruction_end = Pc($end);
                    stored.member_symbol = $sym;
                }
            };
        }

        macro_rules! fault {
            ($kind:expr) => {{
                executed += 1;
                flush_fuel!();
                sync_frame_pc!(None, pc, None);
                return self.finish_fault($kind);
            }};
        }
        macro_rules! read {
            ($reg:expr) => {{
                let value = self.active.stack[reg_base + $reg as usize];
                if value.is_uninit() {
                    fault!(FaultKind::Uninitialized);
                }
                value
            }};
        }
        macro_rules! advance {
            ($target:expr) => {{
                pc = $target;
                fuel -= 1;
                executed += 1;
                continue;
            }};
        }

        loop {
            let mut budget_starved = false;
            if fuel == 0 {
                flush_fuel!();
                let rem_inst = meter.budget.instructions - meter.usage.instructions;
                let rem_work = meter.budget.work - meter.usage.work;
                if has_deadline && !first_step && meter.clock_steps == 0 {
                    sync_frame_pc!(cached_inst, cached_end, None);
                    if meter.deadline_reached(now) {
                        return Ok(ScalarStep::Budget);
                    }
                    first_step = true;
                    fuel = compute_fuel(meter, true);
                }
                if rem_inst == 0 || rem_work == 0 {
                    budget_starved = true;
                } else if fuel == 0 {
                    fuel = compute_fuel(meter, first_step);
                }
            }

            let word = if let Some(inst) = cached_inst.take() {
                Word::cached(inst, pc, cached_end)
            } else {
                let global = code_start + pc as usize;
                if let Some((page_base, bytes)) = self.code_window.page_bytes()
                    && global >= page_base
                    && let Some(pair) = bytes
                        .get((global - page_base) * 4..)
                        .and_then(|s| s.first_chunk::<8>())
                {
                    Word::read(pair)
                } else {
                    flush_fuel!();
                    let Some(word) = self.program.package().functions[func_idx].code.fetch_word(
                        pc as usize,
                        &mut self.code_window,
                        &mut |work, alloc| meter.take(0, work, alloc),
                    )?
                    else {
                        sync_frame_pc!(None, 0, None);
                        return Ok(ScalarStep::Budget);
                    };
                    fuel = compute_fuel(meter, first_step);
                    budget_starved = (meter.budget.instructions - meter.usage.instructions) == 0
                        || (meter.budget.work - meter.usage.work) == 0;
                    if fuel == 0 && !budget_starved {
                        cached_inst = Some(word.instruction(pc));
                        cached_end = word.end(pc);
                        continue;
                    }
                    word
                }
            };

            let op_u8 = word.opcode();
            let next_pc = word.end(pc);
            let [a, b, c] = word.registers();
            // A boxed integer pays for its instruction and allocation together.
            // Keep both the cursor and the destination intact on a budget yield.
            macro_rules! wide_int {
                ($number:expr) => {{
                    flush_fuel!();
                    if !meter.take(1, 1, self.heap.object_allocation_bytes(1)) {
                        sync_frame_pc!(Some(word.instruction(pc)), next_pc, None);
                        return Ok(ScalarStep::Budget);
                    }
                    meter.clock_steps = 0;
                    first_step = false;
                    fuel = 0;
                    match self.heap.int($number) {
                        Ok(value) => value,
                        Err(error) => {
                            sync_frame_pc!(None, next_pc, None);
                            return self.finish_fault(heap_fault(error));
                        }
                    }
                }};
            }
            match op_u8 {
                _ if budget_starved => {
                    if matches!(
                        op_u8,
                        OP_ADD
                            | OP_LOAD_INT16
                            | OP_ADD_INT_IMM
                            | OP_LT_INT_IMM
                            | OP_SUB
                            | OP_MUL
                            | OP_DIV
                            | OP_REM
                            | OP_BIT_AND
                            | OP_BIT_OR
                            | OP_BIT_XOR
                            | OP_SHL
                            | OP_SHR
                            | OP_LT
                            | OP_LE
                            | OP_GT
                            | OP_GE
                            | OP_NEG
                            | OP_POS
                            | OP_NOT
                            | OP_BIT_NOT
                            | OP_ITER_ADVANCE
                            | OP_MOVE
                            | OP_CLEAR
                            | OP_BRANCH_BOOL
                            | OP_BRANCH_NULL
                            | OP_BRANCH_PROVIDED
                            | OP_FOR_RANGE_INIT
                            | OP_FOR_RANGE_STEP
                            | OP_JUMP
                            | OP_BIND_READ
                            | OP_CELL_READ
                            | OP_EQ
                            | OP_NE
                            | OP_EQ_NUMBER
                            | OP_BIND_INIT
                            | OP_BIND_WRITE
                            | OP_CAPTURE_READ
                            | OP_GLOBAL_READ
                            | OP_CLEAR2
                            | OP_CLEAR3
                    ) {
                        let instruction = word.instruction(pc);
                        meter.admits(
                            1,
                            self.local_work(op_u8, func_idx, instruction.operands[0]),
                            0,
                        );
                        sync_frame_pc!(Some(instruction), next_pc, None);
                        return Ok(ScalarStep::Budget);
                    }
                }
                OP_BIND_INIT | OP_BIND_WRITE | OP_CAPTURE_READ | OP_GLOBAL_READ | OP_CLEAR2
                | OP_CLEAR3 => {
                    let instruction = word.instruction(pc);
                    let [a, b, c] = instruction.operands;
                    let work = self.local_work(op_u8, func_idx, a);
                    if work > meter.budget.work - meter.usage.work - executed {
                        flush_fuel!();
                        meter.admits(1, work, 0);
                        sync_frame_pc!(Some(instruction), next_pc, None);
                        return Ok(ScalarStep::Budget);
                    }
                    meter.usage.work += work - 1;
                    fuel = fuel.saturating_sub(work);
                    executed += 1;
                    let result = match op_u8 {
                        OP_BIND_INIT | OP_BIND_WRITE => {
                            let op = if op_u8 == OP_BIND_INIT {
                                Opcode::BindInit
                            } else {
                                Opcode::BindWrite
                            };
                            self.bind_local(&frame, op, a, b).map_err(Exit::Fault)
                        }
                        OP_CAPTURE_READ | OP_GLOBAL_READ => {
                            let value = if op_u8 == OP_CAPTURE_READ {
                                self.capture_read(&frame, b)
                            } else {
                                self.read_global(&frame, b)
                            };
                            value
                                .and_then(|v| self.write(frame.regs, Reg(a as u8), v))
                                .map_err(Exit::Fault)
                        }
                        _ => {
                            self.active.stack[reg_base + a as usize] = Value::UNINIT;
                            self.active.stack[reg_base + b as usize] = Value::UNINIT;
                            if op_u8 == OP_CLEAR3 {
                                self.active.stack[reg_base + c as usize] = Value::UNINIT;
                            }
                            Ok(())
                        }
                    };
                    if work >= 32 {
                        flush_fuel!();
                        meter.clock_steps = 0;
                        fuel = 0;
                    }
                    match result {
                        Ok(()) => {
                            pc = next_pc;
                            continue;
                        }
                        Err(Exit::Fault(kind)) => {
                            flush_fuel!();
                            sync_frame_pc!(None, next_pc, None);
                            return self.finish_fault(kind);
                        }
                        Err(Exit::Suspend) => {
                            flush_fuel!();
                            self.publish_script_frame(self.active.frames.data.len() - 1, &frame);
                            return Ok(ScalarStep::Done);
                        }
                        Err(Exit::Budget) => unreachable!("already admitted"),
                    }
                }
                OP_LOAD_INT16 => {
                    write_val(
                        &mut self.active.stack,
                        reg_base,
                        a,
                        Value::int(word.bx() as i16 as i64),
                    );
                    advance!(next_pc);
                }
                OP_LOAD_CONST => {
                    let val = match self.program.package().constants[word.bx() as usize] {
                        Const::Null => Some(Value::NULL),
                        Const::Bool(v) => Some(Value::bool(v)),
                        Const::Int(v) => Value::try_int(v),
                        Const::FloatBits(v) => Some(Value::float(f64::from_bits(v))),
                        _ => None,
                    };
                    if let Some(val) = val {
                        write_val(&mut self.active.stack, reg_base, a, val);
                        advance!(next_pc);
                    }
                }
                OP_MOVE => {
                    let value = read!(b);
                    write_val(&mut self.active.stack, reg_base, a, value);
                    advance!(next_pc);
                }
                OP_CLEAR => {
                    self.active.stack[reg_base + a as usize] = Value::UNINIT;
                    advance!(next_pc);
                }
                OP_JUMP => advance!(word.jump(pc)),
                OP_BRANCH_BOOL => {
                    let Some(flag) = read!(a).as_bool() else {
                        fault!(FaultKind::Type)
                    };
                    advance!(if flag { next_pc } else { word.branch(pc) });
                }
                OP_BRANCH_PROVIDED => {
                    advance!(if self.active.stack[reg_base + a as usize].is_uninit() {
                        next_pc
                    } else {
                        word.branch(pc)
                    });
                }
                OP_BRANCH_NULL => {
                    let cond = read!(a);
                    advance!(if cond.tag() == ValueTag::Null {
                        word.branch(pc)
                    } else {
                        next_pc
                    });
                }
                OP_FOR_RANGE_INIT => {
                    let start = read!(a);
                    let end = read!(b);
                    if start.tag() != ValueTag::Int || end.tag() != ValueTag::Int {
                        fault!(FaultKind::Type);
                    }
                    let base = reg_base + a as usize;
                    self.active.stack[base + 1] = end;
                    self.active.stack[base + 2] = Value::bool(c != 0);
                    self.active.stack[base + 3] = Value::NULL;
                    advance!(next_pc);
                }
                OP_FOR_RANGE_STEP => {
                    let cursor = read!(a);
                    let base = reg_base + a as usize;
                    if cursor.tag() == ValueTag::Null {
                        self.active.stack[base + 3] = Value::NULL;
                        advance!(word.branch(pc));
                    }
                    let (Some(n), Some(end), Some(inclusive)) = (
                        self.heap.as_int(cursor),
                        self.heap.as_int(read!(a + 1)),
                        read!(a + 2).as_bool(),
                    ) else {
                        fault!(FaultKind::Type);
                    };
                    if n > end || (n == end && !inclusive) {
                        self.active.stack[base + 3] = Value::NULL;
                        advance!(word.branch(pc));
                    }
                    let next = if n == end {
                        Value::NULL
                    } else if let Some(next) = Value::try_int(n + 1) {
                        next
                    } else {
                        let next = wide_int!(n + 1);
                        self.active.stack[base] = next;
                        self.active.stack[base + 3] = cursor;
                        pc = next_pc;
                        continue;
                    };
                    self.active.stack[base] = next;
                    self.active.stack[base + 3] = cursor;
                    advance!(next_pc);
                }
                OP_ADD | OP_SUB | OP_MUL | OP_DIV | OP_REM | OP_BIT_AND | OP_BIT_OR
                | OP_BIT_XOR | OP_SHL | OP_SHR | OP_LT | OP_LE | OP_GT | OP_GE | OP_NEG
                | OP_POS | OP_NOT | OP_BIT_NOT | OP_ADD_INT_IMM | OP_LT_INT_IMM => {
                    let left = read!(b);
                    let result = if matches!(op_u8, OP_NEG | OP_POS | OP_NOT | OP_BIT_NOT) {
                        unary(&self.heap, op_u8, left)
                    } else if matches!(op_u8, OP_ADD_INT_IMM | OP_LT_INT_IMM) {
                        let imm = Value::int(c as i8 as i64);
                        binary(
                            &self.heap,
                            if op_u8 == OP_ADD_INT_IMM {
                                OP_ADD
                            } else {
                                OP_LT
                            },
                            left,
                            imm,
                        )
                    } else {
                        let right = read!(c);
                        if op_u8 == OP_ADD
                            && left.tag() == ValueTag::Object
                            && right.tag() == ValueTag::Object
                        {
                            // String concatenation owns a resumable builder.
                            flush_fuel!();
                            sync_frame_pc!(Some(word.instruction(pc)), next_pc, None);
                            return Ok(ScalarStep::Body(Opcode::Add));
                        } else {
                            binary(&self.heap, op_u8, left, right)
                        }
                    };
                    let result = match result {
                        Ok(Scalar::Ready(value)) => {
                            write_val(&mut self.active.stack, reg_base, a, value);
                            advance!(next_pc);
                        }
                        Ok(Scalar::Wide(n)) => {
                            wide_int!(n)
                        }
                        Err(kind) => fault!(kind),
                    };
                    write_val(&mut self.active.stack, reg_base, a, result);
                    pc = next_pc;
                    continue;
                }
                OP_EQ | OP_NE => {
                    let left = read!(b);
                    let right = read!(c);
                    if left.tag() == ValueTag::Object && right.tag() == ValueTag::Object {
                        executed += 1;
                        flush_fuel!();
                        match self.compare_pair(left, right, 0, meter)? {
                            Some(Ok(equal)) => {
                                write_val(
                                    &mut self.active.stack,
                                    reg_base,
                                    a,
                                    Value::bool(equal == (op_u8 == OP_EQ)),
                                );
                                pc = next_pc;
                                fuel = compute_fuel(meter, first_step);
                                continue;
                            }
                            Some(Err(kind)) => {
                                sync_frame_pc!(None, next_pc, None);
                                return self.finish_fault(kind);
                            }
                            None => {}
                        }
                        frame.pc = Pc(pc);
                        frame.instruction_end = Pc(next_pc);
                        frame.instruction = None;
                        frame.pending = Some(Pending::Equality {
                            dest: Reg(a as u8),
                            negated: op_u8 == OP_NE,
                        });
                        self.publish_script_frame(self.active.frames.data.len() - 1, &frame);
                        return Ok(ScalarStep::Done);
                    }
                    let equal = scalar_eq(&self.heap, left, right);
                    write_val(
                        &mut self.active.stack,
                        reg_base,
                        a,
                        Value::bool(equal == (op_u8 == OP_EQ)),
                    );
                    advance!(next_pc);
                }
                OP_EQ_NUMBER => {
                    let subject = read!(b);
                    let matched = number_matches(
                        &self.heap,
                        subject,
                        &self.program.package().constants[word.index_c() as usize],
                    );
                    write_val(&mut self.active.stack, reg_base, a, Value::bool(matched));
                    advance!(next_pc);
                }
                OP_BIND_READ | OP_CELL_READ => {
                    let storage = if op_u8 == OP_CELL_READ {
                        BindingStorage::Cell(Reg(b as u8))
                    } else {
                        self.program.package().functions[func_idx].bindings[word.bx() as usize]
                            .storage
                    };
                    let raw = read!(storage.reg().0);
                    let value = match storage {
                        BindingStorage::Value(_) => raw,
                        BindingStorage::Cell(_) => match self.read_upvalue(raw) {
                            Ok(v) => v,
                            Err(e) => fault!(heap_fault(e)),
                        },
                    };
                    write_val(&mut self.active.stack, reg_base, a, value);
                    advance!(next_pc);
                }
                _ => {}
            }

            let instruction = word.instruction(pc);
            let [a, b, c] = instruction.operands;
            // Remaining operations admit their own instruction and work.
            flush_fuel!();
            if has_deadline && !first_step && !meter.next_short_step() {
                sync_frame_pc!(Some(instruction), next_pc, None);
                if meter.deadline_reached(now) {
                    return Ok(ScalarStep::Budget);
                }
            }
            first_step = false;
            let op = instruction_spec(instruction.opcode).unwrap().opcode;
            if op.is_call() || op_u8 == OP_RETURN {
                frame.pc = Pc(pc);
                frame.instruction_pc = Pc(pc);
                frame.instruction = Some(instruction);
                frame.instruction_end = Pc(next_pc);
                frame.member_symbol = None;
                let capacity = self.active.stack.capacity();
                let progressed = if op == Opcode::Return {
                    self.return_step(&mut frame, Reg(a as u8), meter)?
                } else {
                    self.call_step(&mut frame, meter, op)?
                };
                if !progressed {
                    return Ok(ScalarStep::Budget);
                }
                if capacity != self.active.stack.capacity() {
                    meter.clock_steps = 0;
                }
                let Some(Frame::Script(top)) = self.active.frames.data.last() else {
                    return Ok(ScalarStep::Done);
                };
                if top.pending.is_some() || self.active.blocked.is_some() {
                    return Ok(ScalarStep::Done);
                }
                frame = *top;
                func_id = top.code.function;
                func_idx = func_id.index();
                pc = top.pc.0;
                reg_base = top.regs.base as usize;
                cached_inst = top.instruction.filter(|_| top.instruction_pc == top.pc);
                cached_end = top.instruction_end.0;
                code_start = self.program.package().functions[func_idx].code.start() as usize;
                fuel = compute_fuel(meter, false);
                continue;
            }
            if matches!(
                op_u8,
                OP_GET_FIELD_IC | OP_SET_FIELD_IC | OP_INDEX_GET | OP_INDEX_SET | OP_ITER_ADVANCE
            ) {
                let top = self.active.frames.data.len() - 1;
                frame.pc = Pc(pc);
                frame.instruction_pc = Pc(pc);
                frame.instruction = None;
                frame.instruction_end = Pc(next_pc);
                frame.member_symbol =
                    matches!(op_u8, OP_GET_FIELD_IC | OP_SET_FIELD_IC).then_some(SymbolId(c));
                let before = meter.usage.instructions;
                let step = self.access(&mut frame, meter, op_u8, [a, b, c]);
                match step {
                    Ok(()) => {
                        pc = next_pc;
                        fuel = compute_fuel(meter, false);
                        continue;
                    }
                    Err(Exit::Suspend) => {
                        self.publish_body_frame(top, &frame);
                        return Ok(ScalarStep::Done);
                    }
                    Err(Exit::Fault(kind)) => {
                        // Reading an operand or resolving a name may fail before
                        // its full cost is known. A refused step publishes nothing.
                        if meter.usage.instructions != before || meter.take(1, 1, 0) {
                            sync_frame_pc!(None, next_pc, frame.member_symbol);
                            return self.finish_fault(kind);
                        }
                    }
                    Err(Exit::Budget) => {}
                }
                sync_frame_pc!(Some(instruction), next_pc, frame.member_symbol);
                return Ok(ScalarStep::Budget);
            }
            sync_frame_pc!(Some(instruction), next_pc, None);
            return Ok(ScalarStep::Body(op));
        }
    }

    #[inline(never)]
    fn finish_fault(&mut self, kind: FaultKind) -> Result<ScalarStep, VmError> {
        let Frame::Script(mut frame) = *self.active.frames.data.last().unwrap() else {
            unreachable!()
        };
        self.collection_fault(&mut frame, kind)?;
        let top = self.active.frames.data.len() - 1;
        self.publish_script_frame(top, &frame);
        Ok(ScalarStep::Done)
    }
}

enum Scalar {
    Ready(Value),
    Wide(i64),
}

impl Scalar {
    #[inline]
    fn int(value: i64) -> Self {
        Value::try_int(value).map_or(Self::Wide(value), Self::Ready)
    }
}

#[inline(always)]
fn unary(heap: &Heap, op: u8, v: Value) -> Result<Scalar, FaultKind> {
    Ok(match op {
        OP_NOT => Scalar::Ready(Value::bool(!v.as_bool().ok_or(FaultKind::Type)?)),
        OP_BIT_NOT => Scalar::int(!heap.as_int(v).ok_or(FaultKind::Type)?),
        OP_POS if matches!(v.tag(), ValueTag::Int | ValueTag::Float) => Scalar::Ready(v),
        OP_NEG => {
            if let Some(i) = heap.as_int(v) {
                Scalar::int(i.checked_neg().ok_or(FaultKind::Overflow)?)
            } else {
                Scalar::Ready(Value::float(-v.as_float().ok_or(FaultKind::Type)?))
            }
        }
        _ => return Err(FaultKind::Type),
    })
}

#[inline(always)]
fn binary(heap: &Heap, op: u8, a: Value, b: Value) -> Result<Scalar, FaultKind> {
    if let (Some(x), Some(y)) = (heap.as_int(a), heap.as_int(b)) {
        return Ok(Scalar::int(match op {
            OP_LT => return Ok(Scalar::Ready(Value::bool(x < y))),
            OP_LE => return Ok(Scalar::Ready(Value::bool(x <= y))),
            OP_GT => return Ok(Scalar::Ready(Value::bool(x > y))),
            OP_GE => return Ok(Scalar::Ready(Value::bool(x >= y))),
            OP_ADD => x.checked_add(y).ok_or(FaultKind::Overflow)?,
            OP_SUB => x.checked_sub(y).ok_or(FaultKind::Overflow)?,
            OP_MUL => x.checked_mul(y).ok_or(FaultKind::Overflow)?,
            OP_DIV | OP_REM => {
                if y == 0 {
                    return Err(FaultKind::DivisionByZero);
                }
                if x == i64::MIN && y == -1 {
                    return Err(FaultKind::Overflow);
                }
                if op == OP_DIV { x / y } else { x % y }
            }
            OP_BIT_AND => x & y,
            OP_BIT_OR => x | y,
            OP_BIT_XOR => x ^ y,
            OP_SHL | OP_SHR => {
                if !(0..64).contains(&y) {
                    return Err(FaultKind::Type);
                }
                if op == OP_SHL {
                    x.wrapping_shl(y as u32)
                } else {
                    x >> y
                }
            }
            _ => return Err(FaultKind::Type),
        }));
    }
    if matches!(op, OP_LT | OP_LE | OP_GT | OP_GE) {
        let x = heap.number(a).ok_or(FaultKind::Type)?;
        let y = heap.number(b).ok_or(FaultKind::Type)?;
        let order = x.compare(y);
        return Ok(Scalar::Ready(Value::bool(match op {
            OP_LT => order == Some(Ordering::Less),
            OP_LE => matches!(order, Some(Ordering::Less | Ordering::Equal)),
            OP_GT => order == Some(Ordering::Greater),
            OP_GE => matches!(order, Some(Ordering::Greater | Ordering::Equal)),
            _ => unreachable!(),
        })));
    }
    let x = heap.as_number(a).ok_or(FaultKind::Type)?;
    let y = heap.as_number(b).ok_or(FaultKind::Type)?;
    Ok(Scalar::Ready(Value::float(match op {
        OP_ADD => x + y,
        OP_SUB => x - y,
        OP_MUL => x * y,
        OP_DIV | OP_REM => {
            if y == 0.0 {
                return Err(FaultKind::DivisionByZero);
            }
            if op == OP_DIV { x / y } else { x % y }
        }
        _ => return Err(FaultKind::Type),
    })))
}
