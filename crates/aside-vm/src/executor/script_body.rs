//! Instruction admission and execution, before general continuation dispatch.
use super::*;

impl Vm {
    pub(super) fn script_body_decoded_step(
        &mut self,
        s: &mut ScriptFrame,
        m: &mut Meter,
        op: Opcode,
    ) -> Result<bool, VmError> {
        debug_assert!(s.pending.is_none());
        debug_assert_eq!(s.instruction_pc, s.pc);
        let top = self.active.frames.data.len() - 1;
        let [a, b, c] = s.instruction.expect("fetched by the body loop").operands;
        let next = s.instruction_end;
        let mut plan = InstructionPlan::None;
        let (work, allocation) = match self.instruction_cost(s, op, a, b, c, &mut plan) {
            Ok(cost) => cost,
            Err(error) => {
                if !m.take(1, 1, 0) {
                    self.publish_body_frame(top, s);
                    return Ok(false);
                }
                self.put(s.env, 1, Value::NULL)?;
                self.clear(s.env, 2)?;
                s.pending = Some(Pending::Exit {
                    origin: Some(s.pc),
                    reason: ExitReason::Throw(FaultSeed {
                        fault: None,
                        explicit: None,
                        value_ready: false,
                        awaited: None,

                        kind: vm_fault(error),
                        location: self.loc(s.code, s.pc),
                    }),
                    skip: None,
                });
                self.publish_body_frame(top, s);
                return Ok(true);
            }
        };
        if !m.admits(1, work, allocation) {
            self.publish_body_frame(top, s);
            return Ok(false);
        }
        if let InstructionPlan::Constant(load) = plan {
            plan = InstructionPlan::Constant(load.fetch(self)?);
        }
        m.commit(1, work, allocation);
        s.instruction = None;
        let step = match plan {
            InstructionPlan::Constant(load) => {
                self.execute_constant(s, Reg(a as u8), ConstId(b), load, next)
            }
            InstructionPlan::StringLiteral(subject) => subject.and_then(|subject| {
                let TypeDef::StringLiteral(text) = &self.program.package().types[c as usize] else {
                    unreachable!("planned literal type check")
                };
                let accepted = subject.is_some_and(|value| {
                    types::string_equal_bytes(&self.heap, value, text).unwrap_or(false)
                });
                self.write(s.regs, Reg(a as u8), Value::bool(accepted))?;
                s.pc = next;
                Ok(false)
            }),
            InstructionPlan::None => self.execute(s, op, a, b, c, next),
        };
        match step {
            Ok(true) => {
                // Call/await committed this cursor before pushing the successor.
                if (op.is_call() || op == Opcode::Await) && self.active.frames.data.len() != top + 1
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
                s.pending = Some(Pending::Exit {
                    origin: Some(s.pc),
                    reason: ExitReason::Throw(FaultSeed {
                        fault: None,
                        explicit: None,
                        value_ready: false,
                        awaited: None,

                        kind,
                        location: self.loc(s.code, s.pc),
                    }),
                    skip: None,
                });
            }
        }
        self.publish_body_frame(top, s);
        Ok(true)
    }

    #[inline(always)]
    pub(super) fn return_step(
        &mut self,
        s: &mut ScriptFrame,
        reg: Reg,
        meter: &mut Meter,
    ) -> Result<bool, VmError> {
        let top = self.active.frames.data.len() - 1;
        let f = &self.program.package().functions[s.code.function.index()];
        let ty = self.program.package().signatures[f.signature.index()].return_type;
        let work = 1 + self.type_checks.extra(ty);
        if !meter.take(1, work, 0) {
            self.publish_body_frame(top, s);
            return Ok(false);
        }
        s.instruction = None;
        let result = self.read(s.regs, reg).and_then(|value| {
            if f.kind == FunctionKind::Generator && !s.generator {
                return Err(FaultKind::InvalidState);
            }
            self.check_type(ty, value)?;
            Ok(value)
        });
        match result {
            Ok(value) => {
                if f.regions.is_empty()
                    && !s.generator
                    && matches!(s.ret, ReturnTo::Register { .. })
                    && meter.take(0, 1 + self.upvalue_work(s) + self.commit_work(s.ret), 0)
                {
                    return self.complete_script(s, value, None, None);
                }
                self.put(s.env, 1, value)?;
                s.pending = Some(Pending::Exit {
                    origin: Some(s.pc),
                    reason: ExitReason::Return,
                    skip: None,
                });
            }
            Err(kind) => self.collection_fault(s, kind)?,
        }
        self.publish_script_frame(top, s);
        Ok(true)
    }
}
