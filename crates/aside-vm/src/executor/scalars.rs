//! Unified fuel-metered canonical Body interpreter loop operating directly on
//! contiguous `TaskState.stack` slices and resident `CodePage` byte slices.
use super::*;
mod access;
use access::Exit;

#[derive(Clone, Copy)]
pub(super) enum ScalarStep {
    Done,
    General,
    Body(Opcode),
    Budget,
}

// Opcode byte constants for single jump-table dispatch.
const OP_LOAD_CONST: u8 = Opcode::LoadConst as u8;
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
const OP_MEMBER_GET: u8 = Opcode::MemberGet as u8;
const OP_MEMBER_SET: u8 = Opcode::MemberSet as u8;
const OP_INDEX_GET: u8 = Opcode::IndexGet as u8;
const OP_INDEX_SET: u8 = Opcode::IndexSet as u8;
const OP_ITER_ADVANCE: u8 = Opcode::IterAdvance as u8;
const OP_CALL: u8 = Opcode::Call as u8;
const OP_CALL_NO_WAIT: u8 = Opcode::CallNoWait as u8;
const OP_RETURN: u8 = Opcode::Return as u8;

#[inline(always)]
fn write_scalar(stack: &mut [Value], base: usize, r: u32, v: Value) {
    stack[base + r as usize] = v;
}

#[inline(always)]
pub(super) fn write_val(stack: &mut [Value], heap: &mut Heap, base: usize, r: u32, v: Value) {
    if heap.gc_marking() {
        heap.shade_value(v);
    }
    stack[base + r as usize] = v;
}

impl Vm {
    pub(super) fn scalar_step_clocked(
        &mut self,
        meter: &mut Meter,
        now: &mut dyn FnMut() -> u64,
    ) -> Result<ScalarStep, VmError> {
        self.run_body_loop(meter, None, now)
    }

    pub(super) fn scalar_working_step(
        &mut self,
        working: &mut ScriptFrame,
        meter: &mut Meter,
        now: &mut dyn FnMut() -> u64,
    ) -> Result<ScalarStep, VmError> {
        self.run_body_loop(meter, Some(working), now)
    }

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

    /// Single tight canonical interpreter loop for `ScriptPhase::Body`.
    /// Executes scalar ops, synchronous field/index/dict/binding ops, and
    /// inline script Call/Return directly against `TaskState.stack` and
    /// resident `CodePage` slices using a local fuel counter.
    #[allow(unused_assignments)]
    fn run_body_loop(
        &mut self,
        meter: &mut Meter,
        mut working: Option<&mut ScriptFrame>,
        now: &mut dyn FnMut() -> u64,
    ) -> Result<ScalarStep, VmError> {
        let top_idx = self.active.frames.data.len() - 1;
        let Some(Frame::Script(mut frame)) = self.active.frames.data.get(top_idx).copied() else {
            return Ok(ScalarStep::General);
        };
        if !matches!(frame.phase, ScriptPhase::Body) {
            return Ok(ScalarStep::General);
        }

        let mut func_id = frame.code.function;
        let mut func_idx = func_id.index();
        let mut pc = frame.pc.0;
        let mut reg_base = frame.regs.base as usize;
        let mut synchronous = frame.dict_work.is_none();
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
                    if let Some(w) = working.as_deref_mut() {
                        *w = *stored;
                    }
                }
            };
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

            // Fast decode directly from resident CodePage slice (no Instruction allocation, no spec lookup).
            let (op_u8, a, b, c, next_pc) = if let Some(inst) = cached_inst.take() {
                (
                    inst.opcode as u8,
                    inst.operands[0],
                    inst.operands[1],
                    inst.operands[2],
                    cached_end,
                )
            } else {
                let global = code_start + pc as usize;
                if let Some((page_base, bytes)) = self.code_window.page_bytes()
                    && global >= page_base
                    && (global - page_base + 4) * 4 <= bytes.len()
                {
                    CompactCode::decode_page_at(bytes, global - page_base, pc)
                } else {
                    flush_fuel!();
                    let Some((inst, end)) = self.program.package().functions[func_idx]
                        .code
                        .fetch_budgeted(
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
                        cached_inst = Some(inst);
                        cached_end = end as u32;
                        continue;
                    }
                    (
                        inst.opcode as u8,
                        inst.operands[0],
                        inst.operands[1],
                        inst.operands[2],
                        end as u32,
                    )
                }
            };

            let instruction = Instruction {
                opcode: u16::from(op_u8),
                flags: 0,
                operands: [a, b, c],
            };
            match op_u8 {
                _ if budget_starved => {
                    if matches!(
                        op_u8,
                        OP_ITER_ADVANCE
                            | OP_BIND_INIT
                            | OP_BIND_WRITE
                            | OP_CAPTURE_READ
                            | OP_GLOBAL_READ
                            | OP_CLEAR2
                            | OP_CLEAR3
                    ) {
                        meter.admits(1, self.local_work(op_u8, func_idx, a), 0);
                        sync_frame_pc!(Some(instruction), next_pc, None);
                        return Ok(ScalarStep::Budget);
                    }
                }
                OP_BIND_INIT | OP_BIND_WRITE | OP_CAPTURE_READ | OP_GLOBAL_READ
                | OP_ITER_ADVANCE | OP_CLEAR2 | OP_CLEAR3 => {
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
                                .and_then(|v| self.write(frame.regs, Reg(a), v))
                                .map_err(Exit::Fault)
                        }
                        OP_ITER_ADVANCE => {
                            self.iter_advance(&mut frame, [a, b, c], Pc(pc), Pc(next_pc))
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
                            return self.finish_fault(kind, working);
                        }
                        Err(Exit::Suspend) => {
                            flush_fuel!();
                            self.publish_script_frame(self.active.frames.data.len() - 1, &frame);
                            if let Some(working) = working {
                                *working = frame;
                            }
                            return Ok(ScalarStep::Done);
                        }
                        Err(Exit::Budget) => unreachable!("already admitted"),
                    }
                }
                OP_LOAD_CONST => {
                    let val = match self.program.package().constants[b as usize] {
                        Const::Null => Some(Value::NULL),
                        Const::Bool(v) => Some(Value::bool(v)),
                        Const::Int(v) => Some(Value::int(v)),
                        Const::FloatBits(v) => Some(Value::float(f64::from_bits(v))),
                        _ => None,
                    };
                    if let Some(val) = val {
                        write_scalar(&mut self.active.stack, reg_base, a, val);
                        fuel -= 1;
                        executed += 1;
                        pc = next_pc;
                        continue;
                    }
                }
                OP_MOVE => {
                    let v = self.active.stack[reg_base + b as usize];
                    if !v.is_uninit() {
                        write_val(&mut self.active.stack, &mut self.heap, reg_base, a, v);
                        fuel -= 1;
                        executed += 1;
                        pc = next_pc;
                        continue;
                    }
                }
                OP_CLEAR => {
                    self.active.stack[reg_base + a as usize] = Value::UNINIT;
                    fuel -= 1;
                    executed += 1;
                    pc = next_pc;
                    continue;
                }
                OP_JUMP => {
                    fuel -= 1;
                    executed += 1;
                    pc = a;
                    continue;
                }
                OP_BRANCH_BOOL => {
                    let cond = self.active.stack[reg_base + a as usize];
                    if let Some(flag) = cond.as_bool() {
                        fuel -= 1;
                        executed += 1;
                        pc = if flag { b } else { c };
                        continue;
                    }
                }
                OP_BRANCH_NULL => {
                    let cond = self.active.stack[reg_base + a as usize];
                    if !cond.is_uninit() {
                        fuel -= 1;
                        executed += 1;
                        pc = if cond.tag() == ValueTag::Null { b } else { c };
                        continue;
                    }
                }
                OP_ADD => {
                    let l = self.active.stack[reg_base + b as usize];
                    let r = self.active.stack[reg_base + c as usize];
                    if let (Some(x), Some(y)) = (l.as_int(), r.as_int()) {
                        if let Some(res) = x.checked_add(y) {
                            write_scalar(&mut self.active.stack, reg_base, a, Value::int(res));
                            fuel -= 1;
                            executed += 1;
                            pc = next_pc;
                            continue;
                        }
                    } else if let (Some(x), Some(y)) = (l.as_float(), r.as_float()) {
                        write_scalar(&mut self.active.stack, reg_base, a, Value::float(x + y));
                        fuel -= 1;
                        executed += 1;
                        pc = next_pc;
                        continue;
                    } else if l.tag() != ValueTag::Object
                        && r.tag() != ValueTag::Object
                        && !l.is_uninit()
                        && !r.is_uninit()
                        && let Ok(res) = binary(Opcode::Add, l, r)
                    {
                        write_scalar(&mut self.active.stack, reg_base, a, res);
                        fuel -= 1;
                        executed += 1;
                        pc = next_pc;
                        continue;
                    }
                }
                OP_SUB => {
                    let l = self.active.stack[reg_base + b as usize];
                    let r = self.active.stack[reg_base + c as usize];
                    if let (Some(x), Some(y)) = (l.as_int(), r.as_int()) {
                        if let Some(res) = x.checked_sub(y) {
                            write_scalar(&mut self.active.stack, reg_base, a, Value::int(res));
                            fuel -= 1;
                            executed += 1;
                            pc = next_pc;
                            continue;
                        }
                    } else if let (Some(x), Some(y)) = (l.as_float(), r.as_float()) {
                        write_scalar(&mut self.active.stack, reg_base, a, Value::float(x - y));
                        fuel -= 1;
                        executed += 1;
                        pc = next_pc;
                        continue;
                    } else if !l.is_uninit()
                        && !r.is_uninit()
                        && let Ok(res) = binary(Opcode::Sub, l, r)
                    {
                        write_scalar(&mut self.active.stack, reg_base, a, res);
                        fuel -= 1;
                        executed += 1;
                        pc = next_pc;
                        continue;
                    }
                }
                OP_MUL => {
                    let l = self.active.stack[reg_base + b as usize];
                    let r = self.active.stack[reg_base + c as usize];
                    if let (Some(x), Some(y)) = (l.as_int(), r.as_int()) {
                        if let Some(res) = x.checked_mul(y) {
                            write_scalar(&mut self.active.stack, reg_base, a, Value::int(res));
                            fuel -= 1;
                            executed += 1;
                            pc = next_pc;
                            continue;
                        }
                    } else if let (Some(x), Some(y)) = (l.as_float(), r.as_float()) {
                        write_scalar(&mut self.active.stack, reg_base, a, Value::float(x * y));
                        fuel -= 1;
                        executed += 1;
                        pc = next_pc;
                        continue;
                    } else if !l.is_uninit()
                        && !r.is_uninit()
                        && let Ok(res) = binary(Opcode::Mul, l, r)
                    {
                        write_scalar(&mut self.active.stack, reg_base, a, res);
                        fuel -= 1;
                        executed += 1;
                        pc = next_pc;
                        continue;
                    }
                }
                OP_LT | OP_LE | OP_GT | OP_GE => {
                    let l = self.active.stack[reg_base + b as usize];
                    let r = self.active.stack[reg_base + c as usize];
                    if let (Some(x), Some(y)) = (l.as_int(), r.as_int()) {
                        let res = match op_u8 {
                            OP_LT => x < y,
                            OP_LE => x <= y,
                            OP_GT => x > y,
                            _ => x >= y,
                        };
                        write_scalar(&mut self.active.stack, reg_base, a, Value::bool(res));
                        fuel -= 1;
                        executed += 1;
                        pc = next_pc;
                        continue;
                    } else if let (Some(x), Some(y)) = (l.as_float(), r.as_float()) {
                        let res = match op_u8 {
                            OP_LT => x < y,
                            OP_LE => x <= y,
                            OP_GT => x > y,
                            _ => x >= y,
                        };
                        write_scalar(&mut self.active.stack, reg_base, a, Value::bool(res));
                        fuel -= 1;
                        executed += 1;
                        pc = next_pc;
                        continue;
                    }
                    let op = instruction_spec(u16::from(op_u8)).unwrap().opcode;
                    if !l.is_uninit()
                        && !r.is_uninit()
                        && let Ok(res) = binary(op, l, r)
                    {
                        write_scalar(&mut self.active.stack, reg_base, a, res);
                        fuel -= 1;
                        executed += 1;
                        pc = next_pc;
                        continue;
                    }
                }
                OP_DIV | OP_REM | OP_BIT_AND | OP_BIT_OR | OP_BIT_XOR | OP_SHL | OP_SHR => {
                    let l = self.active.stack[reg_base + b as usize];
                    let r = self.active.stack[reg_base + c as usize];
                    let op = instruction_spec(u16::from(op_u8)).unwrap().opcode;
                    if !l.is_uninit()
                        && !r.is_uninit()
                        && l.tag() != ValueTag::Object
                        && r.tag() != ValueTag::Object
                        && let Ok(res) = binary(op, l, r)
                    {
                        write_scalar(&mut self.active.stack, reg_base, a, res);
                        fuel -= 1;
                        executed += 1;
                        pc = next_pc;
                        continue;
                    }
                }
                OP_EQ | OP_NE if synchronous => {
                    let l = self.active.stack[reg_base + b as usize];
                    let r = self.active.stack[reg_base + c as usize];
                    if !l.is_uninit() && !r.is_uninit() {
                        let l_obj = l.tag() == ValueTag::Object;
                        let r_obj = r.tag() == ValueTag::Object;
                        let equal = if l_obj && r_obj {
                            self.point_equality(l, r)
                        } else if l_obj != r_obj {
                            Some(false)
                        } else if let (Some(x), Some(y)) = (l.as_int(), r.as_int()) {
                            Some(x == y)
                        } else if let (Some(x), Some(y)) = (l.as_float(), r.as_float()) {
                            Some(x == y)
                        } else if matches!(l.tag(), ValueTag::Int | ValueTag::Float)
                            && matches!(r.tag(), ValueTag::Int | ValueTag::Float)
                        {
                            Some(l.numeric_cmp(r) == Some(Ordering::Equal))
                        } else {
                            Some(l.same_bits(r))
                        };
                        if let Some(equal) = equal {
                            write_scalar(
                                &mut self.active.stack,
                                reg_base,
                                a,
                                Value::bool(equal == (op_u8 == OP_EQ)),
                            );
                            fuel -= 1;
                            executed += 1;
                            pc = next_pc;
                            continue;
                        }
                    }
                }
                OP_EQ_NUMBER => {
                    let v = self.active.stack[reg_base + b as usize];
                    if !v.is_uninit() {
                        let matched =
                            number_matches(v, &self.program.package().constants[c as usize]);
                        write_scalar(&mut self.active.stack, reg_base, a, Value::bool(matched));
                        fuel -= 1;
                        executed += 1;
                        pc = next_pc;
                        continue;
                    }
                }
                OP_NEG | OP_POS | OP_NOT | OP_BIT_NOT => {
                    let v = self.active.stack[reg_base + b as usize];
                    let op = instruction_spec(u16::from(op_u8)).unwrap().opcode;
                    if !v.is_uninit()
                        && let Ok(res) = unary(op, v)
                    {
                        write_scalar(&mut self.active.stack, reg_base, a, res);
                        fuel -= 1;
                        executed += 1;
                        pc = next_pc;
                        continue;
                    }
                }
                OP_BIND_READ => {
                    let binding = &self.program.package().functions[func_idx].bindings[b as usize];
                    let storage = binding.storage;
                    let raw = self.active.stack[reg_base + storage.reg().0 as usize];
                    if !raw.is_uninit() {
                        let val = match storage {
                            BindingStorage::Value(_) => Ok(raw),
                            BindingStorage::Cell(_) => self.read_upvalue(raw),
                        };
                        if let Ok(val) = val {
                            write_val(&mut self.active.stack, &mut self.heap, reg_base, a, val);
                            fuel -= 1;
                            executed += 1;
                            pc = next_pc;
                            continue;
                        }
                    }
                }
                OP_CELL_READ => {
                    let cell = self.active.stack[reg_base + b as usize];
                    if !cell.is_uninit()
                        && let Ok(val) = self.read_upvalue(cell)
                    {
                        write_val(&mut self.active.stack, &mut self.heap, reg_base, a, val);
                        fuel -= 1;
                        executed += 1;
                        pc = next_pc;
                        continue;
                    }
                }
                _ => {}
            }

            // Reserve this step before a fused operation can spend the rest of the
            // clock batch. Falling back to the frame driver keeps the same step.
            flush_fuel!();
            if has_deadline && !first_step && !meter.next_short_step() {
                sync_frame_pc!(Some(instruction), next_pc, None);
                if meter.deadline_reached(now) {
                    return Ok(ScalarStep::Budget);
                }
            }
            first_step = false;
            if matches!(op_u8, OP_CALL | OP_CALL_NO_WAIT | OP_RETURN) {
                frame.pc = Pc(pc);
                frame.instruction_pc = Pc(pc);
                frame.instruction = Some(instruction);
                frame.instruction_end = Pc(next_pc);
                frame.member_symbol = None;
                let op = match op_u8 {
                    OP_CALL => Opcode::Call,
                    OP_CALL_NO_WAIT => Opcode::CallNoWait,
                    _ => Opcode::Return,
                };
                let capacity = self.active.stack.capacity();
                let progressed = if op == Opcode::Return {
                    self.return_step(&mut frame, Reg(a), meter)?
                } else {
                    self.call_step(&mut frame, meter, op)?
                };
                if !progressed {
                    if let Some(working) = working {
                        *working = frame;
                    }
                    return Ok(ScalarStep::Budget);
                }
                if capacity != self.active.stack.capacity() {
                    meter.clock_steps = 0;
                }
                let Some(Frame::Script(top)) = self.active.frames.data.last() else {
                    return Ok(ScalarStep::Done);
                };
                if !matches!(top.phase, ScriptPhase::Body) || self.active.blocked.is_some() {
                    if let Some(working) = working {
                        *working = *top;
                    }
                    return Ok(ScalarStep::Done);
                }
                frame = *top;
                func_id = top.code.function;
                func_idx = func_id.index();
                pc = top.pc.0;
                reg_base = top.regs.base as usize;
                synchronous = top.dict_work.is_none();
                cached_inst = top.instruction.filter(|_| top.instruction_pc == top.pc);
                cached_end = top.instruction_end.0;
                code_start = self.program.package().functions[func_idx].code.start() as usize;
                fuel = compute_fuel(meter, false);
                continue;
            }
            if matches!(
                op_u8,
                OP_MEMBER_GET | OP_MEMBER_SET | OP_INDEX_GET | OP_INDEX_SET
            ) {
                let top = self.active.frames.data.len() - 1;
                frame.pc = Pc(pc);
                frame.instruction_pc = Pc(pc);
                frame.instruction = None;
                frame.instruction_end = Pc(next_pc);
                frame.member_symbol =
                    matches!(op_u8, OP_MEMBER_GET | OP_MEMBER_SET).then_some(SymbolId(c));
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
                        if let Some(working) = working {
                            *working = frame;
                        }
                        return Ok(ScalarStep::Done);
                    }
                    Err(Exit::Fault(kind)) => {
                        // Reading an operand or resolving a name may fail before
                        // its full cost is known. A refused step publishes nothing.
                        if meter.usage.instructions != before || meter.take(1, 1, 0) {
                            sync_frame_pc!(None, next_pc, frame.member_symbol);
                            return self.finish_fault(kind, working);
                        }
                    }
                    Err(Exit::Budget) => {}
                }
                sync_frame_pc!(Some(instruction), next_pc, frame.member_symbol);
                return Ok(ScalarStep::Budget);
            }
            let op = instruction_spec(instruction.opcode).unwrap().opcode;
            sync_frame_pc!(Some(instruction), next_pc, None);
            return Ok(ScalarStep::Body(op));
        }
    }

    #[inline(never)]
    fn finish_fault(
        &mut self,
        kind: FaultKind,
        working: Option<&mut ScriptFrame>,
    ) -> Result<ScalarStep, VmError> {
        if let Some(working) = working {
            self.collection_fault(working, kind)?;
            let top = self.active.frames.data.len() - 1;
            self.publish_script_frame(top, working);
            return Ok(ScalarStep::Done);
        }
        let Frame::Script(mut frame) = *self.active.frames.data.last().unwrap() else {
            unreachable!()
        };
        self.collection_fault(&mut frame, kind)?;
        let top = self.active.frames.data.len() - 1;
        self.publish_script_frame(top, &frame);
        Ok(ScalarStep::Done)
    }
}

pub(super) fn branch_target(
    op: Opcode,
    [a, b, c]: [u32; 3],
    read: impl FnOnce(u32) -> Result<Value, FaultKind>,
) -> Result<Pc, FaultKind> {
    Ok(Pc(match op {
        Opcode::Jump => a,
        Opcode::BranchBool => {
            if read(a)?.as_bool().ok_or(FaultKind::Type)? {
                b
            } else {
                c
            }
        }
        Opcode::BranchNull => {
            if read(a)?.tag() == ValueTag::Null {
                b
            } else {
                c
            }
        }
        _ => unreachable!("only control-flow instructions use branch_target"),
    }))
}

#[cfg(test)]
mod tests;
