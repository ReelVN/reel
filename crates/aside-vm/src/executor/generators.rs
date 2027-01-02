//! Generators transfer ordinary frame windows to a traceable heap record.
//!
//! Each copy step preserves the initialized bitmap and charges its own work.
//! Suspended state owns no unconditional roots, and collecting it runs no code.
use super::*;

const STATE: u32 = 0;
const FUNCTION: u32 = 1;
const PC: u32 = 2;
const MODULE: u32 = 3;
const CLOSURE: u32 = 4;
const EFFECTS: u32 = 5;
const CONTEXT: u32 = 6;
const RESULT: u32 = 7;
const WINDOWS: u32 = 8;
const CAUGHT: u32 = 10;
const LOGICAL_ID: u32 = 11;
const HEADER: usize = 12;
pub(super) fn creation_cost() -> (u64, u64) {
    (HEADER as u64 + 2, Values::allocation_bytes(HEADER as u64))
}

const NEW: i64 = 0;
const SUSPENDED: i64 = 1;
const RUNNING: i64 = 2;
const CLOSING: i64 = 3;
const COMPLETE: i64 = 4;
const CLOSED: i64 = 5;

#[derive(Clone, Copy)]
pub(super) enum GeneratorAction {
    Pair(Reg),
    Advance { done: Reg, value: Reg },
    Close(Option<Reg>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum GeneratorResume {
    First,
    Next,
    Close,
}

impl Vm {
    fn generator_slot(&self, s: &ScriptFrame) -> u32 {
        4 + self.program.package().functions[s.code.function.index()]
            .regions
            .len() as u32
            * 2
    }

    fn generator_value(&self, s: &ScriptFrame) -> Result<Value, VmError> {
        self.value(s.env, self.generator_slot(s))
    }

    fn generator_integer(&self, generator: Value, field: u32) -> Result<i64, VmError> {
        self.heap
            .as_int(self.heap.get_field(generator, field)?)
            .ok_or(VmError::Contract("generator metadata"))
    }

    fn generator_seed(&self, fault: Value) -> Result<FaultSeed, VmError> {
        let id = self.heap.fault_id(fault)?;
        let info = self.heap.fault_info(id)?;
        Ok(FaultSeed {
            kind: info.kind,
            location: info.location,
            fault: Some(id),
            explicit: None,
            value_ready: true,
            awaited: None,
        })
    }

    pub(super) fn generator_begin(
        &mut self,
        s: &mut ScriptFrame,
        generator: Value,
        action: GeneratorAction,
    ) -> Result<(), FaultKind> {
        if !self.is_text(generator, ObjectKind::Generator) {
            return Err(FaultKind::Type);
        }
        if s.effects.0 & Effects::WRITE == 0 || s.context.derived {
            return Err(FaultKind::Effect);
        }
        let state = self.generator_integer(generator, STATE).map_err(vm_fault)?;
        if state == RUNNING || state == CLOSING {
            return Err(FaultKind::InvalidState);
        }
        self.put(s.env, 1, generator).map_err(vm_fault)?;
        self.clear(s.env, 2).map_err(vm_fault)?;
        s.set_pending(Some(Pending::GeneratorStart { action, call: s.pc }));
        s.pc = s.instruction_end;
        Ok(())
    }

    fn generator_deliver(
        &mut self,
        ret: ReturnTo,
        done: bool,
        value: Value,
        cause: Option<Value>,
        error: Option<FaultSeed>,
    ) -> Result<bool, VmError> {
        let ReturnTo::Generator {
            frame,
            call,
            action,
        } = ret
        else {
            return self.commit(ret, value, cause, error);
        };
        let i = self.index(frame)?;
        let Frame::Script(parent) = &self.active.frames.data[i] else {
            return Err(VmError::Contract("generator caller"));
        };
        let parent_env = parent.env;
        let parent_regs = parent.regs;
        if error.is_some() {
            return self.commit(
                ReturnTo::Register {
                    frame,
                    call,
                    reg: Reg(0),
                },
                value,
                cause,
                error,
            );
        }
        match action {
            GeneratorAction::Pair(reg) => {
                // The private builder is admitted before resuming user code.
                let pair = self.value(parent_env, 2)?;
                self.heap.set_field(pair, 0, Value::bool(done))?;
                self.heap.set_field(pair, 1, value)?;
                self.heap.seal_tuple(pair)?;
                self.put(parent_regs, reg.operand(), pair)?;
            }
            GeneratorAction::Advance { done: d, value: v } => {
                self.put(parent_regs, d.operand(), Value::bool(done))?;
                self.put(parent_regs, v.operand(), value)?;
            }
            GeneratorAction::Close(reg) => {
                if let Some(reg) = reg {
                    self.put(parent_regs, reg.operand(), Value::NULL)?;
                }
            }
        }
        self.clear(parent_env, 1)?;
        self.clear(parent_env, 2)?;
        if let Frame::Script(parent) = &mut self.active.frames.data[i] {
            parent.set_pending(None);
        }
        Ok(true)
    }

    pub(super) fn generator_commit_error(
        &mut self,
        ret: ReturnTo,
        value: Value,
        cause: Option<Value>,
        error: Option<FaultSeed>,
    ) -> Result<bool, VmError> {
        self.generator_deliver(ret, true, value, cause, error)
    }

    pub(super) fn create_generator(&mut self, s: &mut ScriptFrame) -> Result<(), VmError> {
        let context = i64::from(s.context.no_wait)
            | (i64::from(s.context.init) << 1)
            | (i64::from(s.context.derived) << 2);
        let mut fields = [Value::NULL; HEADER];
        let id = self.serial()?;
        fields[LOGICAL_ID as usize] = self.heap.int(id as i64)?;
        for (index, value) in [
            (STATE, NEW),
            (FUNCTION, i64::from(s.code.function.0)),
            (PC, i64::from(s.pc.0)),
            (MODULE, i64::from(s.module.0)),
            (CLOSURE, i64::from(s.closure)),
            (EFFECTS, i64::from(s.effects.0)),
            (CONTEXT, context),
        ] {
            fields[index as usize] = Value::int(value);
        }
        match self.heap.alloc_record(ObjectKind::Generator, &fields) {
            Ok(generator) => {
                self.put(s.env, self.generator_slot(s), generator)?;
                s.set_pending(Some(Pending::GeneratorCapture {
                    part: 0,
                    index: 0,
                    created: true,
                }));
            }
            Err(error) => self.preparation_fault(s, heap_fault(error))?,
        }
        Ok(())
    }

    pub(super) fn generator_capture_step(
        &mut self,
        s: &mut ScriptFrame,
        part: u32,
        index: u32,
        created: bool,
        meter: &mut Meter,
    ) -> Result<bool, VmError> {
        let generator = self.generator_value(s)?;
        if part < 2 {
            let range = [s.regs, s.env][part as usize];
            let len = range.len;
            let array = self.heap.get_field(generator, WINDOWS + part)?;
            if array.same_bits(Value::NULL) {
                if !meter.take(0, 2, 0) {
                    return Ok(false);
                }
                match self.heap.alloc_array(&[]) {
                    Ok(array) => self.heap.set_field(generator, WINDOWS + part, array)?,
                    Err(error) => {
                        self.generator_capture_fault(s, created, error)?;
                        return Ok(true);
                    }
                }
                return Ok(true);
            }
            if index < len {
                let stored = self.heap.info(array)?.len;
                let extra = if stored <= index * 2 {
                    self.heap.append_growth(array, 2)?
                } else {
                    0
                };
                if !meter.take(0, 4, extra) {
                    return Ok(false);
                }
                let input = range.slot_read(self, index);
                let (initialized, value) = match input {
                    Ok(value) => (true, value),
                    Err(HeapError::UninitializedSlot) => (false, Value::NULL),
                    Err(error) => return Err(error.into()),
                };
                let copied = if stored <= index * 2 {
                    self.heap
                        .array_push(array, Value::bool(initialized))
                        .and_then(|()| self.heap.array_push(array, value))
                } else {
                    self.heap
                        .set_field(array, index * 2, Value::bool(initialized))
                        .and_then(|()| self.heap.set_field(array, index * 2 + 1, value))
                };
                if let Err(error) = copied {
                    self.generator_capture_fault(s, created, error)?;
                    return Ok(true);
                }
                s.set_pending(Some(Pending::GeneratorCapture {
                    part,
                    index: index + 1,
                    created,
                }));
            } else {
                if !meter.take(0, 1, 0) {
                    return Ok(false);
                }
                s.set_pending(Some(Pending::GeneratorCapture {
                    part: part + 1,
                    index: 0,
                    created,
                }));
            }
            return Ok(true);
        }
        if part == 2 {
            let caught = self.heap.get_field(generator, CAUGHT)?;
            if caught.same_bits(Value::NULL) {
                if !meter.take(0, 2, 0) {
                    return Ok(false);
                }
                match self.heap.alloc_array(&[]) {
                    Ok(array) => self.heap.set_field(generator, CAUGHT, array)?,
                    Err(error) => self.generator_capture_fault(s, created, error)?,
                }
                return Ok(true);
            }
            let record = self.active.caught.data.get(index as usize).copied();
            let extra = if record.is_some_and(|record| record.frame == s.id) {
                self.heap.append_growth(caught, 3)?
            } else {
                0
            };
            if !meter.take(0, 5, extra) {
                return Ok(false);
            }
            if let Some(record) = record {
                if record.frame != s.id {
                    s.set_pending(Some(Pending::GeneratorCapture {
                        part,
                        index: index + 1,
                        created,
                    }));
                    return Ok(true);
                }
                let saved = self
                    .heap
                    .array_push(caught, Value::int(i64::from(record.region.0)))
                    .and_then(|()| {
                        self.heap.array_push(
                            caught,
                            record.info.fault.map_or(Value::NULL, FaultId::as_value),
                        )
                    })
                    .and_then(|()| {
                        let activation = self.heap.int(record.activation as i64)?;
                        self.heap.array_push(caught, activation)
                    });
                if let Err(error) = saved {
                    self.generator_capture_fault(s, created, error)?;
                    return Ok(true);
                }
                s.set_pending(Some(Pending::GeneratorCapture {
                    part,
                    index: index + 1,
                    created,
                }));
            } else {
                s.set_pending(Some(Pending::GeneratorCapture {
                    part: 3,
                    index: 0,
                    created,
                }));
            }
            return Ok(true);
        }
        let catches = self.active.caught.data.len() as u64;
        if !meter.take(0, catches + self.commit_work(s.ret) + 4, 0) {
            return Ok(false);
        }
        // The catch is visible to cancellation until this yield is published.
        self.active
            .caught
            .data
            .retain(|record| record.frame != s.id);
        self.heap
            .set_field(generator, PC, Value::int(i64::from(s.pc.0)))?;
        self.heap.set_field(
            generator,
            STATE,
            Value::int(if created { NEW } else { SUSPENDED }),
        )?;
        let value = if created {
            generator
        } else {
            self.heap.get_field(generator, RESULT)?
        };
        let delivered = if created {
            self.commit(s.ret, value, None, None)?
        } else {
            self.generator_deliver(s.ret, false, value, None, None)?
        };
        if !delivered {
            return Ok(true);
        }
        self.heap.set_field(generator, RESULT, Value::NULL)?;
        let mut detached = s.body_unchecked();
        detached.generator = false;
        self.release_script_frame(&detached)?;
        self.active.frames.data.pop();
        Ok(true)
    }

    fn generator_capture_fault(
        &mut self,
        s: &mut ScriptFrame,
        created: bool,
        error: HeapError,
    ) -> Result<(), VmError> {
        if created {
            self.preparation_fault(s, heap_fault(error))
        } else {
            s.pc = Pc(self
                .functions
                .code(s.code.function.index())
                .previous_pc(s.pc.index())
                .expect("generator resume PC") as u32);
            self.collection_fault(s, heap_fault(error))
        }
    }

    pub(super) fn generator_start_step(
        &mut self,
        s: &mut ScriptFrame,
        action: GeneratorAction,
        call: Pc,
        meter: &mut Meter,
    ) -> Result<bool, VmError> {
        let generator = self.value(s.env, 1)?;
        let state = self.generator_integer(generator, STATE)?;
        let ret = ReturnTo::Generator {
            frame: s.id,
            call,
            action,
        };
        if matches!(action, GeneratorAction::Pair(_)) && !self.is_initialized(s.env, 2) {
            if !meter.take(0, 3, Values::allocation_bytes(2)) {
                return Ok(false);
            }
            match self.heap.alloc_array(&[Value::NULL, Value::NULL]) {
                Ok(pair) => self.put(s.env, 2, pair)?,
                Err(error) => {
                    s.pc = call;
                    self.collection_fault(s, heap_fault(error))?;
                }
            }
            return Ok(true);
        }
        if state >= COMPLETE {
            if !meter.take(0, 5, 0) {
                return Ok(false);
            }
            self.generator_deliver(ret, true, Value::NULL, None, None)?;
            // The caller is the current frame in this branch.
            let i = self.index(s.id)?;
            let Frame::Script(current) = &mut self.active.frames.data[i] else {
                unreachable!()
            };
            *s = current.take_for_resume();
            return Ok(true);
        }
        if state == RUNNING || state == CLOSING {
            if !meter.take(0, 1, 0) {
                return Ok(false);
            }
            self.collection_fault(s, FaultKind::InvalidState)?;
            return Ok(true);
        }
        if state == NEW && matches!(action, GeneratorAction::Close(_)) {
            if !meter.take(0, 10, 0) {
                return Ok(false);
            }
            self.generator_terminal(generator, CLOSED)?;
            self.generator_deliver(ret, true, Value::NULL, None, None)?;
            let i = self.index(s.id)?;
            let Frame::Script(current) = &mut self.active.frames.data[i] else {
                unreachable!()
            };
            *s = current.take_for_resume();
            return Ok(true);
        }
        let mut lengths = [0u32; 2];
        for (part, length) in lengths.iter_mut().enumerate() {
            *length = self
                .heap
                .info(self.heap.get_field(generator, WINDOWS + part as u32)?)?
                .len
                / 2;
        }
        let values: u64 = lengths.iter().map(|&n| u64::from(n)).sum();
        if !meter.take(0, values + 20, 0) {
            return Ok(false);
        }
        if self.active.frames.data.len() == self.limits.max_frames as usize {
            self.collection_fault(s, FaultKind::Resource)?;
            return Ok(true);
        }
        let function = FunctionId(
            u32::try_from(self.generator_integer(generator, FUNCTION)?)
                .map_err(|_| VmError::Contract("generator function"))?,
        );
        let pc = Pc(u32::try_from(self.generator_integer(generator, PC)?)
            .map_err(|_| VmError::Contract("generator pc"))?);
        let flags = self.generator_integer(generator, CONTEXT)?;
        let saved = ContextFlags {
            no_wait: true,
            init: flags & 2 != 0,
            derived: flags & 4 != 0,
        };
        if self.active.stack.len() as u64 + values > self.limits.max_stack_values as u64 {
            s.pc = call;
            self.collection_fault(s, heap_fault(HeapError::WindowCapacity))?;
            return Ok(true);
        }
        let parent = self.index(s.id)?;
        let stack_base = self.active.stack.len() as u32;
        let setup: Result<ScriptFrame, VmError> = (|| {
            self.active.frames.reserve_slot(self.limits.max_frames)?;
            let regs = self.alloc_stack_slice(lengths[0])?;
            let env = self.alloc_stack_slice(lengths[1])?;
            let id = FrameId(self.serial()?);
            let mut frame = ScriptFrame {
                id,
                code: CodeRef {
                    function,
                    version: self.program.package().content_version,
                },
                module: ModuleInstanceId(self.generator_integer(generator, MODULE)? as u32),
                pc,
                instruction_end: Pc(0),
                member_symbol: None,
                stack_base,
                regs,
                env,
                args: StackSlice::EMPTY,
                argument_count: 0,
                closure: self.generator_integer(generator, CLOSURE)? != 0,
                effects: Effects(self.generator_integer(generator, EFFECTS)? as u32 & s.effects.0),
                context: ContextFlags {
                    no_wait: true,
                    init: saved.init || s.context.init,
                    derived: saved.derived || s.context.derived,
                },
                ret,
                cold: Some(Box::new(ScriptContinuation {
                    pending: Some(Pending::GeneratorRestore {
                        part: 0,
                        index: 0,
                        resume: if state == NEW {
                            GeneratorResume::First
                        } else if matches!(action, GeneratorAction::Close(_)) {
                            GeneratorResume::Close
                        } else {
                            GeneratorResume::Next
                        },
                    }),
                    dict_work: None,
                })),
                generator: true,
            };
            frame.context = inherit(frame.context, Context::NoWait);
            self.put(frame.env, self.generator_slot(&frame), generator)?;
            self.heap.set_field(
                generator,
                STATE,
                Value::int(if matches!(action, GeneratorAction::Close(_)) {
                    CLOSING
                } else {
                    RUNNING
                }),
            )?;
            self.heap.set_field(generator, RESULT, Value::NULL)?;
            s.set_pending(None);
            self.publish_script_frame(parent, s);
            Ok(frame)
        })();
        match setup {
            Ok(frame) => {
                self.active.frames.data.push(Frame::Script(frame));
            }
            Err(error) => {
                self.active.stack.truncate(stack_base as usize);
                s.pc = call;
                self.collection_fault(s, vm_fault(error))?;
                return Ok(true);
            }
        }
        Ok(true)
    }

    pub(super) fn generator_restore_step(
        &mut self,
        s: &mut ScriptFrame,
        part: u32,
        index: u32,
        resume: GeneratorResume,
        meter: &mut Meter,
    ) -> Result<bool, VmError> {
        let generator = self.generator_value(s)?;
        if part < 2 {
            if !meter.take(0, 6, 0) {
                return Ok(false);
            }
            let range = [s.regs, s.env][part as usize];
            let len = range.len;
            if index < len {
                let array = self.heap.get_field(generator, WINDOWS + part)?;
                if self
                    .heap
                    .get_field(array, index * 2)?
                    .as_bool()
                    .ok_or(VmError::Contract("generator bitmap"))?
                {
                    self.put(range, index, self.heap.get_field(array, index * 2 + 1)?)?;
                } else if !(part == 1 && index == self.generator_slot(s)) {
                    self.clear(range, index)?;
                }
                // Move the root as it is restored. The next yield reuses this cell.
                self.heap.set_field(array, index * 2 + 1, Value::NULL)?;
                s.set_pending(Some(Pending::GeneratorRestore {
                    part,
                    index: index + 1,
                    resume,
                }));
            } else {
                s.set_pending(Some(Pending::GeneratorRestore {
                    part: part + 1,
                    index: 0,
                    resume,
                }));
            }
            return Ok(true);
        }
        let caught = self.heap.get_field(generator, CAUGHT)?;
        let len = self.heap.info(caught)?.len;
        if len != 0 {
            if !meter.take(0, 10, 0) {
                return Ok(false);
            }
            if self.active.caught.data.len() == self.limits.max_unwinds as usize {
                self.collection_fault(s, FaultKind::Resource)?;
                return Ok(true);
            }
            if let Err(error) = self.active.caught.reserve_slot(self.limits.max_unwinds) {
                self.block_heap(error)?;
                return Ok(true);
            }
            // Catch lookup uses region and activation, independent of record order.
            let index = len
                .checked_sub(3)
                .ok_or(VmError::Contract("generator catch"))?;
            let region = RegionId(
                self.heap
                    .get_field(caught, index)?
                    .as_int()
                    .ok_or(VmError::Contract("generator catch"))? as u32,
            );
            let info = self.generator_seed(self.heap.get_field(caught, index + 1)?)?;
            let activation =
                self.heap
                    .as_int(self.heap.get_field(caught, index + 2)?)
                    .ok_or(VmError::Contract("generator catch activation"))? as u64;
            self.active.caught.data.push(CaughtFault {
                frame: s.id,
                region,
                info,
                activation,
            });
            for _ in 0..3 {
                self.heap.array_pop(caught)?;
            }
            return Ok(true);
        }
        if !meter.take(0, 8, 0) {
            return Ok(false);
        }
        let next = if matches!(self.active.cancellation, Cancellation::Cooperative) {
            // Cancellation at a suspension unwinds from the yield, even when
            // the next PC is outside its enclosing try block.
            s.pc = Pc(self
                .functions
                .code(s.code.function.index())
                .previous_pc(s.pc.index())
                .expect("suspended yield") as u32);
            None
        } else if resume == GeneratorResume::Close {
            self.put(s.env, 1, Value::NULL)?;
            self.clear(s.env, 2)?;
            Some(Pending::Exit {
                origin: Some(Pc(self
                    .functions
                    .code(s.code.function.index())
                    .previous_pc(s.pc.index())
                    .expect("generator origin PC")
                    as u32)),
                reason: ExitReason::GeneratorClose {
                    logical_id: self.generator_integer(generator, LOGICAL_ID)? as u64,
                    activation: s.id.0,
                },
                skip: None,
            })
        } else {
            None
        };
        s.set_pending(next);
        Ok(true)
    }

    fn generator_terminal(&mut self, generator: Value, state: i64) -> Result<(), VmError> {
        self.heap.set_field(generator, STATE, Value::int(state))?;
        self.heap.set_field(generator, RESULT, Value::NULL)?;
        for field in WINDOWS..=CAUGHT {
            self.heap.set_field(generator, field, Value::NULL)?;
        }
        Ok(())
    }

    pub(super) fn generator_release(
        &mut self,
        s: &ScriptFrame,
        value: Value,
        cause: Option<Value>,
        error: Option<FaultSeed>,
    ) -> Result<bool, VmError> {
        let generator = self.generator_value(s)?;
        let state = if error.is_some() || self.generator_integer(generator, STATE)? == CLOSING {
            CLOSED
        } else {
            COMPLETE
        };
        self.generator_terminal(generator, state)?;
        self.generator_deliver(s.ret, true, value, cause, error)
    }

    pub(super) fn generator_abandon(&mut self, s: &ScriptFrame) -> Result<(), VmError> {
        let generator = self.generator_value(s)?;
        if matches!(self.generator_integer(generator, STATE)?, RUNNING | CLOSING) {
            self.generator_terminal(generator, CLOSED)?;
        }
        Ok(())
    }

    pub(super) fn generator_yield(
        &mut self,
        s: &mut ScriptFrame,
        result: Reg,
        item: Reg,
    ) -> Result<(), FaultKind> {
        if !s.generator || self.active.unwinds.data.iter().any(|u| u.frame == s.id) {
            return Err(FaultKind::InvalidState);
        }
        let generator = self.generator_value(s).map_err(vm_fault)?;
        let value = self.read(s.regs, item)?;
        self.heap
            .set_field(generator, RESULT, value)
            .map_err(heap_fault)?;
        self.write(s.regs, result, Value::NULL)?;
        s.pc = s.instruction_end;
        s.set_pending(Some(Pending::GeneratorCapture {
            part: 0,
            index: 0,
            created: false,
        }));
        Ok(())
    }
}
