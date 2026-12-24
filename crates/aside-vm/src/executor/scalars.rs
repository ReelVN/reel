//! Bounded scalar blocks borrow one contiguous stack slice directly with zero bitmap overhead.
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
        let v = *self.values.get(register as usize).ok_or(HeapError::OutOfBounds)?;
        if v.is_uninit() {
            Err(HeapError::UninitializedSlot)
        } else {
            Ok(v)
        }
    }

    #[inline(always)]
    pub(super) fn read_pair(&self, a: u32, b: u32) -> Result<(Value, Value), HeapError> {
        Ok((self.read(a)?, self.read(b)?))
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
    pub(super) fn clear<const N: usize>(&mut self, registers: [u32; N]) -> Result<(), HeapError> {
        for register in registers {
            let slot = self
                .values
                .get_mut(register as usize)
                .ok_or(HeapError::OutOfBounds)?;
            *slot = Value::UNINIT;
        }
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
    pub(super) fn cell_read(&self, cell: Value) -> Result<Value, HeapError> {
        self.heap.cell_read(cell)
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
        let v = *environment.get(index as usize).ok_or(HeapError::OutOfBounds)?;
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
    instruction_end: Pc,
    member_symbol: Option<SymbolId>,
    instruction: Option<Instruction>,
    instruction_pc: Pc,
}

impl Cursor {
    fn capture(frame: &ScriptFrame) -> Self {
        Self {
            function: frame.code.function,
            pc: frame.pc,
            instruction_end: frame.instruction_end,
            member_symbol: frame.member_symbol,
            instruction: frame.instruction,
            instruction_pc: frame.instruction_pc,
        }
    }
    fn publish(self, frame: &mut ScriptFrame) {
        frame.pc = self.pc;
        frame.instruction_end = self.instruction_end;
        frame.member_symbol = self.member_symbol;
        frame.instruction = self.instruction;
        frame.instruction_pc = self.instruction_pc;
    }
    fn advance(&mut self, next: Pc) {
        self.pc = next;
        self.instruction = None;
        self.member_symbol = None;
    }
    #[inline]
    fn fetch(
        &mut self,
        program: &VerifiedProgram,
        window: &mut crate::bytecode::CodeWindow,
        meter: &mut Meter,
    ) -> Result<Option<BodyInstruction>, VmError> {
        if !meter.admits(0, 1, 0) {
            return Ok(None);
        }
        let cached = self.instruction.filter(|_| self.instruction_pc == self.pc);
        let (instruction, next) = if let Some(instruction) = cached {
            (instruction, self.instruction_end)
        } else {
            // CodeStore allocation cannot collect Heap roots or relocate slots.
            let Some(decoded) = program.package().functions[self.function.index()]
                    .code
                    .fetch_budgeted(self.pc.index(), window, &mut |work, allocation| meter
                        .take(0, work, allocation),)?
            else {
                return Ok(None);
            };
            self.instruction = Some(decoded.0);
            self.instruction_pc = self.pc;
            self.instruction_end = Pc(decoded.1 as u32);
            (decoded.0, self.instruction_end)
        };
        Ok(Some(BodyInstruction {
            instruction,
            opcode: instruction_spec(instruction.opcode)
                .expect("verified spec")
                .opcode,
            next,
        }))
    }
}

struct Block<'a> {
    program: &'a VerifiedProgram,
    code_window: &'a mut crate::bytecode::CodeWindow,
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

impl Vm {
    #[cfg(test)]
    pub(super) fn scalar_step(&mut self, meter: &mut Meter) -> Result<ScalarStep, VmError> {
        self.scalar_step_inner(meter, None)
    }

    pub(super) fn scalar_step_clocked(
        &mut self,
        meter: &mut Meter,
        now: &mut dyn FnMut() -> u64,
    ) -> Result<ScalarStep, VmError> {
        self.scalar_step_inner(meter, Some(now))
    }

    fn scalar_step_inner(
        &mut self,
        meter: &mut Meter,
        now: Option<&mut dyn FnMut() -> u64>,
    ) -> Result<ScalarStep, VmError> {
        let result = self.scalar_block(meter, now);
        result
    }

    fn scalar_block(
        &mut self,
        meter: &mut Meter,
        now: Option<&mut dyn FnMut() -> u64>,
    ) -> Result<ScalarStep, VmError> {
        let Some(Frame::Script(frame)) = self.active.frames.data.last() else {
            return Ok(ScalarStep::General);
        };
        if !matches!(frame.phase, ScriptPhase::Body) {
            unreachable!("non-Body Script phases execute in script_execution_block");
        }
        let mut cursor = Cursor::capture(frame);
        let result = self.scalar_body(&mut cursor, None, meter, now);
        let Some(Frame::Script(frame)) = self.active.frames.data.last_mut() else {
            unreachable!("scalar blocks retain the current frame")
        };
        cursor.publish(frame);
        self.finish_scalar(result?, None)
    }

    /// Body32 already owns this frame. Keep its cursor through scalar/general
    /// handoff while publishing the same canonical cursor before leaving a block.
    pub(super) fn scalar_working_step(
        &mut self,
        working: &mut ScriptFrame,
        meter: &mut Meter,
        now: &mut dyn FnMut() -> u64,
    ) -> Result<ScalarStep, VmError> {
        let mut cursor = Cursor::capture(working);
        let result = self.scalar_body(&mut cursor, Some(working), meter, Some(now));
        cursor.publish(working);
        let Some(Frame::Script(stored)) = self.active.frames.data.last_mut() else {
            unreachable!("scalar blocks retain the Body frame")
        };
        cursor.publish(stored);
        let result = result.and_then(|exit| self.finish_scalar(exit, Some(working)));
        result
    }

    fn scalar_body(
        &mut self,
        cursor: &mut Cursor,
        mut working: Option<&mut ScriptFrame>,
        meter: &mut Meter,
        mut now: Option<&mut dyn FnMut() -> u64>,
    ) -> Result<Exit, VmError> {
        let frame = working.as_deref().unwrap_or_else(|| {
            let Some(Frame::Script(frame)) = self.active.frames.data.last() else {
                unreachable!("Body execution retains its current frame")
            };
            frame
        });
        let synchronous = frame.dict_work.is_none();
        let fetched = cursor.fetch(
            &self.program,
            &mut self.code_window,
            meter,
        )?;
        let Some(instruction) = fetched else {
            return Ok(Exit::Budget);
        };
        if !scalar_opcode(instruction.opcode)
            && !(synchronous && synchronous_opcode(instruction.opcode))
        {
            return Ok(Exit::General(instruction.opcode));
        }
        // A fetched handoff needs only the cursor. Capture root/context fields
        // after classification, when an instruction will actually use a block.
        let header = Header::capture(frame);
        let regs_slice = frame.regs;
        let env_slice = frame.env;
        let reg_start = regs_slice.base as usize;
        let reg_end = reg_start + regs_slice.len as usize;
        let (reg_values, env_values): (&mut [Value], Option<&[Value]>) = if synchronous {
            let env_start = env_slice.base as usize;
            let env_end = env_start + env_slice.len as usize;
            if env_start >= reg_end {
                let (head, tail) = self.active.stack.split_at_mut(reg_end);
                (
                    &mut head[reg_start..reg_end],
                    Some(&tail[env_start - reg_end..env_end - reg_end]),
                )
            } else if env_end <= reg_start {
                let (head, tail) = self.active.stack.split_at_mut(reg_start);
                (&mut tail[..regs_slice.len as usize], Some(&head[env_start..env_end]))
            } else {
                (&mut self.active.stack[reg_start..reg_end], None)
            }
        } else {
            (&mut self.active.stack[reg_start..reg_end], None)
        };
        let registers = StackWindow {
            values: reg_values,
            heap: &mut self.heap,
        };
        let mut block = Block {
            program: &self.program,
            code_window: &mut self.code_window,
            registers,
            cursor,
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
        let Some(Frame::Script(stored)) = self.active.frames.data.last_mut() else {
            unreachable!("a borrowed Body window retains its frame")
        };
        let mut check_clock = |cursor: &Cursor, meter: &mut Meter| {
            let now = now.as_deref_mut()?;
            // The exclusive Vm borrow excludes collection, relocation and
            // reentrant mutation during now(). Publish before this host call,
            // including when it unwinds; root values already use their barrier.
            cursor.publish(stored);
            if let Some(working) = working.as_deref_mut() {
                cursor.publish(working);
            }
            Some(meter.deadline_reached(now))
        };
        block.run(meter, Some(instruction), &mut check_clock)
    }

    fn finish_scalar(
        &mut self,
        result: Exit,
        working: Option<&mut ScriptFrame>,
    ) -> Result<ScalarStep, VmError> {
        Ok(match result {
            Exit::Done => ScalarStep::Done,
            Exit::General(opcode) => ScalarStep::Body(opcode),
            Exit::Budget => ScalarStep::Budget,
            Exit::Fault(kind) => {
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
                ScalarStep::Done
            }
        })
    }
}

impl Block<'_> {
    #[inline(always)]
    fn run(
        &mut self,
        meter: &mut Meter,
        mut first: Option<BodyInstruction>,
        check_clock: &mut dyn FnMut(&Cursor, &mut Meter) -> Option<bool>,
    ) -> Result<Exit, VmError> {
        let limit = 32;
        let mut step = 0;
        while step < limit {
            // The outer loop checked the first step. Keep exactly the same
            // clock boundaries without rebuilding a still-current root window.
            if step != 0 && !meter.next_short_step() {
                match check_clock(self.cursor, meter) {
                    Some(false) => {}
                    Some(true) => return Ok(Exit::Budget),
                    None => break,
                }
            }
            step += 1;
            match self.step(meter, first.take())? {
                Exit::Done => {}
                exit => return Ok(exit),
            }
        }
        Ok(Exit::Done)
    }


    fn step(&mut self, meter: &mut Meter, first: Option<BodyInstruction>) -> Result<Exit, VmError> {
        let decoded = if let Some(first) = first {
            first
        } else {
            let Some(instruction) = self.cursor.fetch(
                self.program,
                self.code_window,
                meter,
            )?
            else {
                return Ok(Exit::Budget);
            };
            instruction
        };
        let BodyInstruction {
            instruction,
            opcode: op,
            next,
        } = decoded;
        let [a, b, c] = instruction.operands;
        if self.environment.is_some() && synchronous_opcode(op) {
            return self.synchronous_step(meter, decoded);
        }
        if matches!(op, Opcode::Clear | Opcode::Clear2 | Opcode::Clear3) {
            let work = match op {
                Opcode::Clear => 1,
                Opcode::Clear2 => 2,
                _ => 3,
            };
            if !meter.take(1, work, 0) {
                return Ok(Exit::Budget);
            }
            let result = match op {
                Opcode::Clear => self.registers.clear([a]),
                Opcode::Clear2 => self.registers.clear([a, b]),
                _ => self.registers.clear([a, b, c]),
            };
            if let Err(error) = result {
                return Ok(Exit::Fault(heap_fault(error)));
            }
        } else if matches!(op, Opcode::Jump | Opcode::BranchBool | Opcode::BranchNull) {
            if !meter.admits(1, 1, 0) {
                return Ok(Exit::Budget);
            }
            let Ok(target) = branch_target(op, [a, b, c], |r| {
                self.registers.read(r).map_err(heap_fault)
            }) else {
                return Ok(Exit::General(op));
            };
            assert!(meter.take(1, 1, 0));
            self.cursor.advance(target);
            return Ok(Exit::Done);
        } else {
            if !supported(op) {
                return Ok(Exit::General(op));
            }
            if !meter.admits(1, 1, 0) {
                return Ok(Exit::Budget);
            }
            // Invalid values retain the ordinary source-located fault path.
            let Ok(Some(value)) = self.value(op, b, c) else {
                return Ok(Exit::General(op));
            };
            assert!(meter.take(1, 1, 0));
            if let Err(error) = self.registers.write(a, value) {
                return Ok(Exit::Fault(heap_fault(error)));
            }
        }
        self.cursor.advance(next);
        Ok(Exit::Done)
    }

    fn value(&self, op: Opcode, b: u32, c: u32) -> Result<Option<Value>, FaultKind> {
        Ok(Some(match op {
            Opcode::LoadConst => match self.program.package().constants[b as usize] {
                Const::Null => Value::NULL,
                Const::Bool(v) => Value::bool(v),
                Const::Int(v) => Value::int(v),
                Const::FloatBits(v) => Value::float(f64::from_bits(v)),
                _ => return Ok(None),
            },
            Opcode::Move => self.registers.read(b).map_err(heap_fault)?,
            Opcode::BindRead => {
                let storage = self.program.package().functions[self.cursor.function.index()]
                    .bindings[b as usize]
                    .storage;
                let value = self.registers.read(storage.reg().0).map_err(heap_fault)?;
                if matches!(storage, BindingStorage::Cell(_)) {
                    self.registers.cell_read(value).map_err(heap_fault)?
                } else {
                    value
                }
            }
            Opcode::CellRead => self
                .registers
                .cell_read(self.registers.read(b).map_err(heap_fault)?)
                .map_err(heap_fault)?,
            Opcode::EqNumber => Value::bool(number_matches(
                self.registers.read(b).map_err(heap_fault)?,
                &self.program.package().constants[c as usize],
            )),
            Opcode::Neg | Opcode::Pos | Opcode::Not | Opcode::BitNot => {
                unary(op, self.registers.read(b).map_err(heap_fault)?)?
            }
            _ => {
                let (left, right) = self.registers.read_pair(b, c).map_err(heap_fault)?;
                if left.tag() == ValueTag::Object || right.tag() == ValueTag::Object {
                    return Ok(None);
                }
                binary(op, left, right)?
            }
        }))
    }
}

fn supported(op: Opcode) -> bool {
    matches!(
        op,
        Opcode::LoadConst
            | Opcode::Move
            | Opcode::BindRead
            | Opcode::CellRead
            | Opcode::EqNumber
            | Opcode::Neg
            | Opcode::Pos
            | Opcode::Not
            | Opcode::BitNot
            | Opcode::Add
            | Opcode::Sub
            | Opcode::Mul
            | Opcode::Div
            | Opcode::Rem
            | Opcode::BitAnd
            | Opcode::BitOr
            | Opcode::BitXor
            | Opcode::Shl
            | Opcode::Shr
            | Opcode::Lt
            | Opcode::Le
            | Opcode::Gt
            | Opcode::Ge
    )
}

fn scalar_opcode(op: Opcode) -> bool {
    supported(op)
        || matches!(
            op,
            Opcode::Clear
                | Opcode::Clear2
                | Opcode::Clear3
                | Opcode::Jump
                | Opcode::BranchBool
                | Opcode::BranchNull
        )
}

fn synchronous_opcode(op: Opcode) -> bool {
    matches!(
        op,
        Opcode::BindInit
            | Opcode::BindWrite
            | Opcode::CaptureRead
            | Opcode::IterAdvance
            | Opcode::Eq
            | Opcode::Ne
            | Opcode::MemberGet
            | Opcode::MemberSet
            | Opcode::GlobalRead
            | Opcode::IndexGet
            | Opcode::IndexSet
    )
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
