//! One admission and publication point for all call instructions.
use super::*;

pub(super) enum InstructionPlan {
    None,
    Constant(constants::ConstantLoad),
    StringLiteral(Result<Option<Value>, FaultKind>),
}

#[derive(Clone, Copy)]
enum Target {
    Function(FunctionId, Option<Value>, Option<Value>),
    Native(NativeId, Option<Value>),
    Class(Value),
    Builtin(Value),
}

/// Argument address and receiver are valid only during this call admission.
#[derive(Clone, Copy)]
pub(super) struct ScriptCall {
    pub receiver: Option<Value>,
    pub window: Option<(u32, bool)>,
}

// Weak cache. The callable on the guest stack owns the immutable closure
// and receiver. A collected callable cannot match its replacement's generation.
const SITES: usize = 64;
#[derive(Clone, Copy)]
struct Site {
    caller: FunctionId,
    pc: Pc,
    callable: Value,
    function: FunctionId,
    receiver: Option<Value>,
}

pub(super) struct CallSites([std::cell::Cell<Option<Site>>; SITES]);

impl Default for CallSites {
    fn default() -> Self {
        Self(std::array::from_fn(|_| std::cell::Cell::new(None)))
    }
}

impl Vm {
    #[inline(always)]
    fn call_target(
        &self,
        caller: &ScriptFrame,
        target: CallTarget,
        op: Opcode,
    ) -> Result<Target, FaultKind> {
        match target {
            CallTarget::Native(native) => Ok(Target::Native(native, None)),
            CallTarget::Function(id) => {
                Ok(match self.program.package().functions[id.index()].kind {
                    FunctionKind::Native(native) => Target::Native(native, None),
                    _ => Target::Function(id, None, None),
                })
            }
            CallTarget::Register(reg) => {
                let value = self.read(caller.regs, reg)?;
                let site =
                    (op == Opcode::CallMethodIC).then_some((caller.code.function, caller.pc));
                self.dynamic_target(value, site)
            }
        }
    }

    #[inline(always)]
    fn dynamic_target(
        &self,
        value: Value,
        site: Option<(FunctionId, Pc)>,
    ) -> Result<Target, FaultKind> {
        let object = self.heap.read_object(value).map_err(|_| FaultKind::Type)?;
        match object.kind() {
            ObjectKind::Class => return Ok(Target::Class(value)),
            ObjectKind::BoundBuiltin => return Ok(Target::Builtin(value)),
            _ => {}
        }
        let site = site
            .filter(|_| matches!(object.kind(), ObjectKind::Closure | ObjectKind::BoundScript))
            .map(|(caller, pc)| {
                let index = member_hints::slot::<SITES>(caller, pc, value.object_key().unwrap());
                (caller, pc, &self.call_sites.0[index])
            });
        if let Some((caller, pc, slot)) = site
            && let Some(hit) = slot.get()
            && hit.caller == caller
            && hit.pc == pc
            && value.same_bits(hit.callable)
        {
            if let Some(receiver) = hit.receiver {
                self.class_alive(receiver)?;
            }
            return Ok(Target::Function(hit.function, Some(value), hit.receiver));
        }
        let read = self
            .read_callee_from(value, object)
            .map_err(|error| match error {
                VmError::Heap(HeapError::ConstructionFailed) => FaultKind::ConstructionFailed,
                _ => FaultKind::Type,
            })?;
        let f = &self.program.package().functions[read.function.index()];
        if let FunctionKind::Native(native) = f.kind {
            let receiver = self
                .callable_receiver_from(value, read.target)
                .map_err(vm_fault)?;
            return Ok(Target::Native(native, receiver));
        }
        if let Some((caller, pc, slot)) = site {
            slot.set(Some(Site {
                caller,
                pc,
                callable: value,
                function: read.function,
                receiver: read.script_receiver,
            }));
        }
        Ok(Target::Function(
            read.function,
            Some(value),
            read.script_receiver,
        ))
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
        let dest = Reg(dest as u8);
        let descriptor = DescriptorId(index);
        let Descriptor::Call(call) =
            &self.functions.descriptors(s.code.function.index())[descriptor.index()]
        else {
            unreachable!()
        };
        let (count, contract) = match (op, call.arguments) {
            (Opcode::CallFast, Arguments::Window(w)) => (w.len, None),
            (_, Arguments::Window(w)) => (w.len, call.contract),
            (_, Arguments::Packed(reg)) => {
                let packed = self.read(s.regs, reg)?;
                (
                    self.heap.packed_array_len(packed).map_err(heap_fault)? / 2,
                    call.contract,
                )
            }
        };
        let source = if let Some(contract) = contract {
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
        let target = self.call_target(s, call.target, op)?;
        let mut positional = None;
        let (work, bytes) = match target {
            Target::Native(id, receiver) => {
                let p = self.program.package();
                let signature = &p.signatures[p.natives[id.index()].signature.index()];
                let start = u32::from(receiver.is_some());
                if contract.is_none()
                    && call.names.is_empty()
                    && let Arguments::Window(window) = call.arguments
                    && signature.rest.is_none()
                    && signature.property_bag_tail.is_none()
                    && count as usize + start as usize == signature.parameters.len()
                {
                    positional = Some((s.regs.base + window.start.operand(), start));
                }
                let bind = if positional.is_some() {
                    (u64::from(count) + u64::from(start))
                        * (3 + self
                            .type_checks
                            .argument_extra(p.natives[id.index()].signature))
                } else {
                    0
                };
                let (work, bytes) =
                    self.native_push_cost(id, if positional.is_some() { 0 } else { count });
                (
                    work + self.active.unwinds.data.len() as u64 + 1 + bind,
                    bytes,
                )
            }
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
                (24, Values::allocation_bytes(u64::from(fields)))
            }
            Target::Builtin(value) => {
                return self.start_builtin(s, value, descriptor, dest, count, m);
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
                    Some(ScriptCall {
                        receiver,
                        window: self.argument_window(
                            op,
                            call,
                            s.regs.base,
                            function,
                            receiver.is_some(),
                        ),
                    }),
                )
                .map_err(vm_fault)?,
            Target::Native(native, receiver) => {
                let site = NativeSite {
                    module: s.module,
                    context,
                    effects: s.effects,
                    location: self.loc(s.code, s.pc),
                    ret,
                };
                self.push_native_bound(native, source, count, site, receiver, positional)
                    .map_err(vm_fault)?;
            }
            Target::Class(class) => {
                self.start_construct(s, class, dest, descriptor, count)?;
                return Ok(true);
            }
            Target::Builtin(_) => unreachable!(),
        }
        s.pc = s.instruction_end;
        Ok(true)
    }
}
