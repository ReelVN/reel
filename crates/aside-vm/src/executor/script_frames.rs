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

    // A cached receiver is valid only inside the originating Call admission.
    // Some(None) proves there is no receiver; None resolves at the original
    // point. Resolve failures use the ordinary wrapper, retaining quota order.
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
        receiver: Option<Option<Value>>,
    ) -> Result<(), VmError> {
        if self.active.frames.data.len() == self.limits.max_frames as usize
            || count > self.limits.max_arguments
        {
            return Err(VmError::Limit);
        }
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
        let window = if mode != ParameterMode::Bind
            && count.checked_add(prefix) == Some(layout.parameters)
            && let ArgSource::Caller { frame, descriptor } = source
            && let Some(Frame::Script(parent)) = self.active.frames.data.last()
            && parent.id == frame
            && let Descriptor::Call(call) = &self.program.package().functions
                [parent.code.function.index()]
            .descriptors[descriptor.index()]
            && call.contract.is_none()
            && let Arguments::Window(args) = call.arguments
            && args.len == count
        {
            let parameters = &self.program.package().signatures[signature.index()].parameters;
            call.names
                .iter()
                .all(|arg| parameters[(arg.offset + prefix) as usize].name == arg.name)
                .then_some((parent.regs.base + args.start.0, call.names.is_empty()))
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
            phase: ScriptPhase::Copy { source, index: 0 },
            dict_work: None,
            generator: false,
        };
        self.put(env, 0, closure.unwrap_or(Value::NULL))?;
        if let Some((start, _)) = window {
            frame.phase = ScriptPhase::Body;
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
        prepare: impl FnOnce(&mut Self) -> Result<(), VmError>,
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
        self.initialize_frame(|vm| {
            vm.bind_entry(function, args)?;
            prepare(vm)
        })
    }

    fn bind_entry(&mut self, function: FunctionId, args: &[Value]) -> Result<(), VmError> {
        let mut frame = *self.active.frames.data.last().unwrap();
        match &mut frame {
            Frame::Script(s) => {
                for (i, &v) in args.iter().enumerate() {
                    self.put(s.args, i as u32 * 2, Value::int(-1))?;
                    self.put(s.args, i as u32 * 2 + 1, v)?;
                }
                let signature = self.program.package().functions[function.index()].signature;
                let rest = self.program.package().signatures[signature.index()]
                    .rest
                    .is_some();
                s.phase = if rest {
                    ScriptPhase::Rest
                } else {
                    ScriptPhase::Bind(ArgumentBinding::new(self.receiver_prefix(
                        s.env,
                        s.closure,
                        s.shared_parameters,
                    )?))
                };
            }
            Frame::Native(n) => {
                for (i, &v) in args.iter().enumerate() {
                    self.put(n.args, i as u32 * 2, Value::int(-1))?;
                    self.put(n.args, i as u32 * 2 + 1, v)?;
                }
                let signature = self.program.package().functions[function.index()].signature;
                let rest = self.program.package().signatures[signature.index()]
                    .rest
                    .is_some();
                n.phase = if rest {
                    NativePhase::Rest
                } else {
                    NativePhase::Bind(ArgumentBinding::new(u32::from(n.receiver)))
                };
            }
        }
        *self.active.frames.data.last_mut().unwrap() = frame;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
