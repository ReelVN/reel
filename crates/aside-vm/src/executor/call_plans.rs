//! One admission and publication point for all call instructions.
use super::*;

#[derive(Clone, Copy)]
enum Target {
    Function(FunctionId, Option<Value>, Option<Value>),
    Native(NativeId, Option<Value>),
    Class(Value),
    Builtin(Value),
    DirectBuiltin(Value, Builtin),
}

struct ResolvedCall {
    target: Target,
    extra_work: u64,
    extra_bytes: u64,
    observe: Option<(Value, Option<u32>)>,
    deferred_bind: Option<([Value; 3], Option<Value>)>,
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
        &mut self,
        caller: &ScriptFrame,
        target: CallTarget,
        op: Opcode,
        meter: &mut Meter,
    ) -> Result<Option<ResolvedCall>, FaultKind> {
        let plain = |target| ResolvedCall {
            target,
            extra_work: 0,
            extra_bytes: 0,
            observe: None,
            deferred_bind: None,
        };
        match target {
            CallTarget::Native(native) => Ok(plain(Target::Native(native, None))),
            CallTarget::Function(id) => Ok(plain(
                match self.program.package().functions[id.index()].kind {
                    FunctionKind::Native(native) => Target::Native(native, None),
                    _ => Target::Function(id, None, None),
                },
            )),
            CallTarget::Register(reg) => {
                let value = self.read(caller.regs, reg)?;
                let site =
                    (op == Opcode::CallMethodIC).then_some((caller.code.function, caller.pc));
                Ok(plain(self.dynamic_target(value, site)?))
            }
            CallTarget::Member { receiver, name } => {
                return self.member_target(caller, receiver, name, meter);
            }
        }
        .map(Some)
    }

    #[inline(always)]
    fn member_target(
        &mut self,
        caller: &ScriptFrame,
        receiver_reg: Reg,
        symbol: SymbolId,
        meter: &mut Meter,
    ) -> Result<Option<ResolvedCall>, FaultKind> {
        let object = self.read(caller.regs, receiver_reg)?;
        if object.tag() != ValueTag::Object {
            return Err(FaultKind::Type);
        }
        let read = self.heap.read_object(object).map_err(heap_fault)?;
        let kind = read.kind();
        let name = self.program.package().symbols[symbol.index()].as_str();
        match kind {
            ObjectKind::Instance | ObjectKind::Class | ObjectKind::Super => {
                let (target, property) = self.class_read_from(object, read, symbol)?;
                let mut extra_work = target.work();
                if self.heap.reactive_evaluating() {
                    extra_work += target.work();
                }
                match target.storage() {
                    classes::FieldStorage::Method(values) => {
                        let [closure, receiver_val, _owner] = values;
                        let function = self.closure_function(closure).map_err(vm_fault)?;
                        let f = &self.program.package().functions[function.index()];
                        let script_receiver =
                            (!receiver_val.same_bits(Value::NULL)).then_some(receiver_val);
                        let needs_bound =
                            self.init_symbol == Some(f.name) || self.program.uses_super(function);
                        if needs_bound {
                            if caller.effects.0 & Effects::ALLOCATE == 0 {
                                return Err(FaultKind::Effect);
                            }
                            let cached = self.cached_script(values);
                            let extra_bytes = if cached.is_none() {
                                Values::allocation_bytes(3)
                            } else {
                                0
                            };
                            Ok(ResolvedCall {
                                target: Target::Function(function, cached, script_receiver),
                                extra_work,
                                extra_bytes,
                                observe: None,
                                deferred_bind: Some((values, cached)),
                            })
                        } else {
                            Ok(ResolvedCall {
                                target: Target::Function(function, Some(closure), script_receiver),
                                extra_work,
                                extra_bytes: 0,
                                observe: None,
                                deferred_bind: None,
                            })
                        }
                    }
                    classes::FieldStorage::InstanceField {
                        instance, offset, ..
                    } => {
                        let value = self
                            .heap
                            .peek_instance_field(instance, offset)
                            .map_err(heap_fault)?
                            .ok_or(FaultKind::UninitializedField)?;
                        let observe = property.map(|p| (p.host, Some(p.field)));
                        let extra_bytes = match observe {
                            Some((host, field)) => self
                                .heap
                                .observation_growth(host, field)
                                .map_err(heap_fault)?,
                            None => 0,
                        };
                        Ok(ResolvedCall {
                            target: self.dynamic_target(value, None)?,
                            extra_work,
                            extra_bytes,
                            observe,
                            deferred_bind: None,
                        })
                    }
                    classes::FieldStorage::StaticCell(cell) => {
                        let value = self
                            .heap
                            .peek_cell_value(cell)
                            .map_err(heap_fault)?
                            .ok_or(FaultKind::UninitializedField)?;
                        let observe = property.map(|p| (p.host, Some(p.field)));
                        let extra_bytes = match observe {
                            Some((host, field)) => self
                                .heap
                                .observation_growth(host, field)
                                .map_err(heap_fault)?,
                            None => 0,
                        };
                        Ok(ResolvedCall {
                            target: self.dynamic_target(value, None)?,
                            extra_work,
                            extra_bytes,
                            observe,
                            deferred_bind: None,
                        })
                    }
                }
            }
            ObjectKind::Host => {
                let work = (name.len() as u64).div_ceil(32);
                let mut retired = false;
                let field = match read.host_fields() {
                    Ok(fields) => {
                        let fields_read = self.heap.dict_read(fields).map_err(heap_fault)?;
                        let version = fields_read.structure_version();
                        let hint = self.member_hints.probe(
                            caller.code.function,
                            caller.pc,
                            fields,
                            version,
                        );
                        let (found, hit) = fields_read
                            .named_field_hinted(name, hint)
                            .map_err(heap_fault)?;
                        if !hit {
                            let entry = found.map_or(fields_read.len(), |(f, _)| f);
                            self.member_hints.remember(
                                caller.code.function,
                                caller.pc,
                                entry,
                                fields,
                                version,
                            );
                        }
                        found
                    }
                    Err(HeapError::RetiredHost) => {
                        retired = true;
                        None
                    }
                    Err(e) => return Err(heap_fault(e)),
                };
                if let Some((field, value)) = field {
                    let extra_bytes = self
                        .heap
                        .observation_growth(object, Some(field))
                        .map_err(heap_fault)?;
                    Ok(ResolvedCall {
                        target: self.dynamic_target(value, None)?,
                        extra_work: work,
                        extra_bytes,
                        observe: Some((object, Some(field))),
                        deferred_bind: None,
                    })
                } else {
                    let lookup = work + self.heap.host_method_work(object).map_err(heap_fault)?;
                    let Some(function) = self
                        .heap
                        .shared_host_method(object, symbol)
                        .map_err(heap_fault)?
                    else {
                        return Err(if retired {
                            FaultKind::InvalidState
                        } else {
                            FaultKind::MissingKey
                        });
                    };
                    self.validate_native_receiver(object, function)
                        .map_err(vm_fault)?;
                    let FunctionKind::Native(native) =
                        self.program.package().functions[function.index()].kind
                    else {
                        return Err(FaultKind::Type);
                    };
                    Ok(ResolvedCall {
                        target: Target::Native(native, Some(object)),
                        extra_work: lookup,
                        extra_bytes: 0,
                        observe: None,
                        deferred_bind: None,
                    })
                }
            }
            ObjectKind::Dict => {
                let work = (name.len() / 32) as u64;
                let version = read.info().structure_version;
                let hint =
                    self.member_hints
                        .probe(caller.code.function, caller.pc, object, version);
                if let Some((position, current, hit, probe_work)) =
                    self.heap
                        .dict_point(read, Value::NULL, Some(name), hint, false)
                {
                    if !hit {
                        self.member_hints.remember(
                            caller.code.function,
                            caller.pc,
                            position,
                            object,
                            version,
                        );
                    }
                    let extra_work = work.saturating_add(probe_work);
                    if let Some(value) = current {
                        return Ok(Some(ResolvedCall {
                            target: self.dynamic_target(value, None)?,
                            extra_work,
                            extra_bytes: 0,
                            observe: None,
                            deferred_bind: None,
                        }));
                    }
                    let method =
                        Builtin::lookup(ObjectKind::Dict, name).ok_or(FaultKind::MissingKey)?;
                    return Ok(Some(ResolvedCall {
                        target: Target::DirectBuiltin(object, method),
                        extra_work,
                        extra_bytes: 0,
                        observe: None,
                        deferred_bind: None,
                    }));
                }
                let dict_read = self.heap.dict_read(object).map_err(heap_fault)?;
                if let Some((field, value)) = dict_read.named_field(name).map_err(heap_fault)? {
                    let observed_field =
                        self.heap.model_field(object, field).map_err(heap_fault)?;
                    let extra_bytes = self
                        .heap
                        .observation_growth(object, Some(observed_field))
                        .map_err(heap_fault)?;
                    Ok(ResolvedCall {
                        target: self.dynamic_target(value, None)?,
                        extra_work: work,
                        extra_bytes,
                        observe: Some((object, Some(observed_field))),
                        deferred_bind: None,
                    })
                } else {
                    let method =
                        Builtin::lookup(ObjectKind::Dict, name).ok_or(FaultKind::MissingKey)?;
                    Ok(ResolvedCall {
                        target: Target::DirectBuiltin(object, method),
                        extra_work: work,
                        extra_bytes: 0,
                        observe: None,
                        deferred_bind: None,
                    })
                }
            }
            ObjectKind::Array
            | ObjectKind::Tuple
            | ObjectKind::String
            | ObjectKind::Generator
            | ObjectKind::Bytes => {
                let method = Builtin::lookup(kind, name).ok_or(FaultKind::MissingKey)?;
                Ok(ResolvedCall {
                    target: Target::DirectBuiltin(object, method),
                    extra_work: 0,
                    extra_bytes: 0,
                    observe: None,
                    deferred_bind: None,
                })
            }
            ObjectKind::PropertyRef => {
                if name != "value" {
                    return Err(FaultKind::MissingKey);
                }
                let (property, _) = self.heap.property_ref(object).map_err(heap_fault)?;
                let value = self.heap.host_property(property).map_err(heap_fault)?;
                let value = self
                    .heap
                    .map_property_value(object, value)
                    .map_err(heap_fault)?;
                let extra_bytes = self
                    .heap
                    .observation_growth(property.host, Some(property.field))
                    .map_err(heap_fault)?;
                Ok(ResolvedCall {
                    target: self.dynamic_target(value, None)?,
                    extra_work: 1,
                    extra_bytes,
                    observe: Some((property.host, Some(property.field))),
                    deferred_bind: None,
                })
            }
            ObjectKind::FaultEnvelope
            | ObjectKind::FaultStack
            | ObjectKind::FaultCause
            | ObjectKind::CoreError => {
                // The thrown payload and a cause's value can be callable.
                // Use the same field projection as an ordinary member read.
                let (work, bytes) = self
                    .heap
                    .fault_member_cost(object, name)
                    .map_err(heap_fault)?;
                if !meter.admits(1, work, bytes) {
                    return Ok(None);
                }
                let target = self
                    .heap
                    .fault_member(object, name)
                    .map_err(heap_fault)
                    .and_then(|value| value.ok_or(FaultKind::MissingKey))
                    .and_then(|value| self.dynamic_target(value, None));
                match target {
                    Ok(target) => Ok(ResolvedCall {
                        target,
                        extra_work: work,
                        extra_bytes: bytes,
                        observe: None,
                        deferred_bind: None,
                    }),
                    Err(kind) => {
                        meter.take(1, work, bytes);
                        Err(kind)
                    }
                }
            }
            _ => Err(FaultKind::Type),
        }
        .map(Some)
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
        dest: Reg,
        descriptor: DescriptorId,
    ) -> Result<bool, VmError> {
        let top = self.active.frames.data.len() - 1;
        let before = meter.usage.instructions;
        match self.execute_call(caller, meter, op, dest, descriptor) {
            Ok(true) => {
                self.publish_body_frame(top, caller);
                Ok(true)
            }
            Err(kind) if meter.usage.instructions != before || meter.take(1, 1, 0) => {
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
        dest: Reg,
        descriptor: DescriptorId,
    ) -> Result<bool, FaultKind> {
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
        let Some(resolved) = self.call_target(s, call.target, op, m)? else {
            return Ok(false);
        };
        let Descriptor::Call(call) =
            &self.functions.descriptors(s.code.function.index())[descriptor.index()]
        else {
            unreachable!()
        };
        let target = resolved.target;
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
                    work + resolved.extra_work + self.active.unwinds.data.len() as u64 + 1 + bind,
                    bytes + resolved.extra_bytes,
                )
            }
            Target::Function(function, closure, receiver) => {
                let mut cost = self.script_push_cost(function, count);
                if let Some(recv) = receiver
                    && self.init_symbol
                        == Some(self.program.package().functions[function.index()].name)
                {
                    if let Some(value) = closure {
                        let extra = self.initializer_cost(value).map_err(vm_fault)?;
                        cost.0 += extra.0;
                        cost.1 += extra.1;
                    } else if resolved.deferred_bind.is_some() {
                        let calls = self.heap.instance_initializers(recv).map_err(heap_fault)?;
                        if !calls.same_bits(Value::NULL) {
                            let len = u64::from(self.heap.info(calls).map_err(heap_fault)?.len);
                            cost.0 += len + 3;
                            cost.1 += self.heap.append_growth(calls, 1).map_err(heap_fault)?;
                        }
                    }
                }
                (
                    cost.0 + resolved.extra_work + self.active.unwinds.data.len() as u64,
                    cost.1 + resolved.extra_bytes,
                )
            }
            Target::Class(class) => {
                let fields = self.class_field_count(class).map_err(heap_fault)?;
                (
                    24 + resolved.extra_work,
                    Values::allocation_bytes(u64::from(fields)) + resolved.extra_bytes,
                )
            }
            Target::Builtin(value) => {
                if let Some((host, field)) = resolved.observe {
                    if !m.admits(1, 1 + resolved.extra_work, resolved.extra_bytes) {
                        return Ok(false);
                    }
                    let started = self.start_builtin(s, value, descriptor, dest, count, m)?;
                    if started {
                        self.heap.observe_read(host, field).map_err(heap_fault)?;
                    }
                    return Ok(started);
                }
                return self.start_builtin(s, value, descriptor, dest, count, m);
            }
            Target::DirectBuiltin(receiver, method) => {
                return self.start_builtin_direct(s, receiver, method, descriptor, dest, count, m);
            }
        };
        if !m.take(1, work, bytes) {
            return Ok(false);
        }
        if let Some((host, field)) = resolved.observe {
            self.heap.observe_read(host, field).map_err(heap_fault)?;
        }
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
            Target::Function(function, closure, receiver) => {
                let window =
                    self.argument_window(op, call, s.regs.base, function, receiver.is_some());
                let closure = if let Some((values, cached)) = resolved.deferred_bind {
                    Some(self.bind_script(values, cached).map_err(heap_fault)?)
                } else {
                    closure
                };
                self.push_script_with_receiver(
                    function,
                    closure,
                    source,
                    count,
                    context,
                    s.effects,
                    ret,
                    Some(ScriptCall { receiver, window }),
                )
                .map_err(vm_fault)?
            }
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
            Target::Builtin(_) | Target::DirectBuiltin(_, _) => unreachable!(),
        }
        s.pc = s.instruction_end;
        Ok(true)
    }
}
