//! Instruction admission and execution, before general continuation dispatch.
use super::*;

impl Vm {
    pub(super) fn script_body_decoded_step(
        &mut self,
        s: &mut ScriptFrame,
        m: &mut Meter,
        op: Opcode,
    ) -> Result<bool, VmError> {
        debug_assert!(matches!(s.phase, ScriptPhase::Body));
        debug_assert_eq!(s.instruction_pc, s.pc);
        let top = self.active.frames.data.len() - 1;
        let [a, b, c] = s.instruction.expect("fetched by the body loop").operands;
        let next = s.instruction_end;
        let mut plan = InstructionPlan::None;
        if op == Opcode::Return && self.fast_script_return(s, Reg(a), m)? {
            return Ok(true);
        }
        let (work, allocation) = if op == Opcode::Is
            && let Some((branch, accepted, work)) = self.indexed_text_test(s, Reg(b), m)
        {
            plan = InstructionPlan::TextMatch { branch, accepted };
            (work, 0)
        } else {
            match self.instruction_cost(s, op, a, b, c, &mut plan) {
                Ok(cost) => cost,
                Err(error) => {
                    if !m.take(1, 1, 0) {
                        self.publish_body_frame(top, s);
                        return Ok(false);
                    }
                    self.put(s.env, 1, Value::NULL)?;
                    self.clear(s.env, 2)?;
                    s.phase = ScriptPhase::Exit {
                        origin: s.pc,
                        reason: ExitReason::Throw(FaultSeed {
                            fault: None,
                            explicit: None,
                            author_value: false,
                            awaited: None,

                            kind: vm_fault(error),
                            location: self.loc(s.code, s.pc),
                        }),
                        skip: None,
                    };
                    self.publish_body_frame(top, s);
                    return Ok(true);
                }
            }
        };
        let cost = (work, allocation);
        if matches!(op, Opcode::Call | Opcode::CallNoWait)
            && self.direct_native_leaf(s, Reg(a), DescriptorId(b), next, &plan, cost, m)?
        {
            self.publish_body_frame(top, s);
            return Ok(true);
        }
        if !m.take(1, work, allocation) {
            self.publish_body_frame(top, s);
            return Ok(false);
        }
        s.instruction = None;
        let step = match plan {
            InstructionPlan::Callee(callee) => self.execute_call(s, op, a, b, next, Some(callee)),
            InstructionPlan::Constant(load) => {
                self.execute_constant(s, Reg(a), ConstId(b), load, next)
            }
            InstructionPlan::StringLiteral(subject) => subject.and_then(|subject| {
                let TypeDef::StringLiteral(text) = &self.program.package().types[c as usize] else {
                    unreachable!("planned literal type check")
                };
                let accepted = subject.is_some_and(|value| {
                    types::string_equal_bytes(&self.heap, value, text).unwrap_or(false)
                });
                self.write(s.regs, Reg(a), Value::bool(accepted))?;
                s.pc = next;
                Ok(false)
            }),
            InstructionPlan::TextMatch { branch, accepted } => {
                self.write(s.regs, Reg(a), Value::bool(accepted)).map(|()| {
                    s.pc = branch;
                    s.instruction_end = branch;
                    false
                })
            }
            InstructionPlan::None => self.execute(s, op, a, b, c, next),
        };
        match step {
            Ok(true) => {
                // Call/await committed this cursor before pushing the successor.
                if matches!(op, Opcode::Call | Opcode::CallNoWait | Opcode::Await)
                    && self.active.frames.data.len() != top + 1
                {
                    return Ok(true);
                }
                self.publish_body_frame(top, s);
                return Ok(true);
            }
            Ok(false) => {}
            Err(kind) => {
                self.abort_class(s)?;
                self.put(s.env, 1, Value::NULL)?;
                self.clear(s.env, 2)?;
                s.phase = ScriptPhase::Exit {
                    origin: s.pc,
                    reason: ExitReason::Throw(FaultSeed {
                        fault: None,
                        explicit: None,
                        author_value: false,
                        awaited: None,

                        kind,
                        location: self.loc(s.code, s.pc),
                    }),
                    skip: None,
                };
            }
        }
        self.publish_body_frame(top, s);
        Ok(true)
    }

    #[inline(never)]
    fn fast_script_return(
        &mut self,
        s: &mut ScriptFrame,
        reg: Reg,
        m: &mut Meter,
    ) -> Result<bool, VmError> {
        let f = &self.program.package().functions[s.code.function.index()];
        if !f.regions.is_empty()
            || s.generator
            || s.dict_work.is_some()
            || !self.active.caught.data.is_empty()
            || !self.active.unwinds.data.is_empty()
        {
            return Ok(false);
        }
        let ReturnTo::Register {
            frame: caller_id,
            reg: dest_reg,
            ..
        } = s.ret
        else {
            return Ok(false);
        };
        let return_type = self.program.package().signatures[f.signature.index()].return_type;
        let return_work = 1 + self.type_checks.extra(return_type);
        if return_work >= 32 {
            return Ok(false);
        }
        let total_work = return_work + 4;
        if !m.admits_short_steps(3) || !m.admits(1, total_work, 0) {
            return Ok(false);
        }
        let Ok(caller_index) = self.index(caller_id) else {
            return Ok(false);
        };
        let Frame::Script(parent) = &self.active.frames.data[caller_index] else {
            return Ok(false);
        };
        let parent_regs = parent.regs;
        if self.is_initialized(s.env, 3) {
            return Ok(false);
        }
        let Ok(value) = self.read(s.regs, reg) else {
            return Ok(false);
        };
        if self.check_type(return_type, value).is_err() {
            return Ok(false);
        }
        assert!(m.take(1, total_work, 0));
        self.put(parent_regs, dest_reg.0, value)?;
        self.active.stack.truncate(s.stack_base as usize);
        self.active.frames.data.pop();
        Ok(true)
    }

    fn indexed_text_test(
        &self,
        s: &ScriptFrame,
        source: Reg,
        meter: &mut Meter,
    ) -> Option<(Pc, bool, u64)> {
        let index = self.program.text_match(s.code.function, s.pc)?;
        let subject = self.read(s.regs, source).ok()?;
        let length = (subject.tag() == ValueTag::Object)
            .then(|| self.heap.read_object(subject).ok())
            .flatten()
            .filter(|object| object.kind() == ObjectKind::String)
            .map(|object| object.len() as usize)
            .filter(|&len| index.accepts_length(len));
        let work = length.map_or(3, |len| index.work(len));
        // Tight slices still admit the original test one instruction at a time.
        if !meter.admits(1, work, 0) {
            return None;
        }
        let bytes = if let Some(length) = length {
            let bytes = self.heap.byte_segment(subject, 0).ok()?;
            if bytes.len() != length {
                return None;
            }
            Some(bytes)
        } else {
            None
        };
        let (branch, accepted) = index.select(bytes);
        Some((branch, accepted, work))
    }
}
