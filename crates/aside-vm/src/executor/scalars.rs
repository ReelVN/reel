//! The dispatcher pins the current body. The scalar loop borrows its words
//! across straight-line execution, branches and arithmetic.
use super::*;
mod access;
use access::Exit;

impl ScriptFrame {
    // A running body has no suspended work. Only its cursor and stack
    // descriptors need to cross calls, not the large continuation payloads.
    #[inline]
    pub(super) fn body(&self) -> Self {
        debug_assert!(self.cold.is_none());
        self.body_unchecked()
    }

    #[inline]
    fn set_cursor(&mut self, pc: u32, end: u32) {
        self.pc = Pc(pc);
        self.instruction_end = Pc(end);
        self.member_symbol = None;
    }
}

// Opcode byte constants for single jump-table dispatch.
const OP_LOAD_CONST: u8 = Opcode::LoadConst as u8;
const OP_LOAD_INT16: u8 = Opcode::LoadInt16 as u8;
const OP_ADD_INT_IMM: u8 = Opcode::AddIntImm as u8;
const OP_LT_INT_IMM: u8 = Opcode::LtIntImm as u8;
const OP_MUL_INT_IMM: u8 = Opcode::MulIntImm as u8;
const OP_REM_INT_IMM: u8 = Opcode::RemIntImm as u8;
const OP_SUB_INT_IMM: u8 = Opcode::SubIntImm as u8;
const OP_IS: u8 = Opcode::Is as u8;
const OP_CHECK_TYPE: u8 = Opcode::CheckType as u8;
const OP_MOVE: u8 = Opcode::Move as u8;
const OP_LOAD_UNINIT: u8 = Opcode::LoadUninit as u8;
const OP_BIND_INIT: u8 = Opcode::BindInit as u8;
const OP_BIND_WRITE: u8 = Opcode::BindWrite as u8;
const OP_CELL_READ: u8 = Opcode::CellRead as u8;
const OP_CAPTURE_READ: u8 = Opcode::CaptureRead as u8;
const OP_GLOBAL_READ: u8 = Opcode::GlobalRead as u8;
const OP_JUMP: u8 = Opcode::Jump as u8;
const OP_BRANCH_BOOL: u8 = Opcode::BranchBool as u8;
const OP_BRANCH_TRUE: u8 = Opcode::BranchTrue as u8;
const OP_BRANCH_LT: u8 = Opcode::BranchLt as u8;
const OP_BRANCH_NOT_LT: u8 = Opcode::BranchNotLt as u8;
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
const OP_CALL: u8 = Opcode::Call as u8;
const OP_CALL_NO_WAIT: u8 = Opcode::CallNoWait as u8;
const OP_CALL_FAST: u8 = Opcode::CallFast as u8;
const OP_CALL_NAMED: u8 = Opcode::CallNamed as u8;
const OP_CALL_METHOD_IC: u8 = Opcode::CallMethodIC as u8;
const OP_RETURN: u8 = Opcode::Return as u8;

#[inline(always)]
const fn is_scalar_op(op_u8: u8) -> bool {
    matches!(
        op_u8,
        OP_ADD
            | OP_LOAD_INT16
            | OP_ADD_INT_IMM
            | OP_LT_INT_IMM
            | OP_MUL_INT_IMM
            | OP_REM_INT_IMM
            | OP_SUB_INT_IMM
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
            | OP_LOAD_UNINIT
            | OP_BRANCH_BOOL
            | OP_BRANCH_TRUE
            | OP_BRANCH_LT
            | OP_BRANCH_NOT_LT
            | OP_BRANCH_NULL
            | OP_BRANCH_PROVIDED
            | OP_FOR_RANGE_INIT
            | OP_FOR_RANGE_STEP
            | OP_JUMP
            | OP_CELL_READ
            | OP_EQ
            | OP_NE
            | OP_EQ_NUMBER
            | OP_BIND_INIT
            | OP_BIND_WRITE
            | OP_CHECK_TYPE
            | OP_CAPTURE_READ
            | OP_GLOBAL_READ
    )
}

#[inline(always)]
pub(super) fn write_val(stack: &mut [Value], base: usize, r: u32, v: Value) {
    stack[base + r as usize] = v;
}

impl Vm {
    #[inline(always)]
    fn local_work(&self, op: u8, function: usize, [a, b, _]: [u32; 3]) -> u64 {
        match op {
            OP_BIND_INIT | OP_BIND_WRITE => {
                let binding = &self.program.package().functions[function].bindings[a as usize];
                1 + self.type_checks.extra(binding.ty)
            }
            OP_CHECK_TYPE => 1 + self.type_checks.extra(TypeId(b)),
            OP_ITER_ADVANCE => iterators::ADVANCE_WORK,
            _ => 1,
        }
    }

    /// Run verified instructions until a suspension or a slice boundary.
    /// Executes scalar ops, synchronous field/index/dict/binding ops, and
    /// inline script Call/Return directly against `TaskState.stack` and
    /// function-local word slices using a local fuel counter.
    #[allow(unused_assignments)]
    pub(super) fn run_body_loop(
        &mut self,
        frame: &mut ScriptFrame,
        meter: &mut Meter,
        now: &mut dyn FnMut() -> u64,
    ) -> Result<bool, VmError> {
        let mut func_idx = frame.code.function.index();
        let mut code = self.functions.code(func_idx);
        let mut pc = frame.pc.0;
        let mut reg_base = frame.regs.base as usize;

        let has_deadline = meter.budget.deadline_ns.is_some();
        let mut executed: u64 = 0;

        let compute_fuel = |meter: &Meter, first: bool| -> u64 {
            let rem_inst = u64::from(
                meter
                    .budget
                    .instructions
                    .saturating_sub(meter.usage.instructions),
            );
            let rem_work = meter.budget.work.saturating_sub(meter.usage.work);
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
            ($end:expr, $sym:expr) => {
                if let Some(Frame::Script(stored)) = self.active.frames.data.last_mut() {
                    stored.pc = Pc(pc);
                    stored.instruction_end = Pc($end);
                    stored.member_symbol = $sym;
                }
            };
        }

        macro_rules! fault {
            ($kind:expr) => {{
                executed += 1;
                flush_fuel!();
                sync_frame_pc!(pc, None);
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
            if fuel == 0 {
                flush_fuel!();
                let rem_inst = meter
                    .budget
                    .instructions
                    .saturating_sub(meter.usage.instructions);
                let rem_work = meter.budget.work.saturating_sub(meter.usage.work);
                if has_deadline && !first_step && meter.clock_steps == 0 {
                    sync_frame_pc!(pc, None);
                    if meter.deadline_reached(now) {
                        return Ok(false);
                    }
                    first_step = true;
                    fuel = compute_fuel(meter, true);
                }
                if rem_inst == 0 || rem_work == 0 {
                    let word = code.word(pc as usize);
                    let op_u8 = word.opcode();
                    let next_pc = word.end(pc);
                    if is_scalar_op(op_u8) {
                        let instruction = word.instruction(pc);
                        meter.admits(1, self.local_work(op_u8, func_idx, instruction.operands), 0);
                        sync_frame_pc!(next_pc, None);
                        return Ok(false);
                    }
                    return self.run_starved_non_scalar(frame, meter, pc, word);
                } else if fuel == 0 {
                    fuel = compute_fuel(meter, first_step);
                }
            }

            let word = code.word(pc as usize);

            let op_u8 = word.opcode();
            let next_pc = word.end(pc);
            let [a, b, c] = word.registers();
            // A boxed integer pays for its instruction and allocation together.
            // Keep both the cursor and the destination intact on a budget yield.
            macro_rules! wide_int {
                ($number:expr) => {{
                    flush_fuel!();
                    if !meter.take(1, 1, self.heap.object_allocation_bytes(1)) {
                        sync_frame_pc!(next_pc, None);
                        return Ok(false);
                    }
                    first_step = false;
                    fuel = compute_fuel(meter, false);
                    match self.heap.int($number) {
                        Ok(value) => value,
                        Err(error) => {
                            sync_frame_pc!(next_pc, None);
                            return self.finish_fault(heap_fault(error));
                        }
                    }
                }};
            }
            match op_u8 {
                OP_BIND_INIT | OP_BIND_WRITE | OP_CAPTURE_READ | OP_GLOBAL_READ | OP_CHECK_TYPE => {
                    let instruction = word.instruction(pc);
                    let [a, b, _] = instruction.operands;
                    let work = self.local_work(op_u8, func_idx, instruction.operands);
                    if work > meter.budget.work - meter.usage.work - executed {
                        flush_fuel!();
                        meter.admits(1, work, 0);
                        sync_frame_pc!(next_pc, None);
                        return Ok(false);
                    }
                    meter.usage.work += work - 1;
                    fuel = fuel.saturating_sub(work);
                    executed += 1;
                    let result = match op_u8 {
                        OP_CHECK_TYPE => self
                            .read(frame.regs, Reg(a as u8))
                            .and_then(|value| self.check_type(TypeId(b), value))
                            .map_err(Exit::Fault),
                        OP_BIND_INIT | OP_BIND_WRITE => {
                            let op = if op_u8 == OP_BIND_INIT {
                                Opcode::BindInit
                            } else {
                                Opcode::BindWrite
                            };
                            self.bind_local(frame, op, a, b).map_err(Exit::Fault)
                        }
                        _ => {
                            let value = if op_u8 == OP_CAPTURE_READ {
                                self.capture_read(frame, b)
                            } else {
                                self.read_global(frame, b)
                            };
                            value
                                .and_then(|v| self.write(frame.regs, Reg(a as u8), v))
                                .map_err(Exit::Fault)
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
                            code = self.functions.code(func_idx);
                            continue;
                        }
                        Err(Exit::Fault(kind)) => {
                            flush_fuel!();
                            sync_frame_pc!(next_pc, None);
                            return self.finish_fault(kind);
                        }
                        Err(Exit::Suspend) => {
                            flush_fuel!();
                            self.publish_script_frame(self.active.frames.data.len() - 1, frame);
                            return Ok(true);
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
                OP_LOAD_UNINIT => {
                    self.active.stack[reg_base + a as usize] = Value::UNINIT;
                    advance!(next_pc);
                }
                OP_JUMP => advance!(word.jump(pc)),
                OP_BRANCH_LT | OP_BRANCH_NOT_LT => {
                    let left = read!(a);
                    let right = read!(b);
                    let flag = match binary(&self.heap, OP_LT, left, right) {
                        Ok(Scalar::Ready(value)) => value.as_bool().unwrap(),
                        Err(kind) => fault!(kind),
                        Ok(Scalar::Wide(_)) => unreachable!(),
                    };
                    advance!(if flag == (op_u8 == OP_BRANCH_LT) {
                        word.compare_branch(pc)
                    } else {
                        next_pc
                    });
                }
                OP_BRANCH_BOOL | OP_BRANCH_TRUE => {
                    let Some(flag) = read!(a).as_bool() else {
                        fault!(FaultKind::Type)
                    };
                    advance!(if flag == (op_u8 == OP_BRANCH_TRUE) {
                        word.branch(pc)
                    } else {
                        next_pc
                    });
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
                        advance!(next_pc);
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
                        advance!(next_pc);
                    }
                    let next = if n == end {
                        Value::NULL
                    } else if let Some(next) = Value::try_int(n + 1) {
                        next
                    } else {
                        let next = wide_int!(n + 1);
                        self.active.stack[base] = next;
                        self.active.stack[base + 3] = cursor;
                        pc = word.branch(pc);
                        continue;
                    };
                    self.active.stack[base] = next;
                    self.active.stack[base + 3] = cursor;
                    advance!(word.branch(pc));
                }
                OP_ADD | OP_SUB | OP_MUL | OP_DIV | OP_REM | OP_BIT_AND | OP_BIT_OR
                | OP_BIT_XOR | OP_SHL | OP_SHR | OP_LT | OP_LE | OP_GT | OP_GE | OP_NEG
                | OP_POS | OP_NOT | OP_BIT_NOT | OP_ADD_INT_IMM | OP_LT_INT_IMM
                | OP_MUL_INT_IMM | OP_REM_INT_IMM | OP_SUB_INT_IMM => {
                    let left = read!(b);
                    let result = if matches!(op_u8, OP_NEG | OP_POS | OP_NOT | OP_BIT_NOT) {
                        unary(&self.heap, op_u8, left)
                    } else if matches!(op_u8, OP_ADD_INT_IMM..=OP_SUB_INT_IMM) {
                        let op = match op_u8 {
                            OP_ADD_INT_IMM => OP_ADD,
                            OP_LT_INT_IMM => OP_LT,
                            OP_MUL_INT_IMM => OP_MUL,
                            OP_REM_INT_IMM => OP_REM,
                            _ => OP_SUB,
                        };
                        binary(&self.heap, op, left, Value::int(c as i8 as i64))
                    } else {
                        let right = read!(c);
                        if op_u8 == OP_ADD
                            && left.tag() == ValueTag::Object
                            && right.tag() == ValueTag::Object
                        {
                            // String concatenation owns a resumable builder.
                            flush_fuel!();
                            frame.set_cursor(pc, next_pc);
                            return self.script_body_decoded_step(
                                frame,
                                meter,
                                Opcode::Add,
                                [a, b, c],
                            );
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
                                code = self.functions.code(func_idx);
                                continue;
                            }
                            Some(Err(kind)) => {
                                sync_frame_pc!(next_pc, None);
                                return self.finish_fault(kind);
                            }
                            None => {}
                        }
                        frame.pc = Pc(pc);
                        frame.instruction_end = Pc(next_pc);
                        frame.set_pending(Some(Pending::Equality {
                            dest: Reg(a as u8),
                            negated: op_u8 == OP_NE,
                        }));
                        self.publish_script_frame(self.active.frames.data.len() - 1, frame);
                        return Ok(true);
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
                OP_CELL_READ => {
                    let raw = read!(b);
                    let value = match self.read_upvalue(raw) {
                        Ok(v) => v,
                        Err(e) => fault!(heap_fault(e)),
                    };
                    write_val(&mut self.active.stack, reg_base, a, value);
                    advance!(next_pc);
                }
                OP_GET_FIELD_IC => {
                    let object = self.active.stack[reg_base + b as usize];
                    if object.tag() == ValueTag::Object
                        && let Ok(read) = self.heap.read_object(object)
                        && read.kind() == ObjectKind::Dict
                    {
                        let sym = word.index_c();
                        let name = self.program.package().symbols[sym as usize].as_str();
                        if name.len() < 32 {
                            let v = read.info().structure_version;
                            let hint =
                                self.member_hints
                                    .probe(frame.code.function, Pc(pc), object, v);
                            if let Some((position, Some(value), hit, probe_work)) = self
                                .heap
                                .dict_point(read, Value::NULL, Some(name), hint, false)
                            {
                                if !hit {
                                    self.member_hints.remember(
                                        frame.code.function,
                                        Pc(pc),
                                        position,
                                        object,
                                        v,
                                    );
                                }
                                let extra = probe_work.saturating_sub(1);
                                if extra == 0 {
                                    write_val(&mut self.active.stack, reg_base, a, value);
                                    advance!(next_pc);
                                } else {
                                    flush_fuel!();
                                    if has_deadline && !first_step {
                                        meter.next_short_step();
                                    }
                                    first_step = false;
                                    if meter.take(1, 1 + extra, 0) {
                                        write_val(&mut self.active.stack, reg_base, a, value);
                                        pc = next_pc;
                                        fuel = compute_fuel(meter, false);
                                        continue;
                                    }
                                    meter.charge_rejected_probe(probe_work);
                                    sync_frame_pc!(next_pc, Some(SymbolId(sym)));
                                    return Ok(false);
                                }
                            }
                        }
                    }
                }
                OP_SET_FIELD_IC => {
                    if !frame.context.derived && (frame.effects.0 & Effects::WRITE != 0) {
                        let object = self.active.stack[reg_base + a as usize];
                        let replacement = self.active.stack[reg_base + b as usize];
                        if object.tag() == ValueTag::Object
                            && !replacement.is_uninit()
                            && let Ok(read) = self.heap.read_object(object)
                            && read.kind() == ObjectKind::Dict
                            && !read.readonly_collection()
                        {
                            let sym = word.index_c();
                            let name = self.program.package().symbols[sym as usize].as_str();
                            if name.len() < 32 {
                                let v = read.info().structure_version;
                                let hint =
                                    self.member_hints
                                        .probe(frame.code.function, Pc(pc), object, v);
                                if let Some((position, Some(_), hit, probe_work)) = self
                                    .heap
                                    .dict_point(read, Value::NULL, Some(name), hint, true)
                                {
                                    if !hit {
                                        self.member_hints.remember(
                                            frame.code.function,
                                            Pc(pc),
                                            position,
                                            object,
                                            v,
                                        );
                                    }
                                    let extra = probe_work.saturating_sub(1);
                                    if extra == 0 {
                                        if self
                                            .heap
                                            .dict_overwrite_plain(object, position, replacement)
                                            .is_ok()
                                        {
                                            advance!(next_pc);
                                        }
                                    } else {
                                        flush_fuel!();
                                        if has_deadline && !first_step {
                                            meter.next_short_step();
                                        }
                                        first_step = false;
                                        if meter.take(1, 1 + extra, 0) {
                                            if self
                                                .heap
                                                .dict_overwrite_plain(object, position, replacement)
                                                .is_ok()
                                            {
                                                pc = next_pc;
                                                fuel = compute_fuel(meter, false);
                                                continue;
                                            }
                                        } else {
                                            meter.charge_rejected_probe(probe_work);
                                            sync_frame_pc!(next_pc, Some(SymbolId(sym)));
                                            return Ok(false);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                OP_INDEX_GET if !self.heap.reactive_evaluating() => {
                    let object = self.active.stack[reg_base + b as usize];
                    let index = self.active.stack[reg_base + word.index_c() as usize];
                    if object.tag() == ValueTag::Object
                        && let Some(pos) = self.heap.as_int(index)
                        && let Ok(pos) = u32::try_from(pos)
                        && let Ok(read) = self.heap.read_object(object)
                        && read.kind() == ObjectKind::Array
                        && pos < read.len()
                        && let Ok(value) = read.sequence_get(pos)
                    {
                        write_val(&mut self.active.stack, reg_base, a, value);
                        advance!(next_pc);
                    }
                }
                _ => {}
            }

            // Remaining operations admit their own instruction and work.
            flush_fuel!();
            if has_deadline && !first_step && !meter.next_short_step() {
                sync_frame_pc!(next_pc, None);
                if meter.deadline_reached(now) {
                    return Ok(false);
                }
            }
            first_step = false;
            if op_u8 == OP_IS {
                let ty = TypeId(word.index_c());
                let value = self.read(frame.regs, Reg(b as u8));
                // A match arm only pays to inspect payload bytes after the
                // string kind and length match. The heap is borrowed until commit.
                let literal = match &self.program.package().types[ty.index()] {
                    TypeDef::StringLiteral(text) => {
                        let bytes = value.ok().and_then(|v| {
                            types::matching_string(&self.heap, v, text.len())
                                .ok()
                                .flatten()
                        });
                        Some((text.as_bytes(), bytes))
                    }
                    _ => None,
                };
                let work = match literal {
                    Some((_, bytes)) => 2 + bytes.map_or(0, |s| s.len() as u64),
                    None => 1 + self.type_checks.extra(ty),
                };
                if !meter.take(1, work, 0) {
                    sync_frame_pc!(next_pc, None);
                    return Ok(false);
                }
                let value = match value {
                    Ok(value) => value,
                    Err(kind) => {
                        sync_frame_pc!(next_pc, None);
                        return self.finish_fault(kind);
                    }
                };
                let accepted = match literal {
                    Some((expected, bytes)) => bytes == Some(expected),
                    None => self.check_type(ty, value).is_ok(),
                };
                write_val(&mut self.active.stack, reg_base, a, Value::bool(accepted));
                pc = next_pc;
                fuel = compute_fuel(meter, false);
                continue;
            }
            if matches!(
                op_u8,
                OP_GET_FIELD_IC | OP_SET_FIELD_IC | OP_INDEX_GET | OP_INDEX_SET | OP_ITER_ADVANCE
            ) {
                let c = word.index_c();
                frame.pc = Pc(pc);
                frame.instruction_end = Pc(next_pc);
                frame.member_symbol =
                    matches!(op_u8, OP_GET_FIELD_IC | OP_SET_FIELD_IC).then_some(SymbolId(c));
                let before = meter.usage.instructions;
                // Resolving a derived property can push an observer. Publish
                // the suspended cursor back to the caller, never the observer.
                let top = self.active.frames.data.len() - 1;
                let traversal_before = self.heap.property_traversal_work();
                let step = self.access(frame, meter, op_u8, [a, b, c]);
                let traversal_delta = self
                    .heap
                    .property_traversal_work()
                    .saturating_sub(traversal_before);
                let extra = traversal_delta.saturating_sub(meter.take_pre_admitted_invalidation());
                meter.charge_extra_work(extra);
                match step {
                    Ok(()) => {
                        pc = next_pc;
                        fuel = compute_fuel(meter, false);
                        code = self.functions.code(func_idx);
                        continue;
                    }
                    Err(Exit::Suspend) => {
                        self.publish_body_frame(top, frame);
                        return Ok(true);
                    }
                    Err(Exit::Fault(kind)) => {
                        // Reading an operand or resolving a name may fail before
                        // its full cost is known. A refused step publishes nothing.
                        if meter.usage.instructions != before || meter.take(1, 1, 0) {
                            sync_frame_pc!(next_pc, frame.member_symbol);
                            return self.finish_fault(kind);
                        }
                    }
                    Err(Exit::Budget) => {}
                }
                sync_frame_pc!(next_pc, frame.member_symbol);
                return Ok(false);
            }
            if matches!(
                op_u8,
                OP_RETURN
                    | OP_CALL
                    | OP_CALL_FAST
                    | OP_CALL_NAMED
                    | OP_CALL_NO_WAIT
                    | OP_CALL_METHOD_IC
            ) {
                frame.pc = Pc(pc);
                frame.instruction_end = Pc(next_pc);
                frame.member_symbol = None;
                let capacity = self.active.stack.capacity();
                let progressed = if op_u8 == OP_RETURN {
                    self.return_step(frame, Reg(a as u8), meter)?
                } else {
                    let op = match op_u8 {
                        OP_CALL_FAST => Opcode::CallFast,
                        OP_CALL => Opcode::Call,
                        OP_CALL_METHOD_IC => Opcode::CallMethodIC,
                        OP_CALL_NAMED => Opcode::CallNamed,
                        _ => Opcode::CallNoWait,
                    };
                    self.call_step(frame, meter, op, Reg(a as u8), DescriptorId(word.bx()))?
                };
                if !progressed {
                    return Ok(false);
                }
                if capacity != self.active.stack.capacity() {
                    meter.clock_steps = 0;
                }
                let Some(Frame::Script(top)) = self.active.frames.data.last() else {
                    return Ok(true);
                };
                if top.has_pending() || self.active.blocked.is_some() {
                    return Ok(true);
                }
                *frame = top.body();
                if self.functions.paged() && frame.code.function.index() != func_idx {
                    self.functions
                        .select(frame.code.function, &self.active, &self.tasks.data)?;
                }
                func_idx = frame.code.function.index();
                code = self.functions.code(func_idx);
                pc = top.pc.0;
                reg_base = top.regs.base as usize;
                fuel = compute_fuel(meter, false);
                continue;
            }
            let instruction = word.instruction(pc);
            let op = instruction_spec(instruction.opcode).unwrap().opcode;
            frame.set_cursor(pc, next_pc);
            return self.script_body_decoded_step(frame, meter, op, instruction.operands);
        }
    }

    #[cold]
    fn run_starved_non_scalar(
        &mut self,
        frame: &mut ScriptFrame,
        meter: &mut Meter,
        pc: u32,
        word: Word,
    ) -> Result<bool, VmError> {
        let op_u8 = word.opcode();
        let next_pc = word.end(pc);
        let [a, b, _] = word.registers();
        if op_u8 == OP_IS {
            let ty = TypeId(word.index_c());
            let value = self.read(frame.regs, Reg(b as u8));
            let literal = match &self.program.package().types[ty.index()] {
                TypeDef::StringLiteral(text) => {
                    let bytes = value.ok().and_then(|v| {
                        types::matching_string(&self.heap, v, text.len())
                            .ok()
                            .flatten()
                    });
                    Some((text.as_bytes(), bytes))
                }
                _ => None,
            };
            let work = match literal {
                Some((_, bytes)) => 2 + bytes.map_or(0, |s| s.len() as u64),
                None => 1 + self.type_checks.extra(ty),
            };
            meter.admits(1, work, 0);
            if let Some(Frame::Script(stored)) = self.active.frames.data.last_mut() {
                stored.pc = Pc(pc);
                stored.instruction_end = Pc(next_pc);
                stored.member_symbol = None;
            }
            return Ok(false);
        }
        if matches!(
            op_u8,
            OP_GET_FIELD_IC | OP_SET_FIELD_IC | OP_INDEX_GET | OP_INDEX_SET
        ) {
            let c = word.index_c();
            frame.pc = Pc(pc);
            frame.instruction_end = Pc(next_pc);
            frame.member_symbol =
                matches!(op_u8, OP_GET_FIELD_IC | OP_SET_FIELD_IC).then_some(SymbolId(c));
            let _ = self.access(frame, meter, op_u8, [a, b, c]);
            if let Some(Frame::Script(stored)) = self.active.frames.data.last_mut() {
                stored.pc = Pc(pc);
                stored.instruction_end = Pc(next_pc);
                stored.member_symbol = frame.member_symbol;
            }
            return Ok(false);
        }
        if matches!(
            op_u8,
            OP_RETURN
                | OP_CALL
                | OP_CALL_FAST
                | OP_CALL_NAMED
                | OP_CALL_NO_WAIT
                | OP_CALL_METHOD_IC
        ) {
            frame.pc = Pc(pc);
            frame.instruction_end = Pc(next_pc);
            frame.member_symbol = None;
            if op_u8 == OP_RETURN {
                return self.return_step(frame, Reg(a as u8), meter);
            }
            let op = match op_u8 {
                OP_CALL_FAST => Opcode::CallFast,
                OP_CALL => Opcode::Call,
                OP_CALL_METHOD_IC => Opcode::CallMethodIC,
                OP_CALL_NAMED => Opcode::CallNamed,
                _ => Opcode::CallNoWait,
            };
            return self.call_step(frame, meter, op, Reg(a as u8), DescriptorId(word.bx()));
        }
        let instruction = word.instruction(pc);
        let op = instruction_spec(instruction.opcode).unwrap().opcode;
        frame.set_cursor(pc, next_pc);
        self.script_body_decoded_step(frame, meter, op, instruction.operands)
    }

    #[inline(never)]
    fn finish_fault(&mut self, kind: FaultKind) -> Result<bool, VmError> {
        let Frame::Script(stored) = self.active.frames.data.last_mut().unwrap() else {
            unreachable!()
        };
        let mut frame = stored.take_for_resume();
        self.collection_fault(&mut frame, kind)?;
        let top = self.active.frames.data.len() - 1;
        self.publish_script_frame(top, &mut frame);
        Ok(true)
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
