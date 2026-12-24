//! Unified fuel-metered canonical Body interpreter loop operating directly on
//! contiguous `TaskState.stack` slices and resident `CodePage` byte slices.
use super::*;
mod synchronous;

/// Direct mutable borrow of the active ScriptFrame's register slice on `TaskState.stack`.
pub(super) struct StackWindow<'a> {
    values: &'a mut [Value],
    heap: &'a mut Heap,
}

impl<'a> StackWindow<'a> {
    #[inline(always)]
    pub(super) fn read(&self, register: u32) -> Result<Value, HeapError> {
        let v = *self
            .values
            .get(register as usize)
            .ok_or(HeapError::OutOfBounds)?;
        if v.is_uninit() {
            Err(HeapError::UninitializedSlot)
        } else {
            Ok(v)
        }
    }

    #[inline(always)]
    pub(super) fn peek(&self, register: u32) -> Result<Value, HeapError> {
        self.read(register)
    }

    #[inline(always)]
    pub(super) fn write(&mut self, register: u32, value: Value) -> Result<(), HeapError> {
        let slot = self
            .values
            .get_mut(register as usize)
            .ok_or(HeapError::OutOfBounds)?;
        if self.heap.gc_marking() {
            self.heap.shade_value(value);
        }
        *slot = value;
        Ok(())
    }

    #[inline(always)]
    pub(super) fn count_peek_read(&self) {}
    #[inline(always)]
    pub(super) fn count_peek_pair(&self) {}

    #[inline(always)]
    pub(super) fn heap_read(&self) -> &Heap {
        self.heap
    }
    #[inline(always)]
    pub(super) fn cell_initialize(&mut self, cell: Value, value: Value) -> Result<(), HeapError> {
        self.heap.cell_initialize(cell, value)
    }
    #[inline(always)]
    pub(super) fn cell_write(&mut self, cell: Value, value: Value) -> Result<(), HeapError> {
        self.heap.cell_write(cell, value)
    }
    #[inline(always)]
    pub(super) fn set_field(
        &mut self,
        target: Value,
        field: u32,
        value: Value,
    ) -> Result<(), HeapError> {
        self.heap.set_field(target, field, value)
    }
    #[inline(always)]
    pub(super) fn set_iterator_field(
        &mut self,
        iterator: Value,
        field: u32,
        value: Value,
    ) -> Result<(), HeapError> {
        self.heap.set_field(iterator, field, value)
    }
    #[inline(always)]
    pub(super) fn dict_store(
        &mut self,
        dict: Value,
        position: u32,
        key: Value,
        value: Value,
    ) -> Result<(), HeapError> {
        self.heap.dict_store(dict, position, key, value)
    }
    #[inline(always)]
    pub(super) fn dict_overwrite_plain(
        &mut self,
        dict: Value,
        position: u32,
        value: Value,
    ) -> Result<(), HeapError> {
        self.heap.dict_overwrite_plain(dict, position, value)
    }
    #[inline(always)]
    pub(super) fn observed_cell_value(&mut self, cell: Value) -> Result<Option<Value>, HeapError> {
        self.heap.observed_cell_value(cell)
    }
    #[inline(always)]
    pub(super) fn observed_instance_field(
        &mut self,
        instance: Value,
        index: u32,
    ) -> Result<Option<Value>, HeapError> {
        self.heap.observed_instance_field(instance, index)
    }
    #[inline(always)]
    pub(super) fn write_plain_instance_field(
        &mut self,
        instance: Value,
        index: u32,
        value: Value,
    ) -> Result<(), HeapError> {
        self.heap.write_plain_instance_field(instance, index, value)
    }
    #[inline(always)]
    pub(super) fn observe_write(
        &mut self,
        target: Value,
        field: Option<u32>,
    ) -> Result<(), HeapError> {
        self.heap.observe_write(target, field)
    }
    #[inline(always)]
    pub(super) fn read_environment(
        &self,
        environment: &[Value],
        index: u32,
    ) -> Result<Value, HeapError> {
        let v = *environment
            .get(index as usize)
            .ok_or(HeapError::OutOfBounds)?;
        if v.is_uninit() {
            Err(HeapError::UninitializedSlot)
        } else {
            Ok(v)
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum ScalarStep {
    Done,
    General,
    Body(Opcode),
    Budget,
}

enum Exit {
    Done,
    General(Opcode),
    Budget,
    Fault(FaultKind),
}

/// A fetched instruction has not consumed its opcode's instruction/work grant.
/// The cursor retains its original PC until scalar or general execution commits.
#[derive(Clone, Copy)]
pub(super) struct BodyInstruction {
    pub(super) instruction: Instruction,
    pub(super) opcode: Opcode,
    pub(super) next: Pc,
}

#[derive(Clone, Copy)]
struct Cursor {
    function: FunctionId,
    pc: Pc,
    member_symbol: Option<SymbolId>,
    instruction: Option<Instruction>,
}

impl Cursor {
    fn advance(&mut self, next: Pc) {
        self.pc = next;
        self.instruction = None;
        self.member_symbol = None;
    }
}

struct Block<'a> {
    program: &'a VerifiedProgram,
    registers: StackWindow<'a>,
    cursor: &'a mut Cursor,
    environment: Option<&'a [Value]>,
    slots: &'a FrameSlots,
    globals: RootRangeToken,
    header: Header,
    types: &'a crate::type_checks::TypeChecks,
    class_hints: &'a member_hints::MemberHints<{ member_hints::CLASS_SLOTS }>,
    class_ic: &'a member_hints::ClassIc,
    method_bindings: &'a method_bindings::MethodBindings,
    script_binding_hits: &'a mut u64,
}

#[derive(Clone, Copy)]
struct Header {
    context: ContextFlags,
    effects: Effects,
    closure: bool,
}
impl Header {
    fn capture(frame: &ScriptFrame) -> Self {
        Self {
            context: frame.context,
            effects: frame.effects,
            closure: frame.closure,
        }
    }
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
fn read_reg(stack: &[Value], base: usize, r: u32) -> Result<Value, FaultKind> {
    let v = stack[base + r as usize];
    if v.is_uninit() {
        Err(FaultKind::Uninitialized)
    } else {
        Ok(v)
    }
}

#[inline(always)]
fn write_scalar(stack: &mut [Value], base: usize, r: u32, v: Value) {
    stack[base + r as usize] = v;
}

#[inline(always)]
fn write_val(stack: &mut [Value], heap: &mut Heap, base: usize, r: u32, v: Value) {
    if heap.gc_marking() {
        heap.shade_value(v);
    }
    stack[base + r as usize] = v;
}

impl Vm {
    #[cfg(test)]
    pub(super) fn scalar_step(&mut self, meter: &mut Meter) -> Result<ScalarStep, VmError> {
        self.run_body_loop(meter, None, None)
    }

    pub(super) fn scalar_step_clocked(
        &mut self,
        meter: &mut Meter,
        now: &mut dyn FnMut() -> u64,
    ) -> Result<ScalarStep, VmError> {
        self.run_body_loop(meter, None, Some(now))
    }

    pub(super) fn scalar_working_step(
        &mut self,
        working: &mut ScriptFrame,
        meter: &mut Meter,
        now: &mut dyn FnMut() -> u64,
    ) -> Result<ScalarStep, VmError> {
        self.run_body_loop(meter, Some(working), Some(now))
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
        mut now: Option<&mut dyn FnMut() -> u64>,
    ) -> Result<ScalarStep, VmError> {
        let top_idx = self.active.frames.data.len() - 1;
        let Some(Frame::Script(initial)) = self.active.frames.data.get(top_idx).copied() else {
            return Ok(ScalarStep::General);
        };
        if !matches!(initial.phase, ScriptPhase::Body) {
            return Ok(ScalarStep::General);
        }

        let mut func_id = initial.code.function;
        let mut func_idx = func_id.index();
        let mut pc = initial.pc.0;
        let mut reg_base = initial.regs.base as usize;
        let mut reg_len = initial.regs.len;
        let mut env_base = initial.env.base as usize;
        let mut env_len = initial.env.len;
        let mut stack_base = initial.stack_base;
        let mut synchronous = initial.dict_work.is_none();
        let mut cached_inst = initial.instruction.filter(|_| initial.instruction_pc == initial.pc);
        let mut cached_end = initial.instruction_end.0;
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
                        let used = executed.saturating_sub(u64::from(first_step));
                        meter.clock_steps = meter.clock_steps.saturating_sub(used as u8);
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

        macro_rules! reload_top_frame {
            () => {
                let Frame::Script(top) = *self.active.frames.data.last().unwrap() else {
                    unreachable!("inline frame switch retains Script frame");
                };
                func_id = top.code.function;
                func_idx = func_id.index();
                pc = top.pc.0;
                reg_base = top.regs.base as usize;
                reg_len = top.regs.len;
                env_base = top.env.base as usize;
                env_len = top.env.len;
                stack_base = top.stack_base;
                synchronous = top.dict_work.is_none();
                cached_inst = None;
                code_start = self.program.package().functions[func_idx].code.start() as usize;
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
                    if let Some(clock) = now.as_deref_mut() {
                        if meter.deadline_reached(clock) {
                            return Ok(ScalarStep::Budget);
                        }
                        first_step = true;
                        fuel = compute_fuel(meter, true);
                    } else {
                        return Ok(ScalarStep::Done);
                    }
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
                        .fetch_budgeted(pc as usize, &mut self.code_window, &mut |work, alloc| {
                            meter.take(0, work, alloc)
                        })?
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

            if budget_starved {
                let op = instruction_spec(u16::from(op_u8)).unwrap().opcode;
                sync_frame_pc!(
                    Some(Instruction {
                        opcode: u16::from(op_u8),
                        flags: 0,
                        operands: [a, b, c],
                    }),
                    next_pc,
                    matches!(op, Opcode::MemberGet | Opcode::MemberSet).then_some(SymbolId(c))
                );
                return Ok(ScalarStep::Body(op));
            }

            match op_u8 {
                OP_LOAD_CONST => {
                    let val = match self.program.package().constants[b as usize] {
                        Const::Null => Value::NULL,
                        Const::Bool(v) => Value::bool(v),
                        Const::Int(v) => Value::int(v),
                        Const::FloatBits(v) => Value::float(f64::from_bits(v)),
                        _ => {
                            flush_fuel!();
                            sync_frame_pc!(
                                Some(Instruction {
                                    opcode: u16::from(op_u8),
                                    flags: 0,
                                    operands: [a, b, c],
                                }),
                                next_pc,
                                None
                            );
                            return Ok(ScalarStep::Body(Opcode::LoadConst));
                        }
                    };
                    write_scalar(&mut self.active.stack, reg_base, a, val);
                    fuel -= 1;
                    executed += 1;
                    pc = next_pc;
                }
                OP_MOVE => {
                    let v = self.active.stack[reg_base + b as usize];
                    if v.is_uninit() {
                        flush_fuel!();
                        sync_frame_pc!(
                            Some(Instruction {
                                opcode: u16::from(op_u8),
                                flags: 0,
                                operands: [a, b, c],
                            }),
                            next_pc,
                            None
                        );
                        return Ok(ScalarStep::Body(Opcode::Move));
                    }
                    write_val(&mut self.active.stack, &mut self.heap, reg_base, a, v);
                    fuel -= 1;
                    executed += 1;
                    pc = next_pc;
                }
                OP_CLEAR => {
                    self.active.stack[reg_base + a as usize] = Value::UNINIT;
                    fuel -= 1;
                    executed += 1;
                    pc = next_pc;
                }
                OP_CLEAR2 => {
                    flush_fuel!();
                    if !meter.take(1, 2, 0) {
                        sync_frame_pc!(
                            Some(Instruction {
                                opcode: u16::from(op_u8),
                                flags: 0,
                                operands: [a, b, c],
                            }),
                            next_pc,
                            None
                        );
                        return Ok(ScalarStep::Budget);
                    }
                    self.active.stack[reg_base + a as usize] = Value::UNINIT;
                    self.active.stack[reg_base + b as usize] = Value::UNINIT;
                    pc = next_pc;
                    if has_deadline {
                        if first_step {
                            first_step = false;
                        } else {
                            meter.clock_steps = meter.clock_steps.saturating_sub(1);
                        }
                    }
                    fuel = compute_fuel(meter, first_step);
                }
                OP_CLEAR3 => {
                    flush_fuel!();
                    if !meter.take(1, 3, 0) {
                        sync_frame_pc!(
                            Some(Instruction {
                                opcode: u16::from(op_u8),
                                flags: 0,
                                operands: [a, b, c],
                            }),
                            next_pc,
                            None
                        );
                        return Ok(ScalarStep::Budget);
                    }
                    self.active.stack[reg_base + a as usize] = Value::UNINIT;
                    self.active.stack[reg_base + b as usize] = Value::UNINIT;
                    self.active.stack[reg_base + c as usize] = Value::UNINIT;
                    pc = next_pc;
                    if has_deadline {
                        if first_step {
                            first_step = false;
                        } else {
                            meter.clock_steps = meter.clock_steps.saturating_sub(1);
                        }
                    }
                    fuel = compute_fuel(meter, first_step);
                }
                OP_JUMP => {
                    fuel -= 1;
                    executed += 1;
                    pc = a;
                }
                OP_BRANCH_BOOL => {
                    let cond = self.active.stack[reg_base + a as usize];
                    if let Some(flag) = cond.as_bool() {
                        fuel -= 1;
                        executed += 1;
                        pc = if flag { b } else { c };
                    } else {
                        flush_fuel!();
                        sync_frame_pc!(
                            Some(Instruction {
                                opcode: u16::from(op_u8),
                                flags: 0,
                                operands: [a, b, c],
                            }),
                            next_pc,
                            None
                        );
                        return Ok(ScalarStep::Body(Opcode::BranchBool));
                    }
                }
                OP_BRANCH_NULL => {
                    let cond = self.active.stack[reg_base + a as usize];
                    if cond.is_uninit() {
                        flush_fuel!();
                        sync_frame_pc!(
                            Some(Instruction {
                                opcode: u16::from(op_u8),
                                flags: 0,
                                operands: [a, b, c],
                            }),
                            next_pc,
                            None
                        );
                        return Ok(ScalarStep::Body(Opcode::BranchNull));
                    }
                    fuel -= 1;
                    executed += 1;
                    pc = if cond.tag() == ValueTag::Null { b } else { c };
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
                    flush_fuel!();
                    sync_frame_pc!(
                        Some(Instruction {
                            opcode: u16::from(op_u8),
                            flags: 0,
                            operands: [a, b, c],
                        }),
                        next_pc,
                        None
                    );
                    return Ok(ScalarStep::Body(Opcode::Add));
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
                    flush_fuel!();
                    sync_frame_pc!(
                        Some(Instruction {
                            opcode: u16::from(op_u8),
                            flags: 0,
                            operands: [a, b, c],
                        }),
                        next_pc,
                        None
                    );
                    return Ok(ScalarStep::Body(Opcode::Sub));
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
                    flush_fuel!();
                    sync_frame_pc!(
                        Some(Instruction {
                            opcode: u16::from(op_u8),
                            flags: 0,
                            operands: [a, b, c],
                        }),
                        next_pc,
                        None
                    );
                    return Ok(ScalarStep::Body(Opcode::Mul));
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
                    flush_fuel!();
                    sync_frame_pc!(
                        Some(Instruction {
                            opcode: u16::from(op_u8),
                            flags: 0,
                            operands: [a, b, c],
                        }),
                        next_pc,
                        None
                    );
                    return Ok(ScalarStep::Body(op));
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
                    flush_fuel!();
                    sync_frame_pc!(
                        Some(Instruction {
                            opcode: u16::from(op_u8),
                            flags: 0,
                            operands: [a, b, c],
                        }),
                        next_pc,
                        None
                    );
                    return Ok(ScalarStep::Body(op));
                }
                OP_EQ | OP_NE if synchronous => {
                    let l = self.active.stack[reg_base + b as usize];
                    let r = self.active.stack[reg_base + c as usize];
                    if !l.is_uninit() && !r.is_uninit() {
                        let l_obj = l.tag() == ValueTag::Object;
                        let r_obj = r.tag() == ValueTag::Object;
                        if !l_obj && !r_obj {
                            let eq = if let (Some(x), Some(y)) = (l.as_int(), r.as_int()) {
                                x == y
                            } else if let (Some(x), Some(y)) = (l.as_float(), r.as_float()) {
                                x == y
                            } else if matches!(l.tag(), ValueTag::Int | ValueTag::Float)
                                && matches!(r.tag(), ValueTag::Int | ValueTag::Float)
                            {
                                l.numeric_cmp(r) == Some(Ordering::Equal)
                            } else {
                                l.same_bits(r)
                            };
                            write_scalar(
                                &mut self.active.stack,
                                reg_base,
                                a,
                                Value::bool(if op_u8 == OP_EQ { eq } else { !eq }),
                            );
                            fuel -= 1;
                            executed += 1;
                            pc = next_pc;
                            continue;
                        } else if l_obj != r_obj {
                            write_scalar(
                                &mut self.active.stack,
                                reg_base,
                                a,
                                Value::bool(op_u8 == OP_NE),
                            );
                            fuel -= 1;
                            executed += 1;
                            pc = next_pc;
                            continue;
                        }
                    }
                    // Both objects (or uninit): delegate to synchronous object equality handler.
                    flush_fuel!();
                    let op = if op_u8 == OP_EQ {
                        Opcode::Eq
                    } else {
                        Opcode::Ne
                    };
                    let res = self.run_one_synchronous(
                        meter,
                        func_id,
                        pc,
                        reg_base,
                        reg_len,
                        env_base,
                        env_len,
                        BodyInstruction {
                            instruction: Instruction {
                                opcode: u16::from(op_u8),
                                flags: 0,
                                operands: [a, b, c],
                            },
                            opcode: op,
                            next: Pc(next_pc),
                        },
                    )?;
                    match res {
                        Exit::Done => {
                            pc = next_pc;
                            if has_deadline {
                                if first_step {
                                    first_step = false;
                                } else {
                                    meter.clock_steps = meter.clock_steps.saturating_sub(1);
                                }
                            }
                            fuel = compute_fuel(meter, first_step);
                        }
                        Exit::Budget => {
                            sync_frame_pc!(
                                Some(Instruction {
                                    opcode: u16::from(op_u8),
                                    flags: 0,
                                    operands: [a, b, c],
                                }),
                                next_pc,
                                None
                            );
                            return Ok(ScalarStep::Budget);
                        }
                        Exit::General(general_op) => {
                            sync_frame_pc!(
                                Some(Instruction {
                                    opcode: u16::from(op_u8),
                                    flags: 0,
                                    operands: [a, b, c],
                                }),
                                next_pc,
                                None
                            );
                            return Ok(ScalarStep::Body(general_op));
                        }
                        Exit::Fault(kind) => {
                            sync_frame_pc!(None, next_pc, None);
                            return self.finish_fault(kind, working);
                        }
                    }
                }
                OP_EQ_NUMBER => {
                    let v = self.active.stack[reg_base + b as usize];
                    if v.is_uninit() {
                        flush_fuel!();
                        sync_frame_pc!(
                            Some(Instruction {
                                opcode: u16::from(op_u8),
                                flags: 0,
                                operands: [a, b, c],
                            }),
                            next_pc,
                            None
                        );
                        return Ok(ScalarStep::Body(Opcode::EqNumber));
                    }
                    let matched = number_matches(v, &self.program.package().constants[c as usize]);
                    write_scalar(&mut self.active.stack, reg_base, a, Value::bool(matched));
                    fuel -= 1;
                    executed += 1;
                    pc = next_pc;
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
                    flush_fuel!();
                    sync_frame_pc!(
                        Some(Instruction {
                            opcode: u16::from(op_u8),
                            flags: 0,
                            operands: [a, b, c],
                        }),
                        next_pc,
                        None
                    );
                    return Ok(ScalarStep::Body(op));
                }
                OP_BIND_READ => {
                    let storage = self.program.package().functions[func_idx].bindings[b as usize]
                        .storage;
                    let raw = self.active.stack[reg_base + storage.reg().0 as usize];
                    if !raw.is_uninit() {
                        let val = match storage {
                            BindingStorage::Value(_) => Ok(raw),
                            BindingStorage::Cell(_) => self.heap.cell_read(raw),
                        };
                        if let Ok(val) = val {
                            write_val(&mut self.active.stack, &mut self.heap, reg_base, a, val);
                            fuel -= 1;
                            executed += 1;
                            pc = next_pc;
                            continue;
                        }
                    }
                    flush_fuel!();
                    sync_frame_pc!(
                        Some(Instruction {
                            opcode: u16::from(op_u8),
                            flags: 0,
                            operands: [a, b, c],
                        }),
                        next_pc,
                        None
                    );
                    return Ok(ScalarStep::Body(Opcode::BindRead));
                }
                OP_CELL_READ => {
                    let cell = self.active.stack[reg_base + b as usize];
                    if !cell.is_uninit()
                        && let Ok(val) = self.heap.cell_read(cell)
                    {
                        write_val(&mut self.active.stack, &mut self.heap, reg_base, a, val);
                        fuel -= 1;
                        executed += 1;
                        pc = next_pc;
                        continue;
                    }
                    flush_fuel!();
                    sync_frame_pc!(
                        Some(Instruction {
                            opcode: u16::from(op_u8),
                            flags: 0,
                            operands: [a, b, c],
                        }),
                        next_pc,
                        None
                    );
                    return Ok(ScalarStep::Body(Opcode::CellRead));
                }
                OP_BIND_INIT | OP_BIND_WRITE if synchronous => {
                    let binding = &self.program.package().functions[func_idx].bindings[a as usize];
                    if let BindingStorage::Value(dest_reg) = binding.storage
                        && self.type_checks.extra(binding.ty) == 0
                    {
                        let val = self.active.stack[reg_base + b as usize];
                        let cur = self.active.stack[reg_base + dest_reg.0 as usize];
                        let write_ok = if op_u8 == OP_BIND_INIT {
                            cur.is_uninit()
                        } else {
                            let Frame::Script(frame) = *self.active.frames.data.last().unwrap()
                            else {
                                unreachable!()
                            };
                            !cur.is_uninit()
                                && binding.mutable
                                && (frame.context.derived || frame.effects.0 & Effects::WRITE != 0)
                        };
                        if !val.is_uninit()
                            && write_ok
                            && self
                                .type_checks
                                .accepts(self.program.package(), &self.heap, binding.ty, val)
                                .unwrap_or(false)
                        {
                            write_val(
                                &mut self.active.stack,
                                &mut self.heap,
                                reg_base,
                                dest_reg.0,
                                val,
                            );
                            fuel -= 1;
                            executed += 1;
                            pc = next_pc;
                            continue;
                        }
                    }
                    // Cell binding, complex type, or fault: run one synchronous step.
                    flush_fuel!();
                    let op = if op_u8 == OP_BIND_INIT {
                        Opcode::BindInit
                    } else {
                        Opcode::BindWrite
                    };
                    let res = self.run_one_synchronous(
                        meter,
                        func_id,
                        pc,
                        reg_base,
                        reg_len,
                        env_base,
                        env_len,
                        BodyInstruction {
                            instruction: Instruction {
                                opcode: u16::from(op_u8),
                                flags: 0,
                                operands: [a, b, c],
                            },
                            opcode: op,
                            next: Pc(next_pc),
                        },
                    )?;
                    match res {
                        Exit::Done => {
                            pc = next_pc;
                            if has_deadline {
                                if first_step {
                                    first_step = false;
                                } else {
                                    meter.clock_steps = meter.clock_steps.saturating_sub(1);
                                }
                            }
                            fuel = compute_fuel(meter, first_step);
                        }
                        Exit::Budget => {
                            sync_frame_pc!(
                                Some(Instruction {
                                    opcode: u16::from(op_u8),
                                    flags: 0,
                                    operands: [a, b, c],
                                }),
                                next_pc,
                                None
                            );
                            return Ok(ScalarStep::Budget);
                        }
                        Exit::General(general_op) => {
                            sync_frame_pc!(
                                Some(Instruction {
                                    opcode: u16::from(op_u8),
                                    flags: 0,
                                    operands: [a, b, c],
                                }),
                                next_pc,
                                None
                            );
                            return Ok(ScalarStep::Body(general_op));
                        }
                        Exit::Fault(kind) => {
                            sync_frame_pc!(None, next_pc, None);
                            return self.finish_fault(kind, working);
                        }
                    }
                }
                OP_CAPTURE_READ
                | OP_GLOBAL_READ
                | OP_MEMBER_GET
                | OP_MEMBER_SET
                | OP_INDEX_GET
                | OP_INDEX_SET
                | OP_ITER_ADVANCE
                    if synchronous =>
                {
                    flush_fuel!();
                    let op = instruction_spec(u16::from(op_u8)).unwrap().opcode;
                    let sym = matches!(op, Opcode::MemberGet | Opcode::MemberSet)
                        .then_some(SymbolId(c));
                    let res = self.run_one_synchronous(
                        meter,
                        func_id,
                        pc,
                        reg_base,
                        reg_len,
                        env_base,
                        env_len,
                        BodyInstruction {
                            instruction: Instruction {
                                opcode: u16::from(op_u8),
                                flags: 0,
                                operands: [a, b, c],
                            },
                            opcode: op,
                            next: Pc(next_pc),
                        },
                    )?;
                    match res {
                        Exit::Done => {
                            pc = next_pc;
                            if has_deadline {
                                if first_step {
                                    first_step = false;
                                } else {
                                    meter.clock_steps = meter.clock_steps.saturating_sub(1);
                                }
                            }
                            fuel = compute_fuel(meter, first_step);
                        }
                        Exit::Budget => {
                            sync_frame_pc!(
                                Some(Instruction {
                                    opcode: u16::from(op_u8),
                                    flags: 0,
                                    operands: [a, b, c],
                                }),
                                next_pc,
                                sym
                            );
                            return Ok(ScalarStep::Budget);
                        }
                        Exit::General(general_op) => {
                            sync_frame_pc!(
                                Some(Instruction {
                                    opcode: u16::from(op_u8),
                                    flags: 0,
                                    operands: [a, b, c],
                                }),
                                next_pc,
                                sym
                            );
                            return Ok(ScalarStep::Body(general_op));
                        }
                        Exit::Fault(kind) => {
                            sync_frame_pc!(None, next_pc, sym);
                            return self.finish_fault(kind, working);
                        }
                    }
                }
                OP_CALL | OP_CALL_NO_WAIT if synchronous => {
                    if self.try_inline_call(
                        meter,
                        &mut executed,
                        op_u8,
                        a,
                        b,
                        pc,
                        next_pc,
                        func_idx,
                        reg_base,
                        has_deadline,
                    )? {
                        reload_top_frame!();
                        fuel = compute_fuel(meter, first_step);
                        continue;
                    }
                    flush_fuel!();
                    let op = if op_u8 == OP_CALL {
                        Opcode::Call
                    } else {
                        Opcode::CallNoWait
                    };
                    sync_frame_pc!(
                        Some(Instruction {
                            opcode: u16::from(op_u8),
                            flags: 0,
                            operands: [a, b, c],
                        }),
                        next_pc,
                        None
                    );
                    return Ok(ScalarStep::Body(op));
                }
                OP_RETURN if synchronous => {
                    if self.try_inline_return(
                        meter,
                        &mut executed,
                        a,
                        func_idx,
                        reg_base,
                        env_base,
                        stack_base,
                        has_deadline,
                    )? {
                        reload_top_frame!();
                        fuel = compute_fuel(meter, first_step);
                        continue;
                    }
                    flush_fuel!();
                    sync_frame_pc!(
                        Some(Instruction {
                            opcode: u16::from(op_u8),
                            flags: 0,
                            operands: [a, b, c],
                        }),
                        next_pc,
                        None
                    );
                    return Ok(ScalarStep::Body(Opcode::Return));
                }
                _ => {
                    flush_fuel!();
                    let op = instruction_spec(u16::from(op_u8)).unwrap().opcode;
                    sync_frame_pc!(
                        Some(Instruction {
                            opcode: u16::from(op_u8),
                            flags: 0,
                            operands: [a, b, c],
                        }),
                        next_pc,
                        None
                    );
                    return Ok(ScalarStep::Body(op));
                }
            }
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

    #[allow(clippy::too_many_arguments)]
    fn run_one_synchronous(
        &mut self,
        meter: &mut Meter,
        func_id: FunctionId,
        pc: u32,
        reg_base: usize,
        reg_len: u32,
        env_base: usize,
        env_len: u32,
        decoded: BodyInstruction,
    ) -> Result<Exit, VmError> {
        let Frame::Script(top) = *self.active.frames.data.last().unwrap() else {
            unreachable!()
        };
        let header = Header::capture(&top);
        let reg_end = reg_base + reg_len as usize;
        let env_end = env_base + env_len as usize;
        let (reg_values, env_values): (&mut [Value], Option<&[Value]>) = if env_base >= reg_end {
            let (head, tail) = self.active.stack.split_at_mut(reg_end);
            (
                &mut head[reg_base..reg_end],
                Some(&tail[env_base - reg_end..env_end - reg_end]),
            )
        } else if env_end <= reg_base {
            let (head, tail) = self.active.stack.split_at_mut(reg_base);
            (&mut tail[..reg_len as usize], Some(&head[env_base..env_end]))
        } else {
            (&mut self.active.stack[reg_base..reg_end], None)
        };
        let mut cursor = Cursor {
            function: func_id,
            pc: Pc(pc),
            member_symbol: None,
            instruction: Some(decoded.instruction),
        };
        let mut block = Block {
            program: &self.program,
            registers: StackWindow {
                values: reg_values,
                heap: &mut self.heap,
            },
            cursor: &mut cursor,
            environment: env_values,
            slots: &self.slots,
            globals: self.globals,
            header,
            types: &self.type_checks,
            class_hints: &self.class_member_hints,
            class_ic: &self.class_ic,
            method_bindings: &self.method_bindings,
            script_binding_hits: &mut self.script_binding_hits,
        };
        block.synchronous_step(meter, decoded)
    }

    /// Inline positional Script-to-Script call directly inside `run_body_loop`.
    /// Returns `Ok(true)` if the callee frame is pushed and ready for immediate execution;
    /// returns `Ok(false)` to fall back to general Call handling without side effects.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn try_inline_call(
        &mut self,
        meter: &mut Meter,
        executed: &mut u64,
        op_u8: u8,
        dest: u32,
        desc_idx: u32,
        call_pc: u32,
        next_pc: u32,
        caller_func_idx: usize,
        caller_reg_base: usize,
        has_deadline: bool,
    ) -> Result<bool, VmError> {
        if has_deadline {
            // Preserve exact soft-clock cadence on deadline-metered calls.
            return Ok(false);
        }
        if self.active.frames.data.len() >= self.limits.max_frames as usize {
            return Ok(false);
        }
        let package = self.program.package();
        let Descriptor::Call(desc) = &package.functions[caller_func_idx].descriptors[desc_idx as usize]
        else {
            return Ok(false);
        };
        if desc.contract.is_some() || !desc.names.is_empty() {
            return Ok(false);
        }
        let Arguments::Window(window) = desc.arguments else {
            return Ok(false);
        };
        if window.len > self.limits.max_arguments {
            return Ok(false);
        }

        let (callee_id, closure_val, receiver_val) = match desc.target {
            CallTarget::Function(id) => (id, None, None),
            CallTarget::Register(reg) => {
                let Ok(val) = read_reg(&self.active.stack, caller_reg_base, reg.0) else {
                    return Ok(false);
                };
                if val.tag() != ValueTag::Object {
                    return Ok(false);
                }
                let Ok(read) = self.heap.read_object(val) else {
                    return Ok(false);
                };
                match read.kind() {
                    ObjectKind::Closure => {
                        let Ok(fid_val) = read.field(0) else {
                            return Ok(false);
                        };
                        let Some(fid) = fid_val.as_int() else {
                            return Ok(false);
                        };
                        (FunctionId(fid as u32), Some(val), None)
                    }
                    ObjectKind::BoundScript => {
                        let Ok(inner) = read.field(0) else {
                            return Ok(false);
                        };
                        let Ok(recv) = read.field(1) else {
                            return Ok(false);
                        };
                        if !recv.same_bits(Value::NULL) {
                            let Ok(rread) = self.heap.read_object(recv) else {
                                return Ok(false);
                            };
                            let state_slot = match rread.kind() {
                                ObjectKind::Class => crate::class::ClassSlot::State as u32,
                                ObjectKind::Instance => crate::class::InstanceSlot::State as u32,
                                _ => return Ok(false),
                            };
                            if rread.field(state_slot).ok().and_then(Value::as_int)
                                == Some(crate::class::State::Failed as i64)
                            {
                                return Ok(false);
                            }
                        }
                        let Ok(iread) = self.heap.read_object(inner) else {
                            return Ok(false);
                        };
                        let Some(fid) = iread.field(0).ok().and_then(Value::as_int) else {
                            return Ok(false);
                        };
                        (
                            FunctionId(fid as u32),
                            Some(val),
                            (!recv.same_bits(Value::NULL)).then_some(recv),
                        )
                    }
                    _ => return Ok(false),
                }
            }
            CallTarget::Native(_) => return Ok(false),
        };

        let callee_f = &package.functions[callee_id.index()];
        if !matches!(callee_f.kind, FunctionKind::Plain | FunctionKind::Async) {
            return Ok(false);
        }
        if self.init_symbol == Some(callee_f.name) {
            return Ok(false);
        }
        let sig = &package.signatures[callee_f.signature.index()];
        let recv_count = u32::from(receiver_val.is_some());
        if sig.rest.is_some() || (recv_count + window.len) as usize != sig.parameters.len() {
            return Ok(false);
        }

        let reg_len = callee_f.register_count;
        let env_len = 4 + callee_f.regions.len() as u32 * 2;
        let needed = (reg_len + env_len) as usize;
        let new_stack_len = self.active.stack.len() + needed;
        if new_stack_len > self.limits.slots.max_capacity as usize {
            return Ok(false);
        }

        // Check budget (account for already-executed local fuel).
        let call_work = u64::from(reg_len + env_len + window.len * 2 + sig.parameters.len() as u32 + 5);
        let rem_inst = u64::from(meter.budget.instructions - meter.usage.instructions)
            .saturating_sub(*executed);
        let rem_work = (meter.budget.work - meter.usage.work).saturating_sub(*executed);
        if rem_inst == 0 || rem_work < call_work {
            return Ok(false);
        }

        // Validate arguments & ensure all parameters use direct Value storage (no Cell allocation).
        let param_count = sig.parameters.len();
        for p_idx in 0..param_count {
            let storage = self.program.script_parameter_storage(callee_id, p_idx as u32);
            if matches!(storage, BindingStorage::Cell(_)) {
                return Ok(false);
            }
            let arg_val = if let Some(recv) = receiver_val {
                if p_idx == 0 {
                    recv
                } else {
                    let v = self.active.stack[caller_reg_base + (window.start.0 + p_idx as u32 - 1) as usize];
                    if v.is_uninit() {
                        return Ok(false);
                    }
                    v
                }
            } else {
                let v = self.active.stack[caller_reg_base + (window.start.0 + p_idx as u32) as usize];
                if v.is_uninit() {
                    return Ok(false);
                }
                v
            };
            let p_ty = sig.parameters[p_idx].ty;
            if !self
                .type_checks
                .accepts(package, &self.heap, p_ty, arg_val)
                .unwrap_or(false)
            {
                return Ok(false);
            }
        }

        // Commit fuel + call cost.
        let total_inst = *executed as u32 + 1;
        let total_work = *executed + call_work;
        meter.usage.instructions += total_inst;
        meter.usage.work += total_work;
        meter.usage.required_work = 0;
        meter.usage.required_allocation = 0;
        *executed = 0;

        // Publish caller's next PC before pushing callee.
        let caller_top = self.active.frames.data.len() - 1;
        let (caller_id, caller_context, caller_effects) = {
            let Frame::Script(caller) = &mut self.active.frames.data[caller_top] else {
                unreachable!()
            };
            caller.pc = Pc(next_pc);
            caller.instruction = None;
            caller.member_symbol = None;
            (caller.id, caller.context, caller.effects)
        };

        let mut context = caller_context;
        if op_u8 == OP_CALL_NO_WAIT
            || (!self.active.unwinds.data.is_empty()
                && self.active.unwinds.data.iter().any(|u| u.frame == caller_id))
        {
            context = inherit(context, Context::NoWait);
        }
        let context = inherit(context, callee_f.context);
        let effects = Effects(caller_effects.0 & sig.effects.0);
        let module = ModuleInstanceId(callee_f.module.0);
        let version = package.content_version;
        let id = FrameId(self.serial()?);

        // Push contiguous callee stack slice and write closure + parameters directly.
        let stack_base = self.active.stack.len() as u32;
        self.active.stack.resize(new_stack_len, Value::UNINIT);
        let callee_reg_base = stack_base as usize;
        let callee_env_base = callee_reg_base + reg_len as usize;
        let gc_marking = self.heap.gc_marking();
        let cl = closure_val.unwrap_or(Value::NULL);
        if gc_marking {
            self.heap.shade_value(cl);
        }
        self.active.stack[callee_env_base] = cl;

        for p_idx in 0..param_count {
            let arg_val = if let Some(recv) = receiver_val {
                if p_idx == 0 {
                    recv
                } else {
                    self.active.stack[caller_reg_base + (window.start.0 + p_idx as u32 - 1) as usize]
                }
            } else {
                self.active.stack[caller_reg_base + (window.start.0 + p_idx as u32) as usize]
            };
            let dest_reg = self
                .program
                .script_parameter_storage(callee_id, p_idx as u32)
                .reg()
                .0;
            if gc_marking {
                self.heap.shade_value(arg_val);
            }
            self.active.stack[callee_reg_base + dest_reg as usize] = arg_val;
        }

        self.active.frames.data.push(Frame::Script(ScriptFrame {
            id,
            code: CodeRef {
                function: callee_id,
                version,
            },
            module,
            pc: Pc(0),
            instruction_end: Pc(0),
            member_symbol: None,
            instruction: None,
            instruction_pc: Pc(0),
            stack_base,
            regs: StackSlice {
                base: stack_base,
                len: reg_len,
            },
            env: StackSlice {
                base: callee_env_base as u32,
                len: env_len,
            },
            args: StackSlice::EMPTY,
            bound: StackSlice::EMPTY,
            argument_count: window.len,
            closure: closure_val.is_some(),
            shared_parameters: false,
            parameter_module: module,
            effects,
            context,
            ret: ReturnTo::Register {
                frame: caller_id,
                reg: Reg(dest),
                call: Pc(call_pc),
            },
            phase: ScriptPhase::Body,
            dict_work: None,
            generator: false,
        }));
        Ok(true)
    }

    /// Inline Script-to-Script return directly inside `run_body_loop`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    fn try_inline_return(
        &mut self,
        meter: &mut Meter,
        executed: &mut u64,
        src_reg: u32,
        func_idx: usize,
        reg_base: usize,
        env_base: usize,
        stack_base: u32,
        has_deadline: bool,
    ) -> Result<bool, VmError> {
        if has_deadline {
            return Ok(false);
        }
        let depth = self.active.frames.data.len();
        if depth < 2 {
            return Ok(false);
        }
        let Frame::Script(current) = self.active.frames.data[depth - 1] else {
            return Ok(false);
        };
        if current.generator {
            return Ok(false);
        }
        let ReturnTo::Register {
            frame: caller_id,
            reg: dest_reg,
            ..
        } = current.ret
        else {
            return Ok(false);
        };
        let Frame::Script(parent) = self.active.frames.data[depth - 2] else {
            return Ok(false);
        };
        if parent.id != caller_id {
            return Ok(false);
        }
        let package = self.program.package();
        let f = &package.functions[func_idx];
        if !f.regions.is_empty() {
            return Ok(false);
        }
        if !self.active.stack[env_base + 3].is_uninit() {
            return Ok(false);
        }
        let value = self.active.stack[reg_base + src_reg as usize];
        if value.is_uninit() {
            return Ok(false);
        }
        let return_type = package.signatures[f.signature.index()].return_type;
        let return_work = 1 + self.type_checks.extra(return_type);
        if return_work >= 32 {
            return Ok(false);
        }
        let total_work = return_work + 4;
        let rem_inst = u64::from(meter.budget.instructions - meter.usage.instructions)
            .saturating_sub(*executed);
        let rem_work = (meter.budget.work - meter.usage.work).saturating_sub(*executed);
        if rem_inst == 0 || rem_work < total_work {
            return Ok(false);
        }
        if !self
            .type_checks
            .accepts(package, &self.heap, return_type, value)
            .unwrap_or(false)
        {
            return Ok(false);
        }

        // Commit fuel + return cost, pop frame, deliver result to parent register.
        meter.usage.instructions += *executed as u32 + 1;
        meter.usage.work += *executed + total_work;
        meter.usage.required_work = 0;
        meter.usage.required_allocation = 0;
        *executed = 0;

        let parent_reg_base = parent.regs.base as usize;
        if self.heap.gc_marking() {
            self.heap.shade_value(value);
        }
        self.active.stack[parent_reg_base + dest_reg.0 as usize] = value;
        self.active.stack.truncate(stack_base as usize);
        self.active.frames.data.pop();
        Ok(true)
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
