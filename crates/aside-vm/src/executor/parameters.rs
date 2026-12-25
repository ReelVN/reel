//! One argument cursor for script calls, native calls and default expressions.
use super::*;

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub(super) struct CallArguments {
    pub source: ArgSource,
    pub copied: u32,
    pub binding: ArgumentBinding,
    pub parameter: u32,
    pub literal: Option<constants::ConstantWork>,
}

impl CallArguments {
    pub fn new(source: ArgSource, prefix: u32) -> Self {
        Self {
            source,
            copied: 0,
            binding: ArgumentBinding::new(prefix),
            parameter: 0,
            literal: None,
        }
    }
}

impl Vm {
    pub(super) fn check_cell_type(
        &self,
        contract: CellContract,
        value: Value,
    ) -> Result<(), FaultKind> {
        if let Some(ty) = contract.type_id {
            self.check_type(ty, value)
        } else if self
            .heap
            .accepts_builtin(contract.ty, value)
            .map_err(heap_fault)?
        {
            Ok(())
        } else {
            Err(FaultKind::Type)
        }
    }
    // Call only after the current stage's layout query work has been admitted.
    fn native_storage(&self, native: NativeId, parameter: u32) -> Result<BindingStorage, VmError> {
        Ok(self.program.native_parameter_storage(native, parameter)?)
    }
    pub(super) fn parameter_value(
        &mut self,
        contract: CellContract,
        input: Value,
        storage: BindingStorage,
        shared: bool,
    ) -> Result<Value, FaultKind> {
        if matches!(storage, BindingStorage::Value(_)) {
            self.check_cell_type(contract, input)?;
            return Ok(input);
        }
        if shared {
            let info = self.heap.cell_info(input).map_err(heap_fault)?;
            if !info.initialized {
                return Err(FaultKind::Uninitialized);
            }
            if info.contract != contract {
                return Err(FaultKind::Type);
            }
            let value = self.heap.cell_read(input).map_err(heap_fault)?;
            self.check_cell_type(contract, value)?;
            return Ok(input);
        }
        self.check_cell_type(contract, input)?;
        let cell = self
            .heap
            .alloc_language_cell(contract)
            .map_err(heap_fault)?;
        self.heap.cell_initialize(cell, input).map_err(heap_fault)?;
        Ok(cell)
    }
    pub(super) fn native_layout_work(&self) -> u64 {
        self.program.native_parameter_lookup_work()
    }
    pub(super) fn program_lookup_work(&self) -> u64 {
        // Source-location and fault lookups can inspect other package indexes.
        2 + self
            .program
            .stats()
            .owned_capacity_bytes
            .checked_ilog2()
            .unwrap_or(0) as u64
    }

    pub(super) fn prepare_call(
        &mut self,
        mut cursor: CallArguments,
        meter: &mut Meter,
    ) -> Result<bool, VmError> {
        let top = self.active.frames.data.len() - 1;
        let mut frame = self.active.frames.data[top];
        let result = loop {
            let step = self.bind_call(&frame, &mut cursor, meter)?;
            if !matches!(step, ArgumentStep::More)
                || self.active.frames.data.len() != top + 1
                || !meter.next_short_step()
            {
                break step;
            }
        };
        let mut progressed = !matches!(result, ArgumentStep::Blocked);
        match &mut frame {
            Frame::Script(s) => {
                s.pending = Some(Pending::Arguments(cursor));
                match result {
                    ArgumentStep::Ready(Err(kind)) => self.preparation_fault(s, kind)?,
                    ArgumentStep::Ready(Ok(())) => {
                        let f = &self.program.package().functions[s.code.function.index()];
                        let generator = f.kind == FunctionKind::Generator;
                        let bindings = f.bindings.len();
                        // Explicit locals may reuse a parameter register.
                        // Clear these when the full prefix is installed.
                        let (work, bytes) = if generator {
                            generators::creation_cost()
                        } else {
                            (0, 0)
                        };
                        if meter.take(0, bindings as u64 + 1 + work, bytes) {
                            for b in &f.bindings {
                                if let (
                                    BindingInitialization::Explicit,
                                    BindingStorage::Value(reg),
                                ) = (b.initialization, b.storage)
                                {
                                    self.active.stack[(s.regs.base + reg.operand()) as usize] =
                                        Value::UNINIT;
                                }
                            }
                            s.pending = None;
                            if generator {
                                self.create_generator(s)?;
                            }
                        } else {
                            progressed = false;
                        }
                    }
                    _ => {}
                }
            }
            Frame::Native(n) => match result {
                ArgumentStep::Ready(Err(kind)) => self.native_fault(n, kind)?,
                ArgumentStep::Ready(Ok(())) => n.action = NativeAction::Invoke(NativeInput::Entry),
                _ => n.action = NativeAction::Arguments(cursor),
            },
        }
        self.active.frames.data[top] = frame;
        Ok(progressed)
    }

    fn bind_call(
        &mut self,
        frame: &Frame,
        c: &mut CallArguments,
        m: &mut Meter,
    ) -> Result<ArgumentStep<()>, VmError> {
        use ArgumentStep::*;
        let (signature, count, args, bound, shared) = match frame {
            Frame::Script(s) => (
                self.program.package().functions[s.code.function.index()].signature,
                s.argument_count,
                s.args,
                s.bound,
                s.shared_parameters,
            ),
            Frame::Native(n) => (n.signature, n.argument_count, n.args, n.bound, false),
        };
        let sig = &self.program.package().signatures[signature.index()];
        let fixed = sig.parameters.len() as u32;
        // A verified native call has a source-order slot table and no packed arguments.
        // Admit all source reads before the first type check, including uninitialized reads.
        if let Frame::Native(n) = frame
            && let Some(plan) = n.argument_plan
        {
            let index = c.binding.index;
            if index < count {
                let reads = if index == 0 { u64::from(count) } else { 0 };
                if !m.take(0, reads + 2 + self.type_checks.argument_extra(signature), 0) {
                    return Ok(Blocked);
                }
                if index == 0 {
                    let ArgSource::Caller {
                        frame: id,
                        descriptor,
                    } = c.source
                    else {
                        unreachable!()
                    };
                    let Frame::Script(parent) = &self.active.frames.data[self.index(id)?] else {
                        unreachable!()
                    };
                    let Descriptor::Call(call) = &self.program.package().functions
                        [parent.code.function.index()]
                    .descriptors[descriptor.index()] else {
                        unreachable!()
                    };
                    let Arguments::Window(window) = call.arguments else {
                        unreachable!()
                    };
                    if let Err(e) =
                        self.borrow_stack_window(parent.regs, window.start.operand(), window.len)
                    {
                        return Ok(Ready(Err(heap_fault(e))));
                    }
                }
                let slot = match plan {
                    NativeArgumentPlan::Fixed(plan) => {
                        self.program.native_call_slots(plan).unwrap()[index as usize]
                    }
                    NativeArgumentPlan::PositionalReceiver => index + 1,
                };
                let value = self.argument(c.source, index)?.1;
                if let Err(kind) = self.check_type(sig.parameters[slot as usize].ty, value) {
                    return Ok(Ready(Err(kind)));
                }
                self.put(bound, slot, value)?;
                c.binding.index += 1;
                return Ok(More);
            }
        } else {
            if !matches!(c.source, ArgSource::None) && c.copied < count {
                let i = c.copied;
                if !m.take(0, self.argument_work(c.source, i), 0) {
                    return Ok(Blocked);
                }
                let (name, value) = match self.checked_argument(c.source, i) {
                    Ok(pair) => pair,
                    Err(error) => return Ok(Ready(Err(language_fault(error)?))),
                };
                self.put(args, i * 2, name)?;
                self.put(args, i * 2 + 1, value)?;
                c.copied += 1;
                return Ok(More);
            }
            if sig.rest.is_some() && c.parameter <= fixed && !self.is_initialized(bound, fixed) {
                if !m.take(0, 3, self.heap.object_allocation_bytes(1)) {
                    return Ok(Blocked);
                }
                match self.heap.alloc_array(&[]) {
                    Ok(rest) => self.put(bound, fixed, rest)?,
                    Err(e) => return Ok(Ready(Err(heap_fault(e)))),
                }
                return Ok(More);
            }
            if c.binding.index < count {
                if shared {
                    if !m.take(0, 1, 0) {
                        return Ok(Blocked);
                    }
                    let i = c.binding.index;
                    self.put(bound, i, self.value(args, i * 2 + 1)?)?;
                    c.binding.advance(Value::int(-1));
                    return Ok(More);
                }
                return Ok(
                    match self.bind_argument_step(
                        signature,
                        bound,
                        args,
                        &mut c.binding,
                        m,
                        matches!(frame, Frame::Native(_)),
                    )? {
                        Ready(Ok(())) => More,
                        result => result,
                    },
                );
            }
        }
        if let Frame::Native(n) = frame
            && !n.has_defaults
            && n.bindings.is_none()
            && sig.rest.is_none()
        {
            if !m.take(0, u64::from(fixed) + 1, 0) {
                return Ok(Blocked);
            }
            return Ok(Ready(
                n.bound_arguments(&self.active.stack)
                    .map(|_| ())
                    .map_err(|_| FaultKind::MissingArgument),
            ));
        }
        let i = c.parameter;
        if i == bound.len {
            return Ok(Ready(Ok(())));
        }
        let p = sig
            .parameters
            .get(i as usize)
            .or(sig.rest.as_ref())
            .unwrap();
        let (roots, slots) = match frame {
            Frame::Script(s) => (s.env, [1, 2]),
            Frame::Native(n) => (n.roots, [0, 1]),
        };
        if let Some(work) = &mut c.literal {
            match self.constant_step(roots, slots, work, m)? {
                constants::ConstantStep::Blocked => return Ok(Blocked),
                constants::ConstantStep::Pending => return Ok(More),
                constants::ConstantStep::Fault(kind) => return Ok(Ready(Err(kind))),
                constants::ConstantStep::Ready(value) => {
                    self.put(bound, i, value)?;
                    self.finish_constant(roots, slots)?;
                    c.literal = None;
                    return Ok(More);
                }
            }
        }
        if !self.is_initialized(bound, i) {
            match p.default {
                Some(ParameterDefault::Function(function)) => {
                    let (work, bytes) = self.script_push_cost(function, i);
                    if !m.take(0, work + 1, bytes) {
                        return Ok(Blocked);
                    }
                    let (closure, context, effects, ret) = match frame {
                        Frame::Script(s) => (
                            if s.closure {
                                Some(self.value(s.env, 0)?)
                            } else {
                                None
                            },
                            s.context,
                            s.effects,
                            ReturnTo::Default {
                                frame: s.id,
                                parameter: i,
                                call: s.pc,
                            },
                        ),
                        Frame::Native(n) => (
                            None,
                            n.context,
                            n.effects,
                            ReturnTo::NativeDefault {
                                frame: n.id,
                                parameter: i,
                            },
                        ),
                    };
                    if let Err(error) = self.push_script(
                        function,
                        closure,
                        ArgSource::Prefix { frame: frame.id() },
                        i,
                        inherit(context, Context::NoWait),
                        effects,
                        ret,
                    ) {
                        return Ok(Ready(Err(language_fault(error)?)));
                    }
                }
                Some(ParameterDefault::Constant(id)) => {
                    let load = self.plan_constant(id);
                    if !m.take(0, 2, load.allocation_bytes(&self.heap)) {
                        return Ok(Blocked);
                    }
                    match self.start_constant(load, roots, slots) {
                        Ok(Some(value)) => self.put(bound, i, value)?,
                        Ok(None) => {
                            c.literal = Some(constants::ConstantWork {
                                dest: Reg(i as u8),
                                id,
                                index: 0,
                            })
                        }
                        Err(kind) => return Ok(Ready(Err(kind))),
                    }
                }
                None => {
                    if !m.take(0, 1, 0) {
                        return Ok(Blocked);
                    }
                    return Ok(Ready(Err(FaultKind::MissingArgument)));
                }
            }
            return Ok(More);
        }
        let (storage, module, extra) = match frame {
            Frame::Script(s) => (
                self.program.script_parameter_storage(s.code.function, i),
                s.parameter_module,
                self.program.script_parameter_lookup_work(),
            ),
            Frame::Native(n) if n.bindings.is_some() => (
                self.native_storage(n.native, i)?,
                n.module,
                self.native_layout_work(),
            ),
            Frame::Native(n) => (BindingStorage::Value(Reg(i as u8)), n.module, 0),
        };
        let bytes = if matches!(storage, BindingStorage::Cell(_)) && !shared {
            crate::cell::CELL_BYTES
        } else {
            0
        };
        if !m.take(0, 4 + extra + self.type_checks.extra(p.ty), bytes) {
            return Ok(Blocked);
        }
        let contract = self.contract(ModuleId(module.0), p.ty, p.mutable);
        let input = self.value(bound, i)?;
        let value = match self.parameter_value(contract, input, storage, shared) {
            Ok(value) => value,
            Err(kind) => return Ok(Ready(Err(kind))),
        };
        match frame {
            Frame::Script(s) => {
                self.put(bound, i, value)?;
                self.put(s.regs, storage.reg().operand(), value)?;
            }
            Frame::Native(n) => {
                if let Some(bindings) = n.bindings {
                    self.put(bindings, i, value)?;
                    if matches!(storage, BindingStorage::Cell(_)) {
                        self.clear(bound, i)?;
                    }
                }
            }
        }
        c.parameter += 1;
        Ok(More)
    }
}
