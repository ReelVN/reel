//! Script frame admission and entry argument binding.
use super::*;
mod body;

struct ScriptLayout {
    registers: u32,
    environment: u32,
    arguments: u64,
    parameters: u32,
}

impl ScriptLayout {
    fn values(&self) -> u64 {
        u64::from(self.registers)
            + u64::from(self.environment)
            + self.arguments
            + u64::from(self.parameters)
    }
}

impl Vm {
    #[inline]
    fn script_layout(&self, function: FunctionId, count: u32) -> ScriptLayout {
        let package = self.program.package();
        let code = &package.functions[function.index()];
        let signature = &package.signatures[code.signature.index()];
        // Compact observers use slot 4 independently of the ordinary call
        // scratch in slot 3. They have no regions or generator environment.
        ScriptLayout {
            registers: code.register_count,
            environment: 4
                + code.regions.len() as u32 * 2
                + u32::from(code.kind == FunctionKind::Generator),
            arguments: u64::from(count) * 2,
            parameters: signature.parameters.len() as u32 + u32::from(signature.rest.is_some()),
        }
    }

    #[inline]
    pub(super) fn script_push_cost(&self, function: FunctionId, count: u32) -> (u64, u64) {
        let kind = self.program.package().functions[function.index()].kind;
        let (work, bytes) = if let FunctionKind::Native(native) = kind {
            self.native_push_cost(native, count)
        } else {
            let values = self.script_layout(function, count).values();
            (values + 4, 0)
        };
        // A callable may carry one prebound receiver root.
        (work + 1, bytes)
    }

    // A Script-to-Script publication copies the payload directly instead of
    // constructing a temporary enum. Keep replacement behavior for other kinds.
    #[inline]
    pub(super) fn publish_script_frame(&mut self, index: usize, source: &ScriptFrame) {
        match &mut self.active.frames.data[index] {
            Frame::Script(stored) => *stored = *source,
            stored => *stored = Frame::Script(*source),
        }
    }

    // All construction inputs are explicit so failed root publication rolls back
    // as one transaction before a frame becomes visible.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn push_script(
        &mut self,
        function: FunctionId,
        closure: Option<Value>,
        source: ArgSource,
        count: u32,
        context: ContextFlags,
        effects: Effects,
        ret: ReturnTo,
    ) -> Result<(), VmError> {
        self.push_script_with_receiver(
            function, closure, source, count, context, effects, ret, None,
        )
    }

    /// Named windows can only be copied in order when every name already
    /// occupies its parameter slot. Otherwise the ordinary binder owns them.
    #[inline]
    pub(super) fn argument_window(
        &self,
        op: Opcode,
        call: &CallDesc,
        base: u32,
        function: FunctionId,
        receiver: bool,
    ) -> Option<(u32, bool)> {
        let Arguments::Window(args) = call.arguments else {
            return None;
        };
        let start = base + args.start.operand();
        if op == Opcode::CallFast {
            return Some((start, true));
        }
        if call.contract.is_some() {
            return None;
        }
        if op != Opcode::CallNamed && call.names.is_empty() {
            return Some((start, true));
        }
        let package = self.program.package();
        let signature = package.functions[function.index()].signature;
        let parameters = &package.signatures[signature.index()].parameters;
        if self.program.parameter_mode(function) == ParameterMode::Bind
            || parameters.len() != args.len as usize + usize::from(receiver)
        {
            return None;
        }
        call.names
            .iter()
            .all(|arg| parameters[arg.offset as usize + usize::from(receiver)].name == arg.name)
            .then_some((start, false))
    }

    #[allow(clippy::too_many_arguments)]
    #[inline(always)]
    pub(super) fn push_script_with_receiver(
        &mut self,
        function: FunctionId,
        closure: Option<Value>,
        source: ArgSource,
        count: u32,
        context: ContextFlags,
        effects: Effects,
        ret: ReturnTo,
        site: Option<call_plans::ScriptCall>,
    ) -> Result<(), VmError> {
        if self.active.frames.data.len() == self.limits.max_frames as usize
            || count > self.limits.max_arguments
        {
            return Err(VmError::Limit);
        }
        let receiver = site.map(|call| call.receiver);
        let f = &self.program.package().functions[function.index()];
        if let FunctionKind::Native(native) = f.kind {
            let site = self.native_site(function, context, effects, ret)?;
            let receiver = match receiver {
                Some(receiver) => receiver,
                None => closure
                    .map(|value| self.callable_receiver(value))
                    .transpose()?
                    .flatten(),
            };
            return self.push_native_bound(native, source, count, site, receiver);
        }
        let layout = self.script_layout(function, count);
        let shared_parameters = matches!(source, ArgSource::Prefix { .. });
        let module = ModuleInstanceId(f.module.0);
        let parameter_module = if let ArgSource::Prefix { frame } = source {
            match self.active.frames.data[self.index(frame)?] {
                Frame::Script(parent) => parent.parameter_module,
                Frame::Native(parent) => parent.module,
            }
        } else {
            module
        };
        let receiver = if shared_parameters {
            None
        } else if let Some(receiver) = receiver {
            receiver
        } else {
            closure
                .map(|value| self.script_receiver(value))
                .transpose()?
                .flatten()
        };
        if receiver.is_some() && layout.parameters == 0 {
            return Err(HeapError::OutOfBounds.into());
        }
        let context = inherit(context, f.context);
        let signature = f.signature;
        let effects = Effects(
            effects.0
                & self.program.package().signatures[signature.index()]
                    .effects
                    .0,
        );
        let prefix = u32::from(receiver.is_some());
        let mode = self.program.parameter_mode(function);
        let window = if mode == ParameterMode::Bind
            || count.checked_add(prefix) != Some(layout.parameters)
        {
            None
        } else if let Some(call) = site {
            call.window
        } else if let ArgSource::Caller { frame, descriptor } = source
            && let Some(Frame::Script(parent)) = self.active.frames.data.last()
            && parent.id == frame
            && let Descriptor::Call(call) = &self.program.package().functions
                [parent.code.function.index()]
            .descriptors[descriptor.index()]
            && matches!(call.arguments, Arguments::Window(w) if w.len == count)
        {
            // A deferred constructor enters through its class frame.
            self.argument_window(
                Opcode::Call,
                call,
                parent.regs.base,
                function,
                receiver.is_some(),
            )
        } else {
            None
        };

        // Only an unchanged parameter prefix can alias a caller. Truncation
        // always restores the original length, even when the slices overlap.
        let stack_base = self.active.stack.len() as u32;
        let overlap = mode == ParameterMode::Share
            && prefix == 0
            && count != 0
            && window.is_some_and(|(start, positional)| positional && start + count == stack_base);
        let scratch = if window.is_some() {
            0
        } else {
            layout.arguments + u64::from(layout.parameters)
        };
        let needed = u64::from(layout.registers) + u64::from(layout.environment) + scratch
            - if overlap { u64::from(count) } else { 0 };
        let end = u64::from(stack_base) + needed;
        if end > u64::from(self.limits.max_stack_values) {
            return Err(HeapError::WindowCapacity.into());
        }
        if !shared_parameters
            && let Some(closure) = closure
            && self.init_symbol == Some(f.name)
        {
            self.enter_initializer(closure, function)?;
        }
        let id = FrameId(self.serial()?);
        let mut cursor = if overlap {
            stack_base - count
        } else {
            stack_base
        };
        let mut reserve = |len| {
            let slice = StackSlice { base: cursor, len };
            cursor += len;
            slice
        };
        let (args, bound) = if window.is_some() {
            (StackSlice::EMPTY, StackSlice::EMPTY)
        } else {
            (reserve(layout.arguments as u32), reserve(layout.parameters))
        };
        let (regs, env) = if overlap {
            (reserve(layout.registers), reserve(layout.environment))
        } else {
            let env = reserve(layout.environment);
            (reserve(layout.registers), env)
        };
        self.active.stack.resize(end as usize, Value::UNINIT);
        let mut frame = ScriptFrame {
            id,
            code: CodeRef {
                function,
                version: self.program.package().content_version,
            },
            module,
            pc: Pc(0),
            instruction_end: Pc(0),
            member_symbol: None,
            instruction: None,
            instruction_pc: Pc(0),
            stack_base,
            regs,
            env,
            args,
            bound,
            argument_count: count,
            closure: closure.is_some(),
            shared_parameters,
            parameter_module,
            effects,
            context,
            ret,
            pending: Some(Pending::Arguments(CallArguments::new(source, prefix))),
            dict_work: None,
            generator: false,
        };
        self.put(env, 0, closure.unwrap_or(Value::NULL))?;
        if let Some((start, _)) = window {
            frame.pending = None;
            let params = &self.program.package().signatures[signature.index()].parameters;
            for (index, param) in params.iter().enumerate() {
                let value = if index < prefix as usize {
                    receiver.unwrap()
                } else {
                    self.active.stack[start as usize + index - prefix as usize]
                };
                if let Err(kind) = if value.is_uninit() {
                    Err(FaultKind::Uninitialized)
                } else {
                    self.check_type(param.ty, value)
                } {
                    // The callee must be visible to binding_location so the fault
                    // is attributed to the caller and bypasses callee handlers.
                    let index = self.active.frames.data.len();
                    self.active.frames.data.push(Frame::Script(frame));
                    self.preparation_fault(&mut frame, kind)?;
                    self.publish_script_frame(index, &frame);
                    return Ok(());
                }
                if !overlap {
                    scalars::write_val(
                        &mut self.active.stack,
                        regs.base as usize,
                        index as u32,
                        value,
                    );
                }
            }
        } else if let Some(receiver) = receiver {
            self.put(bound, 0, receiver)?;
        }
        self.active.frames.data.push(Frame::Script(frame));
        Ok(())
    }
    /// Whether a callable declares any parameters beyond its prebound receiver.
    /// Rest parameters count; this does not relax ordinary argument validation.
    pub fn callable_has_parameters(&self, callable: Value) -> Result<bool, VmError> {
        let function = self.closure_function(callable)?;
        let receiver = self.script_receiver(callable)?.is_some()
            || self.callable_receiver(callable)?.is_some();
        let package = self.program.package();
        let signature = &package.signatures[package.functions[function.index()].signature.index()];
        Ok(signature.parameters.len() > usize::from(receiver) || signature.rest.is_some())
    }

    pub(super) fn push_entry(
        &mut self,
        function: FunctionId,
        closure: Option<Value>,
        args: &[Value],
        context: Context,
    ) -> Result<(), VmError> {
        self.push_script(
            function,
            closure,
            ArgSource::None,
            args.len() as u32,
            ContextFlags::from(context),
            Effects::ALL,
            ReturnTo::Delivery,
        )?;
        self.initialize_frame(|vm| vm.bind_entry(args))
    }
    fn bind_entry(&mut self, args: &[Value]) -> Result<(), VmError> {
        let target = match self.active.frames.data.last().unwrap() {
            Frame::Script(s) => s.args,
            Frame::Native(n) => n.args,
        };
        for (i, &v) in args.iter().enumerate() {
            self.put(target, i as u32 * 2, Value::int(-1))?;
            self.put(target, i as u32 * 2 + 1, v)?;
        }
        Ok(())
    }
}
