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
                + u32::from(code.kind == FunctionKind::Generator)
                + u32::from(self.program.compact_derived(function)),
            arguments: u64::from(count) * 2,
            parameters: signature.parameters.len() as u32 + u32::from(signature.rest.is_some()),
        }
    }

    pub(super) fn script_push_cost(&self, function: FunctionId, count: u32) -> (u64, u64) {
        let kind = self.program.package().functions[function.index()].kind;
        let (work, bytes) = if let FunctionKind::Native(native) = kind {
            self.native_push_cost(native, count)
        } else {
            self.window_push_cost(4, self.script_layout(function, count).values())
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
    #[cfg_attr(not(feature = "profiling"), inline(always))]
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
        part_cost!(
            self.step_costs,
            CallPushScript,
            self.push_script_with_receiver_inner(
                function, closure, source, count, context, effects, ret, receiver
            )
        )
    }
    #[allow(clippy::too_many_arguments)]
    fn push_script_with_receiver_inner(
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
        self.slots
            .admit_windows(&mut self.heap, 4, layout.values())?;
        if !matches!(source, ArgSource::Prefix { .. })
            && let Some(closure) = closure
        {
            self.enter_initializer(closure, function)?;
        }
        let f = &self.program.package().functions[function.index()];
        let context = inherit(context, f.context);
        let effects = Effects(
            effects.0
                & self.program.package().signatures[f.signature.index()]
                    .effects
                    .0,
        );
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
        let arguments = u32::try_from(layout.arguments).map_err(|_| VmError::Limit)?;
        let id = FrameId(self.serial()?);
        self.push_frame(|vm, windows| {
            let [regs, env, args, bound] = windows.open_script(
                vm,
                [
                    layout.registers,
                    layout.environment,
                    arguments,
                    layout.parameters,
                ],
            )?;
            vm.put(env, 0, closure.unwrap_or(Value::NULL))?;
            if !shared_parameters
                && let Some(receiver) = match receiver {
                    Some(receiver) => receiver,
                    None => closure
                        .map(|value| vm.script_receiver(value))
                        .transpose()?
                        .flatten(),
                }
            {
                vm.put(bound, 0, receiver)?;
            }
            let frame = ScriptFrame {
                derived_bridge: None,
                id,
                code: CodeRef {
                    function,
                    version: vm.program.package().content_version,
                },
                module,
                pc: Pc(0),
                instruction_end: Pc(0),
                member_symbol: None,
                instruction: None,
                instruction_pc: Pc(0),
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
            Ok(Some(Frame::Script(frame)))
        })?;
        #[cfg(feature = "profiling")]
        self.step_costs.script_entry(function, false);
        execution_count!(self, ScriptEntries, 1);
        execution_count!(self, ScriptRegisters, u64::from(layout.registers));
        execution_count!(self, ScriptParameters, u64::from(layout.parameters));
        execution_count!(
            self,
            ScriptBindings,
            self.program.package().functions[function.index()]
                .bindings
                .len() as u64
        );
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
        let arguments = match frame {
            Frame::Script(s) => s.args,
            Frame::Native(n) => n.args,
        };
        for (i, &v) in args.iter().enumerate() {
            self.put(arguments, i as u32 * 2, Value::int(-1))?;
            self.put(arguments, i as u32 * 2 + 1, v)?;
            #[cfg(feature = "execution-counts")]
            if matches!(frame, Frame::Script(_)) {
                execution_count!(self, ArgumentCopies, 1);
            }
        }
        let signature = self.program.package().functions[function.index()].signature;
        let rest = self.program.package().signatures[signature.index()]
            .rest
            .is_some();
        match &mut frame {
            Frame::Script(s) => {
                s.phase = if rest {
                    ScriptPhase::Rest
                } else {
                    ScriptPhase::Bind(ArgumentBinding::new(self.receiver_prefix(
                        s.env,
                        s.closure,
                        s.shared_parameters,
                    )?))
                }
            }
            Frame::Native(n) => {
                n.phase = if rest {
                    NativePhase::Rest
                } else {
                    NativePhase::Bind(ArgumentBinding::new(u32::from(n.receiver)))
                }
            }
        };
        *self.active.frames.data.last_mut().unwrap() = frame;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
