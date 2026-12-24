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
                + u32::from(code.kind == FunctionKind::Generator),
            arguments: u64::from(count) * 2,
            parameters: signature.parameters.len() as u32 + u32::from(signature.rest.is_some()),
        }
    }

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
        self.push_script_with_receiver_inner(
                function, closure, source, count, context, effects, ret, receiver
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
        let needed_full = layout.values();
        if self.active.stack.len() as u64 + needed_full > self.limits.slots.max_capacity as u64 {
            return Err(VmError::Heap(HeapError::AllocationFailure));
        }
        if !matches!(source, ArgSource::Prefix { .. })
            && let Some(closure) = closure
        {
            self.enter_initializer(closure, function)?;
        }
        let f = &self.program.package().functions[function.index()];
        let f_kind = f.kind;
        let sig_id = f.signature;
        let context = inherit(context, f.context);
        let effects = Effects(
            effects.0
                & self.program.package().signatures[sig_id.index()]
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
        let resolved_receiver = if !shared_parameters {
            match receiver {
                Some(receiver) => receiver,
                None => closure
                    .map(|value| self.script_receiver(value))
                    .transpose()?
                    .flatten(),
            }
        } else {
            None
        };
        let id = FrameId(self.serial()?);

        // Canonical direct call entry: positional caller window matching exact arity
        // writes arguments directly into callee registers and enters Body in one step.
        if matches!(f_kind, FunctionKind::Plain | FunctionKind::Async)
            && !shared_parameters
            && let ArgSource::Caller {
                frame: caller_id,
                descriptor,
            } = source
        {
            let sig = &self.program.package().signatures[sig_id.index()];
            let recv_count = u32::from(resolved_receiver.is_some());
            if sig.rest.is_none()
                && (recv_count + count) as usize == sig.parameters.len()
                && let Ok(caller_idx) = self.index(caller_id)
                && let Frame::Script(caller) = self.active.frames.data[caller_idx]
                && let Descriptor::Call(desc) = &self.program.package().functions
                    [caller.code.function.index()]
                .descriptors[descriptor.index()]
                && desc.names.is_empty()
                && let Arguments::Window(window) = desc.arguments
                && window.len == count
            {
                let param_count = sig.parameters.len();
                let mut valid = true;
                for p_idx in 0..param_count {
                    let arg_val = if let Some(recv) = resolved_receiver {
                        if p_idx == 0 {
                            recv
                        } else {
                            match self.read(caller.regs, Reg(window.start.0 + p_idx as u32 - 1)) {
                                Ok(v) => v,
                                Err(_) => {
                                    valid = false;
                                    break;
                                }
                            }
                        }
                    } else {
                        match self.read(caller.regs, Reg(window.start.0 + p_idx as u32)) {
                            Ok(v) => v,
                            Err(_) => {
                                valid = false;
                                break;
                            }
                        }
                    };
                    let p_ty = self.program.package().signatures[sig_id.index()].parameters[p_idx].ty;
                    if self.check_type(p_ty, arg_val).is_err() {
                        valid = false;
                        break;
                    }
                }
                if valid {
                    let stack_base = self.active.stack.len() as u32;
                    let regs = self.alloc_stack_slice(layout.registers)?;
                    let env = match self.alloc_stack_slice(layout.environment) {
                        Ok(env) => env,
                        Err(e) => {
                            self.active.stack.truncate(stack_base as usize);
                            return Err(e);
                        }
                    };
                    let init_result: Result<(), VmError> = (|| {
                        self.put(env, 0, closure.unwrap_or(Value::NULL))?;
                        for p_idx in 0..param_count {
                            let arg_val = if let Some(recv) = resolved_receiver {
                                if p_idx == 0 {
                                    recv
                                } else {
                                    self.active.stack
                                        [(caller.regs.base + window.start.0 + p_idx as u32 - 1) as usize]
                                }
                            } else {
                                self.active.stack
                                    [(caller.regs.base + window.start.0 + p_idx as u32) as usize]
                            };
                            let storage = self
                                .program
                                .script_parameter_storage(function, p_idx as u32);
                            let final_val = match storage {
                                BindingStorage::Value(_) => arg_val,
                                BindingStorage::Cell(_) => {
                                    let p = &self.program.package().signatures[sig_id.index()]
                                        .parameters[p_idx];
                                    let contract =
                                        self.contract(ModuleId(parameter_module.0), p.ty, p.mutable);
                                    let cell = self.heap.alloc_language_cell(contract)?;
                                    self.heap.cell_initialize(cell, arg_val)?;
                                    cell
                                }
                            };
                            self.put(regs, storage.reg().0, final_val)?;
                        }
                        Ok(())
                    })();
                    if let Err(e) = init_result {
                        self.active.stack.truncate(stack_base as usize);
                        return Err(e);
                    }
                    self.active.frames.data.push(Frame::Script(ScriptFrame {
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
                        args: StackSlice::EMPTY,
                        bound: StackSlice::EMPTY,
                        argument_count: count,
                        closure: closure.is_some(),
                        shared_parameters,
                        parameter_module,
                        effects,
                        context,
                        ret,
                        phase: ScriptPhase::Body,
                        dict_work: None,
                        generator: false,
                    }));
                    return Ok(());
                }
            }
        }

        let arguments = u32::try_from(layout.arguments).map_err(|_| VmError::Limit)?;
        let stack_base = self.active.stack.len() as u32;
        let setup: Result<ScriptFrame, VmError> = (|| {
            let regs = self.alloc_stack_slice(layout.registers)?;
            let env = self.alloc_stack_slice(layout.environment)?;
            let args = self.alloc_stack_slice(arguments)?;
            let bound = self.alloc_stack_slice(layout.parameters)?;
            self.put(env, 0, closure.unwrap_or(Value::NULL))?;
            if let Some(receiver) = resolved_receiver {
                self.put(bound, 0, receiver)?;
            }
            Ok(ScriptFrame {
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
            })
        })();
        match setup {
            Ok(frame) => {
                self.active.frames.data.push(Frame::Script(frame));
                Ok(())
            }
            Err(e) => {
                self.active.stack.truncate(stack_base as usize);
                Err(e)
            }
        }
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
