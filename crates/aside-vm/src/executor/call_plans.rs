//! One admission and publication point for script Call and CallNoWait.
use super::*;

pub(super) enum InstructionPlan {
    None,
    Constant(constants::ConstantLoad),
    StringLiteral(Result<Option<Value>, FaultKind>),
    TextMatch { branch: Pc, accepted: bool },
}

#[derive(Clone, Copy)]
enum Target {
    Function(FunctionId, Option<Value>, Option<Value>),
    Native(NativeId),
    Class(Value),
    Builtin(Value),
}

impl Vm {
    #[inline(always)]
    fn call_target(&self, caller: &ScriptFrame, target: CallTarget) -> Result<Target, FaultKind> {
        match target {
            CallTarget::Native(native) => Ok(Target::Native(native)),
            CallTarget::Function(id) => Ok(Target::Function(id, None, None)),
            CallTarget::Register(reg) => self.dynamic_target(self.read(caller.regs, reg)?),
        }
    }

    #[inline(always)]
    fn dynamic_target(&self, value: Value) -> Result<Target, FaultKind> {
        let object = self.heap.read_object(value).map_err(|_| FaultKind::Type)?;
        match object.kind() {
            ObjectKind::Class => return Ok(Target::Class(value)),
            ObjectKind::BoundBuiltin => return Ok(Target::Builtin(value)),
            _ => {}
        }
        let read = self
            .read_callee_from(value, object)
            .map_err(|error| match error {
                VmError::Heap(HeapError::ConstructionFailed) => FaultKind::ConstructionFailed,
                _ => FaultKind::Type,
            })?;
        let f = &self.program.package().functions[read.function.index()];
        let receiver = if matches!(f.kind, FunctionKind::Native(_)) {
            self.callable_receiver_from(value, read.target)
                .map_err(vm_fault)?
        } else {
            read.script_receiver
        };
        Ok(Target::Function(read.function, Some(value), receiver))
    }

    #[inline(never)]
    pub(super) fn call_step(
        &mut self,
        caller: &mut ScriptFrame,
        meter: &mut Meter,
        op: Opcode,
    ) -> Result<bool, VmError> {
        let top = self.active.frames.data.len() - 1;
        let before = meter.usage.instructions;
        match self.execute_call(caller, meter, op) {
            Ok(true) => {
                self.publish_body_frame(top, caller);
                Ok(true)
            }
            Err(kind) if meter.usage.instructions != before || meter.take(1, 1, 0) => {
                caller.instruction = None;
                self.collection_fault(caller, kind)?;
                self.publish_script_frame(top, caller);
                Ok(true)
            }
            Ok(false) | Err(_) => {
                self.publish_script_cursor(top, caller);
                Ok(false)
            }
        }
    }

    #[inline(always)]
    fn execute_call(
        &mut self,
        s: &mut ScriptFrame,
        m: &mut Meter,
        op: Opcode,
    ) -> Result<bool, FaultKind> {
        let [dest, index, _] = s.instruction.expect("fetched call").operands;
        let dest = Reg(dest);
        let descriptor = DescriptorId(index);
        let code = &self.program.package().functions[s.code.function.index()];
        let Descriptor::Call(call) = &code.descriptors[descriptor.index()] else {
            unreachable!()
        };
        let count = match call.arguments {
            Arguments::Window(window) => window.len,
            Arguments::Packed(reg) => {
                let packed = self.read(s.regs, reg)?;
                self.heap.packed_array_len(packed).map_err(heap_fault)? / 2
            }
        };
        let source = if let Some(contract) = call.contract {
            let TypeDef::Function { parameters, .. } =
                &self.program.package().types[contract.index()]
            else {
                unreachable!()
            };
            match (count as usize).cmp(&parameters.len()) {
                std::cmp::Ordering::Less => return Err(FaultKind::MissingArgument),
                std::cmp::Ordering::Greater => return Err(FaultKind::UnknownArgument),
                std::cmp::Ordering::Equal => {}
            }
            ArgSource::CheckedCaller {
                frame: s.id,
                descriptor,
                contract,
            }
        } else {
            ArgSource::Caller {
                frame: s.id,
                descriptor,
            }
        };
        let target = self.call_target(s, call.target)?;
        let native = match target {
            Target::Native(native) => Some((native, None)),
            Target::Function(function, _, receiver) => {
                let f = &self.program.package().functions[function.index()];
                if let FunctionKind::Native(native) = f.kind {
                    Some((native, receiver))
                } else {
                    None
                }
            }
            _ => None,
        };
        let (work, bytes) = if let Some((id, receiver)) = native {
            let fixed = receiver.is_none()
                && self
                    .program
                    .native_call_plan(s.code.function, descriptor)
                    .is_some();
            let (work, bytes) = self.native_push_cost(id, if fixed { 0 } else { count });
            let cost = (
                work + 2 * self.program.native_call_lookup_work()
                    + self.active.unwinds.data.len() as u64
                    + 1,
                bytes,
            );
            if self
                .direct_native_leaf(
                    s,
                    dest,
                    descriptor,
                    s.instruction_end,
                    id,
                    receiver,
                    cost,
                    m,
                )
                .map_err(vm_fault)?
            {
                return Ok(true);
            }
            cost
        } else {
            match target {
                Target::Function(function, closure, receiver) => {
                    let mut cost = self.script_push_cost(function, count);
                    if let Some(value) = closure
                        && receiver.is_some()
                        && self.init_symbol
                            == Some(self.program.package().functions[function.index()].name)
                    {
                        let extra = self.initializer_cost(value).map_err(vm_fault)?;
                        cost.0 += extra.0;
                        cost.1 += extra.1;
                    }
                    (cost.0 + self.active.unwinds.data.len() as u64, cost.1)
                }
                Target::Class(class) => {
                    let fields = self.class_field_count(class).map_err(heap_fault)?;
                    (
                        24,
                        Values::allocation_bytes(
                            u64::from(crate::class::INSTANCE_HEADER_LEN) + u64::from(fields),
                        ),
                    )
                }
                Target::Builtin(_) => (1, 0),
                Target::Native(_) => unreachable!(),
            }
        };
        if !m.take(1, work, bytes) {
            return Ok(false);
        }
        s.instruction = None;
        let ret = ReturnTo::Register {
            frame: s.id,
            reg: dest,
            call: s.pc,
        };
        let context = if op == Opcode::CallNoWait
            || self.active.unwinds.data.iter().any(|u| u.frame == s.id)
        {
            inherit(s.context, Context::NoWait)
        } else {
            s.context
        };
        match target {
            Target::Function(function, closure, receiver) => self
                .push_script_with_receiver(
                    function,
                    closure,
                    source,
                    count,
                    context,
                    s.effects,
                    ret,
                    Some(receiver),
                )
                .map_err(vm_fault)?,
            Target::Native(native) => {
                let site = NativeSite {
                    module: s.module,
                    context,
                    effects: s.effects,
                    location: self.loc(s.code, s.pc),
                    ret,
                };
                self.push_native(native, source, count, site)
                    .map_err(vm_fault)?;
            }
            Target::Class(class) => {
                self.start_construct(s, class, dest, descriptor, count)?;
                return Ok(true);
            }
            Target::Builtin(value) => {
                self.start_builtin(s, value, descriptor, dest, count)?;
                return Ok(true);
            }
        }
        s.pc = s.instruction_end;
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
