//! Instruction admission and execution, before general continuation dispatch.
use super::*;

impl Vm {
    pub(super) fn script_body_step(
        &mut self,
        s: &mut ScriptFrame,
        m: &mut Meter,
    ) -> Result<bool, VmError> {
        if !m.admits(0, 1, 0) {
            return Ok(false);
        }
        let (instruction, next_pc) =
            if let Some(instruction) = s.instruction.filter(|_| s.instruction_pc == s.pc) {
                (instruction, s.instruction_end.index())
            } else {
                let Some(decoded) = step_cost!(
                    self,
                    Fetch,
                    self.program.package().functions[s.code.function.index()]
                        .code
                        .fetch_budgeted(
                            s.pc.index(),
                            &mut self.code_window,
                            &mut |work, allocation| m.take(0, work, allocation),
                        )
                )?
                else {
                    return Ok(false);
                };
                s.instruction = Some(decoded.0);
                s.instruction_pc = s.pc;
                decoded
            };
        let opcode = instruction_spec(instruction.opcode)
            .expect("verified spec")
            .opcode;
        self.script_body_instruction(
            s,
            m,
            scalars::BodyInstruction {
                instruction,
                opcode,
                next: Pc(next_pc as u32),
            },
        )
    }

    pub(super) fn script_body_decoded_step(
        &mut self,
        s: &mut ScriptFrame,
        m: &mut Meter,
        opcode: Opcode,
    ) -> Result<bool, VmError> {
        debug_assert!(matches!(s.phase, ScriptPhase::Body));
        debug_assert_eq!(s.instruction_pc, s.pc);
        #[cfg(feature = "execution-counts")]
        self.execution_counts.step(&s.phase);
        self.script_body_instruction(
            s,
            m,
            scalars::BodyInstruction {
                instruction: s
                    .instruction
                    .expect("Body handoff retains its fetched instruction"),
                opcode,
                next: s.instruction_end,
            },
        )
    }

    fn script_body_instruction(
        &mut self,
        s: &mut ScriptFrame,
        m: &mut Meter,
        decoded: scalars::BodyInstruction,
    ) -> Result<bool, VmError> {
        let top = self.active.frames.data.len() - 1;
        let scalars::BodyInstruction {
            instruction,
            opcode: mut op,
            next,
        } = decoded;
        let next_pc = next.index();
        s.instruction_end = next;
        s.member_symbol = matches!(op, Opcode::MemberGet | Opcode::MemberSet)
            .then_some(SymbolId(instruction.operands[2]));
        #[cfg(feature = "execution-counts")]
        let admitted_opcode = op;
        let [a, mut b, mut c] = instruction.operands;
        let mut index_work = 0;
        if matches!(op, Opcode::IndexGet | Opcode::IndexSet) {
            let object = self
                .slots
                .read_vm(at(s.regs, if op == Opcode::IndexGet { b } else { a }))?;
            if object.tag() == ValueTag::Object
                && matches!(
                    self.heap.read_object(object)?.kind(),
                    ObjectKind::Class | ObjectKind::Instance | ObjectKind::Super
                )
            {
                let key = self
                    .slots
                    .read_vm(at(s.regs, if op == Opcode::IndexGet { c } else { b }))?;
                let bytes = if key.tag() == ValueTag::Object {
                    self.heap.read_object(key)?.len()
                } else {
                    0
                };
                index_work = self.type_checks.symbol_work(bytes);
                // A dynamic name uses the existing immutable symbol index.
                // Check its work before comparing text; register reads do
                // not re-evaluate the author's object or key expressions.
                if !m.admits(1, index_work + 1, 0) {
                    self.publish_body_frame(top, s);
                    return Ok(false);
                }
                let name = self
                    .type_checks
                    .symbol(self.program.package(), &self.heap, key)
                    .map_err(heap_fault)
                    .and_then(|name| name.ok_or(FaultKind::MissingKey));
                let name = match name {
                    Ok(name) => name,
                    Err(kind) => {
                        assert!(m.take(1, index_work + 1, 0));
                        instruction_admitted!(self, admitted_opcode);
                        self.collection_fault(s, kind)?;
                        self.publish_body_frame(top, s);
                        return Ok(true);
                    }
                };
                // Execute the ordinary member operation in this same
                // frame and PC, including reactive refresh and writes.
                op = if op == Opcode::IndexGet {
                    Opcode::MemberGet
                } else {
                    b = c;
                    Opcode::MemberSet
                };
                c = name.0;
            }
        }
        let mut plan = InstructionPlan::None;
        if op == Opcode::Return
            && step_cost!(self, Execute, self.fast_script_return(s, Reg(a), m))?
        {
            return Ok(true);
        }
        let (work, allocation) = if op == Opcode::Is
            && let Some((branch, accepted, work)) = self.indexed_text_test(s, Reg(b), m)
        {
            plan = InstructionPlan::TextMatch { branch, accepted };
            (work, 0)
        } else {
            match step_cost!(self, Cost, self.instruction_cost(s, op, a, b, c, &mut plan)) {
                Ok((work, allocation)) => (work + index_work, allocation),
                Err(error) => {
                    if !m.take(1, 1 + index_work, 0) {
                        self.publish_body_frame(top, s);
                        return Ok(false);
                    }
                    instruction_admitted!(self, admitted_opcode);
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
        let mut cost = (work, allocation);
        if matches!(op, Opcode::Call | Opcode::CallNoWait)
            && step_cost!(
                self,
                Execute,
                self.direct_native_leaf(s, Reg(a), DescriptorId(b), next, &plan, cost, m)
            )?
        {
            instruction_admitted!(self, admitted_opcode);
            execution_count!(self, BytecodeExecutions, 1);
            self.publish_body_frame(top, s);
            return Ok(true);
        }
        let refresh = if op == Opcode::MemberGet {
            let property = if matches!(plan, InstructionPlan::NamedRead(_)) {
                None
            } else if let InstructionPlan::ClassRead(target, property) = &plan {
                if self.heap.reactive_evaluating() {
                    cost.0 += target.work();
                    *property
                } else {
                    None
                }
            } else {
                let object = self.slots.read_vm(at(s.regs, b))?;
                if self.heap.is_property_ref(object)
                    && self.program.package().symbols[c as usize] == "value"
                {
                    let (property, _) = self.heap.property_ref(object)?;
                    Some(property)
                } else if self.heap.reactive_evaluating()
                    && matches!(
                        self.heap.read_object(object)?.kind(),
                        ObjectKind::Class | ObjectKind::Instance | ObjectKind::Super
                    )
                {
                    cost.0 += self.class_member_cost(object)?;
                    match self.class_read_plan(
                        object,
                        SymbolId(c),
                        s.member_symbol.map(|_| (s.code.function, s.pc)),
                    ) {
                        Ok((target, property)) => {
                            plan = InstructionPlan::ClassRead(target, property);
                            property
                        }
                        Err(kind) => {
                            self.collection_fault(s, kind)?;
                            self.publish_body_frame(top, s);
                            return Ok(true);
                        }
                    }
                } else {
                    None
                }
            };
            if let Some(property) = property {
                match self.reactive_read_plan(property, &mut cost) {
                    Ok(read) => read,
                    Err(error) => {
                        self.collection_fault(s, vm_fault(error))?;
                        self.publish_body_frame(top, s);
                        return Ok(true);
                    }
                }
            } else {
                None
            }
        } else {
            None
        };
        if !m.take(1, cost.0, cost.1) {
            // Dynamic class indexing resolved its symbol before the
            // final member operation's allocation admission.
            m.usage.work += index_work;
            self.publish_body_frame(top, s);
            return Ok(false);
        }
        if let Some(read) = refresh {
            instruction_admitted!(self, admitted_opcode);
            execution_count!(self, ReactiveSuspensions, 1);
            self.publish_body_frame(top, s);
            if let Err(error) = self.push_reactive_read(s, read) {
                self.collection_fault(s, vm_fault(error))?;
                self.publish_body_frame(top, s);
            }
            return Ok(true);
        }
        s.instruction = None;
        instruction_admitted!(self, admitted_opcode);
        execution_count!(self, BytecodeExecutions, 1);
        if let InstructionPlan::NamedRead(read) = &plan
            && step_cost!(
                self,
                Execute,
                self.direct_named_read(s, read, Reg(a), Reg(b), SymbolId(c), m)
            )?
        {
            self.publish_body_frame(top, s);
            return Ok(true);
        }
        let step = step_cost!(
            self,
            Execute,
            match plan {
                InstructionPlan::ClassRead(target, _) =>
                    self.execute_class_read(s, target, Reg(a), Pc(next_pc as u32)),
                InstructionPlan::Callee(callee) =>
                    self.execute_call(s, op, a, b, Pc(next_pc as u32), Some(callee)),
                InstructionPlan::NamedRead(read) =>
                    self.execute_named_read(s, read, Reg(a), Reg(b), SymbolId(c), m),
                InstructionPlan::Constant(load) =>
                    self.execute_constant(s, Reg(a), ConstId(b), load, next),
                InstructionPlan::StringLiteral(subject) => subject.and_then(|subject| {
                    let TypeDef::StringLiteral(text) = &self.program.package().types[c as usize]
                    else {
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
                InstructionPlan::None => self.execute(s, op, a, b, c, Pc(next_pc as u32)),
            }
        );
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
            || s.derived_bridge.is_some()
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
        let total_work = return_work + 1 + 12 + self.release_cost(4) + 2;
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
        if self.slots.read_vm(at(s.env, 3)).is_ok() {
            return Ok(false);
        }
        let Ok(value) = self.read(s.regs, reg) else {
            return Ok(false);
        };
        if self.check_type(return_type, value).is_err() {
            return Ok(false);
        }
        assert!(m.take(1, total_work, 0));
        instruction_admitted!(self, Opcode::Return);
        execution_count!(self, BytecodeExecutions, 1);
        #[cfg(feature = "execution-counts")]
        {
            self.execution_counts.step(&ScriptPhase::Exit {
                origin: s.pc,
                reason: ExitReason::Return,
                skip: None,
            });
            self.execution_counts.step(&ScriptPhase::ExitApply {
                origin: s.pc,
                reason: ExitReason::Return,
                handler: None,
            });
            self.execution_counts.step(&ScriptPhase::Release {
                reason: ExitReason::Return,
            });
        }
        self.put(parent_regs, dest_reg.0, value)?;
        part_cost!(
            self.step_costs,
            RootRelease,
            self.slots
                .release_windows_vm(&mut self.heap, [s.regs, s.env, s.args, s.bound])
        )?;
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
