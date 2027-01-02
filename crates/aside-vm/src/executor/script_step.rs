//! Only operations with resumable data return here after instruction dispatch.
use super::*;

impl Vm {
    pub(super) fn resume_script(
        &mut self,
        s: &mut ScriptFrame,
        m: &mut Meter,
    ) -> Result<bool, VmError> {
        let top = self.active.frames.data.len() - 1;
        // Keep short collection steps in the same local frame. Each step still
        // admits its own work. A reactive read can push a child and must yield.
        let result = loop {
            let progressed = match self.track_capacity_step(m, |vm, m| vm.resume_step(s, m)) {
                Ok(progressed) => progressed,
                Err(error) => break Err(error),
            };
            if !progressed
                || self.active.frames.data.len() != top + 1
                || self.active.blocked.is_some()
                || !matches!(
                    s.pending(),
                    Some(
                        Pending::Dictionary
                            | Pending::DictSpread(_)
                            | Pending::Literal { .. }
                            | Pending::Equality { .. }
                            | Pending::Spread(_)
                            | Pending::Builtin(_)
                            | Pending::Bulk(_)
                            | Pending::TextBuiltin(_)
                            | Pending::TextPush { .. }
                            | Pending::TextFinish { .. }
                            | Pending::Concat { .. }
                    )
                )
                || !m.next_short_step()
            {
                break Ok(progressed);
            }
        };
        // A callback publishes its parent before pushing a child. The local
        // copy no longer owns that continuation once the child is on top.
        if self.active.frames.data.len() == top + 1 {
            self.publish_script_frame(top, s);
        }
        result
    }

    fn resume_step(&mut self, s: &mut ScriptFrame, m: &mut Meter) -> Result<bool, VmError> {
        let traversal_before = self.heap.property_traversal_work();
        let progressed = match s.pending().unwrap() {
            Pending::Arguments(_) => unreachable!(),
            Pending::Exit {
                origin,
                reason,
                skip,
            } => self.resume_exit(s, origin, reason, skip, m)?,
            Pending::GeneratorCapture {
                part,
                index,
                created,
            } => self.generator_capture_step(s, part, index, created, m)?,
            Pending::GeneratorStart { action, call } => {
                self.generator_start_step(s, action, call, m)?
            }
            Pending::GeneratorRestore {
                part,
                index,
                resume,
            } => self.generator_restore_step(s, part, index, resume, m)?,
            Pending::Class(step) => self.class_step(s, step, m)?,
            Pending::Literal {
                dest,
                descriptor,
                index,
            } => self.literal_step(s, dest, descriptor, index, m)?,
            Pending::Constant(mut work) => {
                match self.constant_step(s.env, [1, 2], &mut work, m)? {
                    constants::ConstantStep::Blocked => false,
                    constants::ConstantStep::Pending => {
                        s.set_pending(Some(Pending::Constant(work)));
                        true
                    }
                    constants::ConstantStep::Ready(value) => {
                        match self.write(s.regs, work.dest, value) {
                            Ok(()) => {
                                self.finish_constant(s.env, [1, 2])?;
                                s.pc = s.instruction_end;
                                s.set_pending(None);
                            }
                            Err(kind) => self.collection_fault(s, kind)?,
                        }
                        true
                    }
                    constants::ConstantStep::Fault(kind) => {
                        self.collection_fault(s, kind)?;
                        true
                    }
                }
            }
            Pending::Spread(work) => self.spread_step(s, work, m)?,
            Pending::DictSpread(work) => self.dict_spread_step(s, work, m)?,
            Pending::KeyPath { index } => self.key_path_step(s, index, m)?,
            Pending::Dictionary => self.dict_step(s, m)?,
            Pending::PropertyInput { bytes, len } => self.property_input_step(s, bytes, len, m)?,
            Pending::HostMethod { object, dest } => self.host_method_step(s, object, dest, m)?,
            Pending::TextFinish { .. } => self.text_finish_step(s, m)?,
            Pending::TextPush {
                builder,
                input,
                offset,
            } => self.text_push_step(s, builder, input, offset, m)?,
            Pending::Builtin(_) => self.builtin_step(s, m)?,
            Pending::Search(work) => self.search_step(s, work, m)?,
            Pending::Predicate(work) => self.predicate_step(s, work, m)?,
            Pending::EntryFactory { call, waiting } => {
                self.entry_factory_step(s, call, waiting, m)?
            }
            Pending::Sort(work) => self.sort_step(s, work, m)?,
            Pending::Bulk(work) => self.bulk_step(s, work, m)?,
            Pending::TextBuiltin(work) => self.text_builtin_step(s, work, m)?,
            Pending::Concat {
                dest,
                left,
                right,
                offset,
            } => self.concat_step(s, dest, left, right, offset, m)?,
            Pending::Equality { dest, negated } => self.compare_values(s, dest, negated, m)?,
        };
        let traversal_delta = self
            .heap
            .property_traversal_work()
            .saturating_sub(traversal_before);
        let extra = traversal_delta.saturating_sub(m.take_pre_admitted_invalidation());
        m.charge_extra_work(extra);
        Ok(progressed)
    }

    fn resume_exit(
        &mut self,
        s: &mut ScriptFrame,
        origin: Option<Pc>,
        reason: ExitReason,
        skip: Option<RegionId>,
        m: &mut Meter,
    ) -> Result<bool, VmError> {
        let release = 1 + self.upvalue_work(s) + self.commit_work(s.ret);
        let function = &self.program.package().functions[s.code.function.index()];
        let regions = function.regions.len() as u64;
        let Some(origin) =
            origin.filter(|_| regions != 0 || matches!(reason, ExitReason::Leave(_)))
        else {
            if !m.take(0, release, 0) {
                return Ok(false);
            }
            return self.finish_exit(s, reason);
        };
        let scan = regions * (if skip.is_some() { 32 } else { 8 }) + 1;
        if !m.take(0, scan, 0) {
            return Ok(false);
        }
        let destination = match reason {
            ExitReason::Throw(_) => None,
            ExitReason::Return | ExitReason::GeneratorClose { .. } => {
                Some(CleanupDestination::Return)
            }
            ExitReason::Leave(target) => Some(CleanupDestination::Leave(target)),
        };
        let handler = unwind_target(function, origin, skip, destination);
        let superseded = self.superseded_unwind(s, origin, reason, handler);
        let (extra, bytes) = if superseded.is_some() && matches!(reason, ExitReason::Throw(_)) {
            (self.program_lookup_work(), crate::fault::FAULT_NODE_BYTES)
        } else if handler.is_none()
            && superseded.is_none()
            && !matches!(reason, ExitReason::Leave(_))
        {
            (release, 0)
        } else {
            (0, 0)
        };
        let apply = 2 * self.active.caught.data.len() as u64 + 12 + extra;
        if !m.take(0, apply, bytes) {
            m.usage.required_work += scan;
            return Ok(false);
        }
        if scan + apply >= 32 {
            m.clock_steps = 0;
        }
        self.exit_step(s, origin, reason, handler, superseded)
    }

    pub(super) fn finish_exit(
        &mut self,
        s: &mut ScriptFrame,
        reason: ExitReason,
    ) -> Result<bool, VmError> {
        let value = self.value(s.env, 1)?;
        let (cause, error) = match reason {
            ExitReason::Throw(seed) => (Some(self.value(s.env, 2)?), Some(seed)),
            _ => (None, None),
        };
        self.complete_script(s, value, cause, error)
    }

    pub(super) fn instruction_cost(
        &self,
        s: &ScriptFrame,
        op: Opcode,
        _a: u32,
        b: u32,
        c: u32,
        plan: &mut Option<constants::ConstantLoad>,
    ) -> Result<(u64, u64, u64), VmError> {
        let f = &self.program.package().functions[s.code.function.index()];
        Ok(match op {
            Opcode::LoadConst => {
                let load = self.plan_constant(ConstId(b));
                let bytes = load.allocation_bytes(&self.heap);
                *plan = Some(load);
                (1, bytes, 0)
            }
            Opcode::CellWrite => {
                let cell = self.value(s.regs, _a)?;
                let contract = self.heap.cell_info(cell)?.contract;
                let inv = self.heap.reactive_invalidation_work(cell, Some(0))?;
                (
                    1 + contract.type_id.map_or(0, |ty| self.type_checks.extra(ty)),
                    0,
                    inv,
                )
            }
            Opcode::Await => {
                let cost = self
                    .heap
                    .host_await(self.value(s.regs, b)?)
                    .map(|id| self.native_push_cost(id, 1))
                    .unwrap_or((1, 0));
                (
                    cost.0
                        + self.active.unwinds.data.len() as u64
                        + if c == 0 {
                            0
                        } else {
                            s.regs.len.saturating_sub(c) as u64
                        }
                        + 1,
                    cost.1,
                    0,
                )
            }
            Opcode::GeneratorReady => {
                let (w, a) = generators::creation_cost();
                (w, a, 0)
            }
            Opcode::CellNew => (1 + self.upvalue_work(s), crate::cell::CELL_BYTES, 0),
            Opcode::CloseUpvalues => (1 + self.upvalue_work(s), 0, 0),
            Opcode::MakeClosure => {
                let Descriptor::Closure { function, captures } =
                    &self.functions.descriptors(s.code.function.index())[b as usize]
                else {
                    unreachable!()
                };
                if matches!(
                    self.program.package().functions[function.index()].kind,
                    FunctionKind::Native(_)
                ) {
                    (self.native_values.data.len().ilog2() as u64 + 2, 0, 0)
                } else {
                    (
                        captures.len() as u64 + 1,
                        Values::allocation_bytes(captures.len() as u64 + 1),
                        0,
                    )
                }
            }
            Opcode::MakeConstArray | Opcode::MakeConstTable => {
                (1, self.heap.object_allocation_bytes(1), 0)
            }
            Opcode::MakeTuple | Opcode::MakeArray => {
                let Descriptor::Sequence(window, item) =
                    self.functions.descriptors(s.code.function.index())[b as usize]
                else {
                    unreachable!()
                };
                // A verified window never spans more than 255 registers.
                let count = u64::from(window.len);
                let check = item.map_or(0, |ty| 1 + self.type_checks.extra(ty));
                (1 + count * (1 + check), Values::allocation_bytes(count), 0)
            }
            Opcode::Throw | Opcode::Rethrow => (
                f.regions.len() as u64 + self.active.caught.data.len() as u64 + 3,
                0,
                0,
            ),
            Opcode::EndFinally => (1, 0, 0),
            Opcode::GlobalRead | Opcode::GlobalInit | Opcode::GlobalWrite => {
                let Descriptor::Global { module, global } =
                    self.functions.descriptors(s.code.function.index())[b as usize]
                else {
                    unreachable!()
                };
                let binding = self.program.global_binding(module, global)?;
                let extra = if op == Opcode::GlobalRead || binding.imported {
                    0
                } else {
                    self.type_checks.extra(binding.ty)
                };
                let inv = if op == Opcode::GlobalRead || binding.imported {
                    0
                } else {
                    let cell = self.globals[binding.offset as usize];
                    self.heap.reactive_invalidation_work(cell, Some(0))?
                };
                (1 + extra, 0, inv)
            }
            Opcode::MakeClass => (24, Values::allocation_bytes(9), 0),
            Opcode::SuperRef => (4, Values::allocation_bytes(2), 0),
            Opcode::PropertyRef => {
                let object = self.value(s.regs, b)?;
                let (key, fields) =
                    match self.functions.descriptors(s.code.function.index())[c as usize] {
                        Descriptor::Property { key, .. } => (key, 4),
                        Descriptor::NumericProperty { key, .. } => (key, 6),
                        _ => unreachable!(),
                    };
                if object.tag() == ValueTag::Object
                    && matches!(
                        self.heap.read_object(object)?.kind(),
                        ObjectKind::Instance | ObjectKind::Super
                    )
                {
                    let key = self.value(s.regs, key.operand())?;
                    let bytes = if key.tag() == ValueTag::Object {
                        self.heap.read_object(key)?.len()
                    } else {
                        0
                    };
                    (
                        self.type_checks.symbol_work(bytes) + self.class_member_cost(object)?,
                        Values::allocation_bytes(fields),
                        0,
                    )
                } else {
                    (1, Values::allocation_bytes(fields), 0)
                }
            }
            Opcode::ArgsNew => (1, 0, 0),
            Opcode::IterNext => {
                let next = self
                    .read(s.regs, Reg(b as u8))
                    .ok()
                    .and_then(|v| self.heap.get_field(v, 1).ok())
                    .and_then(|v| self.heap.as_int(v))
                    .and_then(|n| n.checked_add(1));
                let extra = usize::from(next.is_some_and(|n| Value::try_int(n).is_none()));
                (
                    4,
                    Values::allocation_bytes(2) + self.heap.object_allocation_bytes(1 + extra),
                    0,
                )
            }
            Opcode::IterInit | Opcode::MakeRange | Opcode::MakeRangeInclusive => {
                let growth = if op == Opcode::IterInit {
                    self.heap.observation_growth(self.value(s.regs, b)?, None)?
                } else {
                    0
                };
                (4, Values::allocation_bytes(3) + growth, 0)
            }
            Opcode::ChildrenPush | Opcode::ArrayPush => {
                let array = self.value(s.regs, _a)?;
                let value = self.value(s.regs, b)?;
                let will_push = op == Opcode::ArrayPush || !value.same_bits(Value::NULL);
                let inv = if will_push {
                    self.heap.reactive_invalidation_work(array, None)?
                } else {
                    0
                };
                (
                    1 + self.heap.array_item_work(array)?,
                    if will_push {
                        self.heap.append_growth(array, 1)?
                    } else {
                        0
                    },
                    inv,
                )
            }
            Opcode::ArgsPush | Opcode::ArgsNamed => {
                let packed = self.value(s.regs, _a)?;
                self.heap.packed_array_len(packed)?;
                (2, self.heap.append_growth(packed, 2)?, 0)
            }
            _ => (1, 0, 0),
        })
    }
}
