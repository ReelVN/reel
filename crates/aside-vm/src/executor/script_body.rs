//! Instruction admission and execution, before general continuation dispatch.
use super::*;

impl Vm {
    pub(super) fn script_body_decoded_step(
        &mut self,
        s: &mut ScriptFrame,
        m: &mut Meter,
        op: Opcode,
        [a, b, c]: [u32; 3],
    ) -> Result<bool, VmError> {
        debug_assert!(!s.has_pending());
        let top = self.active.frames.data.len() - 1;
        let next = s.instruction_end;
        let mut plan = None;
        let (work, allocation, invalidation) =
            match self.instruction_cost(s, op, a, b, c, &mut plan) {
                Ok(cost) => cost,
                Err(error) => {
                    if !m.take(1, 1, 0) {
                        self.publish_body_frame(top, s);
                        return Ok(false);
                    }
                    self.put(s.env, 1, Value::NULL)?;
                    self.clear(s.env, 2)?;
                    s.set_pending(Some(Pending::Exit {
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
                    }));
                    self.publish_body_frame(top, s);
                    return Ok(true);
                }
            };
        let total_work = work.saturating_add(invalidation);
        if !m.admits(1, total_work, allocation) {
            self.publish_body_frame(top, s);
            return Ok(false);
        }
        let load = plan.map(|load| load.fetch(self)).transpose()?;
        m.commit(1, total_work, allocation);
        m.note_invalidation(invalidation);
        let traversal_before = self.heap.property_traversal_work();
        let step = match load {
            Some(load) => self.execute_constant(s, Reg(a as u8), ConstId(b), load, next),
            None => self.execute(s, op, a, b, c, next),
        };
        let traversal_delta = self
            .heap
            .property_traversal_work()
            .saturating_sub(traversal_before);
        let extra = traversal_delta.saturating_sub(m.take_pre_admitted_invalidation());
        m.charge_extra_work(extra);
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
                s.set_pending(Some(Pending::Exit {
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
                }));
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
                    && matches!(s.ret, ReturnTo::Register { .. } | ReturnTo::Delivery)
                    && meter.take(0, 1 + self.upvalue_work(s) + self.commit_work(s.ret), 0)
                {
                    return self.complete_script(s, value, None, None);
                }
                self.put(s.env, 1, value)?;
                s.set_pending(Some(Pending::Exit {
                    origin: Some(s.pc),
                    reason: ExitReason::Return,
                    skip: None,
                }));
            }
            Err(kind) => self.collection_fault(s, kind)?,
        }
        self.publish_script_frame(top, s);
        Ok(true)
    }
}
