//! Native callable binding, host tickets and continuations.
use super::*;

struct NativeLayout {
    arguments: u64,
    parameters: u32,
    needs_cells: bool,
}

impl NativeLayout {
    fn new(signature: &Signature, needs_cells: bool, count: u32) -> Self {
        Self {
            arguments: u64::from(count) * 2,
            parameters: signature.parameters.len() as u32 + u32::from(signature.rest.is_some()),
            needs_cells,
        }
    }

    fn windows(&self) -> usize {
        3 + usize::from(self.needs_cells)
    }

    fn values(&self) -> u64 {
        self.arguments
            + u64::from(self.parameters) * (1 + u64::from(self.needs_cells))
            + u64::from(NativeFrame::MIN_ROOTS)
    }
}

pub(super) struct CalleeRead<'a> {
    pub(super) function: FunctionId,
    pub(super) target: crate::heap::ObjectRead<'a>,
    pub(super) script_receiver: Option<Value>,
}

impl NativeFrame {
    pub(super) fn bound_arguments<'a>(
        &self,
        slots: &'a FrameSlots,
    ) -> Result<&'a [Value], HeapError> {
        if self.inline_argument {
            slots.borrow_initialized_window(self.roots, 1, 1)
        } else {
            slots.borrow_initialized(self.bound)
        }
    }

    // Spare roots are physical NULLs with clear initialization bits. Only
    // the logical continuation belongs to the adapter.
    pub(super) fn continuation_values<'a>(
        &self,
        slots: &'a FrameSlots,
    ) -> Result<&'a [Value], HeapError> {
        slots.borrow_initialized_window(self.roots, Self::CONTINUATION_START, self.continuation_len)
    }

    fn provided_arguments<'a>(
        &self,
        slots: &'a FrameSlots,
        program: &'a VerifiedProgram,
    ) -> Result<ProvidedArguments<'a>, VmError> {
        let values = if self.inline_argument || self.argument_plan.is_some() {
            self.bound_arguments(slots)?
        } else {
            slots.borrow_initialized(self.args)?
        };
        let positions = if self.inline_argument {
            Some(&[0][..])
        } else if let Some(NativeArgumentPlan::Fixed(plan)) = self.argument_plan {
            program.native_call_slots(plan)
        } else {
            None
        };
        Ok(ProvidedArguments {
            values,
            positions,
            positional_start: matches!(
                self.argument_plan,
                Some(NativeArgumentPlan::PositionalReceiver)
            )
            .then_some(1),
        })
    }
}

impl Vm {
    /// Register a trusted callable host object. Its first native parameter is
    /// the object itself; argument binding and effects share ordinary calls.
    pub fn bind_callable(&mut self, object: Value, function: FunctionId) -> Result<(), VmError> {
        self.validate_native_receiver(object, function)?;
        self.heap.set_host_call(object, function)?;
        Ok(())
    }

    pub(super) fn callable_receiver(&self, value: Value) -> Result<Option<Value>, VmError> {
        self.callable_receiver_from(value, self.heap.read_object(value)?)
    }
    pub(super) fn callable_receiver_from(
        &self,
        value: Value,
        read: crate::heap::ObjectRead<'_>,
    ) -> Result<Option<Value>, VmError> {
        match read.kind() {
            ObjectKind::BoundNative => Ok(Some(read.field(3)?)),
            ObjectKind::Host => {
                read.host_call()?;
                Ok(Some(value))
            }
            _ => Ok(None),
        }
    }

    pub(super) fn shared_host_method(
        &self,
        object: Value,
        key: Value,
        name: Option<SymbolId>,
    ) -> Result<Option<FunctionId>, HeapError> {
        if let Some(name) = name {
            return self.heap.shared_host_method(object, name);
        }
        if !self.heap.accepts_builtin(BuiltinType::String, key)? {
            return Ok(None);
        }
        let Some(name) = self
            .type_checks
            .symbol(self.program.package(), &self.heap, key)?
        else {
            return Ok(None);
        };
        self.heap.shared_host_method(object, name)
    }

    pub(super) fn host_member_symbol(&self, frame: &ScriptFrame) -> Option<SymbolId> {
        frame.member_symbol
    }

    pub(super) fn host_binding_cost(&self, function: FunctionId) -> (u64, u64) {
        let p = self.program.package();
        let signature = p.functions[function.index()].signature;
        let receiver = p.signatures[signature.index()].parameters[0].ty;
        (
            4 + self.type_checks.extra(receiver),
            Values::allocation_bytes(4),
        )
    }

    pub(super) fn host_binding_value(
        &mut self,
        host: Value,
        function: FunctionId,
        effects: Effects,
    ) -> Result<Value, FaultKind> {
        if effects.0 & Effects::ALLOCATE == 0 {
            Err(FaultKind::Effect)
        } else {
            self.bind_native(host, function).map_err(vm_fault)
        }
    }

    /// Bind the receiver of an admitted native callable. The immutable value
    /// traces its receiver and shares ordinary native argument preparation.
    /// Live bindings may be reused through the bounded weak cache shared with
    /// script methods. Collected or
    /// GC-unconfirmed bindings are recreated instead of revived.
    #[cfg_attr(not(feature = "profiling"), inline(always))]
    pub fn bind_native(&mut self, receiver: Value, function: FunctionId) -> Result<Value, VmError> {
        #[cfg(feature = "profiling")]
        let span = self
            .step_costs
            .start_part(step_costs::Part::MethodNativeError);
        #[cfg(feature = "profiling")]
        let hits = self.native_binding_hits;
        let result = self.bind_native_inner(receiver, function);
        #[cfg(feature = "profiling")]
        self.step_costs.finish_part(
            span,
            Some(if result.is_err() {
                step_costs::Part::MethodNativeError
            } else if self.native_binding_hits != hits {
                step_costs::Part::MethodNativeHit
            } else {
                step_costs::Part::MethodNativeMiss
            }),
        );
        result
    }
    fn bind_native_inner(
        &mut self,
        receiver: Value,
        function: FunctionId,
    ) -> Result<Value, VmError> {
        self.validate_native_receiver(receiver, function)?;
        let receiver_key = receiver.object_parts().map(|(_, key)| key);
        if let Some(key) = receiver_key
            && let Some(callable) = self
                .method_bindings
                .get(method_bindings::MethodKey::native(key, function))
        {
            let value = Value::object(self.heap.id(), callable);
            if self.heap.read_object(value).is_ok() {
                self.native_binding_hits += 1;
                return Ok(value);
            }
        }
        self.native_binding_misses += 1;
        let p = self.program.package();
        let f = &p.functions[function.index()];

        let value = self.heap.alloc_record(
            ObjectKind::BoundNative,
            &[
                Value::int(function.0 as i64),
                Value::int(p.content_version as i64),
                Value::int(f.module.0 as i64),
                receiver,
            ],
        )?;
        if let Some(key) = receiver_key {
            self.method_bindings.remember(
                method_bindings::MethodKey::native(key, function),
                value.object_parts().unwrap().1,
            );
        }
        Ok(value)
    }

    /// Bind a registered shared method of a live host receiver. Own fields are
    /// excluded: this host API selects the trusted nominal type's method.
    /// A missing method returns `None`; invalid or retired receivers fail through
    /// ordinary heap validation. Name lookup reuses the loaded symbol index.
    pub fn bind_host_method(
        &mut self,
        receiver: Value,
        name: &str,
    ) -> Result<Option<Value>, VmError> {
        self.heap.host_fields(receiver)?;
        let Some(symbol) = self.type_checks.symbol_str(self.program.package(), name) else {
            return Ok(None);
        };
        self.heap
            .shared_host_method(receiver, symbol)?
            .map(|function| self.bind_native(receiver, function))
            .transpose()
    }

    pub(super) fn validate_native_receiver(
        &self,
        receiver: Value,
        function: FunctionId,
    ) -> Result<(), VmError> {
        let p = self.program.package();
        let f = p
            .functions
            .get(function.index())
            .ok_or(VmError::Contract("unknown native callable"))?;
        if !matches!(f.kind, FunctionKind::Native(_)) {
            return Err(VmError::Contract(
                "receiver binding requires a native callable",
            ));
        }
        let parameter = p.signatures[f.signature.index()]
            .parameters
            .first()
            .filter(|p| p.default.is_none())
            .ok_or(VmError::Contract(
                "native receiver requires a first parameter",
            ))?;
        if !self
            .type_checks
            .accepts(p, &self.heap, parameter.ty, receiver)?
        {
            return Err(HeapError::TypeMismatch.into());
        }
        Ok(())
    }

    /// Resolve a function value that carries no receiver or captured environment.
    /// The identity belongs to this verified program; no heap value crosses into
    /// a replacement VM. Hosts validate the entry's signature and context.
    pub fn unbound_function(&self, value: Value) -> Result<FunctionId, VmError> {
        let closure = self.heap.read_object(value)?;
        if closure.kind() != ObjectKind::Closure {
            return Err(VmError::Contract("expected a script closure"));
        }
        let function = self.read_callee_from(value, closure)?.function;
        if !self.program.package().functions[function.index()]
            .captures
            .is_empty()
        {
            return Err(VmError::Contract("entry must not capture local state"));
        }
        Ok(function)
    }

    pub(super) fn closure_function(&self, closure: Value) -> Result<FunctionId, VmError> {
        Ok(self.read_callee(closure)?.function)
    }
    pub(super) fn read_callee(&self, closure: Value) -> Result<CalleeRead<'_>, VmError> {
        let target = self.heap.read_object(closure)?;
        self.read_callee_from(closure, target)
    }
    pub(super) fn read_callee_from<'a>(
        &'a self,
        closure: Value,
        target: crate::heap::ObjectRead<'a>,
    ) -> Result<CalleeRead<'a>, VmError> {
        let (closure, script_receiver) = self.script_closure_from(closure, target)?;
        let read = if target.kind() == ObjectKind::BoundScript {
            self.heap.read_object(closure)?
        } else {
            target
        };
        let kind = read.kind();
        if kind == ObjectKind::Host {
            return Ok(CalleeRead {
                function: read.host_call()?,
                target,
                script_receiver,
            });
        }
        let bound = kind == ObjectKind::BoundNative;
        if kind != ObjectKind::Closure && !bound {
            return Err(VmError::Contract("callee is not a closure"));
        }
        let fi = read
            .field(0)?
            .as_int()
            .and_then(|n| u32::try_from(n).ok())
            .ok_or(VmError::Contract("invalid closure code"))?;
        let version = read
            .field(1)?
            .as_int()
            .ok_or(VmError::Contract("invalid closure version"))? as u64;
        let f = self
            .program
            .package()
            .functions
            .get(fi as usize)
            .ok_or(VmError::Contract("foreign closure code"))?;
        if version != self.program.package().content_version
            || read.field(2)?.as_int() != Some(f.module.0 as i64)
            || read.len() != f.captures.len() as u32 + 3 + u32::from(bound)
            || (bound && !matches!(f.kind, FunctionKind::Native(_)))
        {
            return Err(VmError::Contract("foreign closure environment/version"));
        }
        Ok(CalleeRead {
            function: FunctionId(fi),
            target,
            script_receiver,
        })
    }
    pub(super) fn argument_contract(&self, source: ArgSource, index: u32) -> Option<TypeId> {
        let ArgSource::CheckedCaller { contract, .. } = source else {
            return None;
        };
        let TypeDef::Function { parameters, .. } = &self.program.package().types[contract.index()]
        else {
            unreachable!()
        };
        parameters.get(index as usize).copied()
    }

    pub(super) fn argument_work(&self, source: ArgSource, index: u32) -> u64 {
        1 + self
            .argument_contract(source, index)
            .map_or(0, |ty| 1 + self.type_checks.extra(ty))
    }

    pub(super) fn checked_argument(
        &self,
        source: ArgSource,
        index: u32,
    ) -> Result<(Value, Value), VmError> {
        let (name, value) = self.argument(source, index)?;
        if let Some(ty) = self.argument_contract(source, index)
            && (name.as_int() != Some(-1)
                || !self
                    .type_checks
                    .accepts(self.program.package(), &self.heap, ty, value)?)
        {
            return Err(HeapError::TypeMismatch.into());
        }
        Ok((name, value))
    }

    pub(super) fn argument(
        &self,
        source: ArgSource,
        index: u32,
    ) -> Result<(Value, Value), VmError> {
        match source {
            ArgSource::None => Err(VmError::Contract("external arguments already copied")),
            ArgSource::Await { frame, value } => {
                let Frame::Script(s) = self.active.frames.data[self.index(frame)?] else {
                    return Err(VmError::Contract("await argument source"));
                };
                Ok((Value::int(-1), self.slots.read_vm(at(s.regs, value.0))?))
            }
            ArgSource::Caller { frame, descriptor }
            | ArgSource::CheckedCaller {
                frame, descriptor, ..
            } => {
                let Frame::Script(s) = self.active.frames.data[self.index(frame)?] else {
                    return Err(VmError::Contract("argument source"));
                };
                let Descriptor::Call(desc) = &self.program.package().functions
                    [s.code.function.index()]
                .descriptors[descriptor.index()] else {
                    unreachable!()
                };
                match desc.arguments {
                    Arguments::Window(w) => {
                        // B01 verifies that names occupy the ordered window
                        // tail; copying each argument needs no name-list scan.
                        let positional = w.len as usize - desc.names.len();
                        let name = (index as usize)
                            .checked_sub(positional)
                            .map_or(-1, |i| i64::from(desc.names[i].name.0));
                        Ok((
                            Value::int(name),
                            self.slots.read_vm(at(s.regs, w.start.0 + index))?,
                        ))
                    }
                    Arguments::Packed(r) => {
                        let packed = self.slots.read_vm(at(s.regs, r.0))?;
                        Ok((
                            self.heap.get_field(packed, index * 2)?,
                            self.heap.get_field(packed, index * 2 + 1)?,
                        ))
                    }
                }
            }
            ArgSource::Native { frame, .. } => {
                let Frame::Native(n) = self.active.frames.data[self.index(frame)?] else {
                    unreachable!()
                };
                Ok((
                    Value::int(-1),
                    self.value(n.roots, self.native_callback_base() + index)?,
                ))
            }
            ArgSource::BuiltinCallback { frame } => self.builtin_callback_argument(frame, index),
            ArgSource::Prefix { frame, .. } => {
                let range = match self.active.frames.data[self.index(frame)?] {
                    Frame::Script(s) => s.bound,
                    Frame::Native(n) => n.bindings.unwrap_or(n.bound),
                };
                Ok((Value::int(-1), self.value(range, index)?))
            }
        }
    }
    pub(super) fn native_push_cost(&self, native: NativeId, count: u32) -> (u64, u64) {
        let package = self.program.package();
        let signature = package.natives[native.index()].signature;
        let needs_cells = self.native_parameters.data[native.index()].needs_cells;
        let layout = NativeLayout::new(&package.signatures[signature.index()], needs_cells, count);
        let (work, bytes) = self.window_push_cost(layout.windows() as u64, layout.values());
        (work + 3, bytes)
    }

    pub(super) fn push_native(
        &mut self,
        native: NativeId,
        source: ArgSource,
        count: u32,
        site: NativeSite,
    ) -> Result<(), VmError> {
        self.push_native_bound(native, source, count, site, None)
    }
    #[cfg_attr(not(feature = "profiling"), inline(always))]
    pub(super) fn push_native_bound(
        &mut self,
        native: NativeId,
        source: ArgSource,
        count: u32,
        site: NativeSite,
        receiver: Option<Value>,
    ) -> Result<(), VmError> {
        part_cost!(
            self.step_costs,
            CallPushNative,
            self.push_native_bound_inner(native, source, count, site, receiver)
        )
    }
    fn push_native_bound_inner(
        &mut self,
        native: NativeId,
        source: ArgSource,
        count: u32,
        site: NativeSite,
        receiver: Option<Value>,
    ) -> Result<(), VmError> {
        let signature = self.program.package().natives[native.index()].signature;
        let declared = self.program.package().signatures[signature.index()].effects;
        let pure = declared.0 & (Effects::HOST | Effects::WRITE | Effects::WAIT) == 0;
        // Calling a pure native is not itself an external side effect. Derived
        // callbacks retain their allocation mask and cannot admit an impure native.
        if (site.context.derived && !pure)
            || (site.effects.0 & Effects::HOST == 0 && (!pure || declared.0 & !site.effects.0 != 0))
        {
            return Err(VmError::Effect);
        }
        if self.active.frames.data.len() == self.limits.max_frames as usize
            || count > self.limits.max_arguments
        {
            return Err(VmError::Limit);
        }
        let sig = &self.program.package().signatures[signature.index()];
        let NativeParameters {
            has_defaults,
            needs_cells,
            ..
        } = self.native_parameters.data[native.index()];
        let argument_plan = if receiver.is_none() {
            if let ArgSource::Caller { frame, descriptor } = source {
                let Frame::Script(caller) = self.active.frames.data[self.index(frame)?] else {
                    unreachable!()
                };
                self.program
                    .native_call_plan(caller.code.function, descriptor)
                    .map(NativeArgumentPlan::Fixed)
            } else {
                None
            }
        } else if !needs_cells
            && sig.rest.is_none()
            && sig.parameters.len() == count as usize + 1
            && self.positional_native_source(source, count)
        {
            Some(NativeArgumentPlan::PositionalReceiver)
        } else {
            None
        };
        // A planned binding reads its admitted caller directly.
        let layout = NativeLayout::new(
            sig,
            needs_cells,
            if argument_plan.is_some() { 0 } else { count },
        );
        self.slots
            .admit_windows(&mut self.heap, layout.windows(), layout.values())?;
        let id = FrameId(self.serial()?);
        self.push_frame(|vm, windows| {
            let args = windows.open(vm, RootKind::Arguments, layout.arguments)?;
            let bound = windows.open(vm, RootKind::Arguments, layout.parameters)?;
            if let Some(value) = receiver {
                vm.put(bound, 0, value)?;
            }
            let bindings = if layout.needs_cells {
                Some(windows.open(vm, RootKind::Arguments, layout.parameters)?)
            } else {
                None
            };
            let roots = windows.open(vm, RootKind::NativeContinuation, NativeFrame::MIN_ROOTS)?;
            let frame = NativeFrame {
                inline_argument: false,
                argument_plan,
                id,
                await_activation: matches!(source, ArgSource::Await { .. }).then_some(id.0),
                native,
                signature,
                args,
                bound,
                bindings,
                module: site.module,
                has_defaults,
                roots,
                argument_count: count,
                receiver: receiver.is_some(),
                continuation_len: 0,
                continuation_active: false,
                continuation_version: 0,
                continuation_stage: 0,
                effects: Effects(site.effects.0 & declared.0),
                context: site.context,
                location: site.location,
                ret: site.ret,
                callback_fault: None,
                derived_output: None,
                fault_count: 0,
                pending_fault: None,
                phase: if argument_plan.is_some() {
                    NativePhase::PlannedCheck { source }
                } else {
                    NativePhase::Copy { source, index: 0 }
                },
            };
            Ok(Some(Frame::Native(frame)))
        })?;
        execution_count!(self, NativeFrames, 1);
        Ok(())
    }
    pub(super) fn positional_native_source(&self, source: ArgSource, count: u32) -> bool {
        #[cfg(test)]
        if !self.program.positional_native_plans() {
            return false;
        }
        let ArgSource::Caller { frame, descriptor } = source else {
            return false;
        };
        let Ok(index) = self.index(frame) else {
            return false;
        };
        let Frame::Script(caller) = self.active.frames.data[index] else {
            return false;
        };
        let Descriptor::Call(call) = &self.program.package().functions
            [caller.code.function.index()]
        .descriptors[descriptor.index()] else {
            return false;
        };
        call.names.is_empty()
            && matches!(call.arguments, Arguments::Window(window) if window.len == count)
    }
    /// Borrow the bound native arguments, including defaults and any receiver.
    pub fn host_arguments(&self, ticket: HostTicket) -> Result<&[Value], VmError> {
        Ok(self.ticket(ticket)?.bound_arguments(&self.slots)?)
    }

    /// Borrow bound arguments and the heap together. The arguments stay rooted
    /// in their native frame until the host releases this borrow and responds.
    pub fn host_arguments_and_heap(
        &mut self,
        ticket: HostTicket,
    ) -> Result<(&[Value], &mut Heap), VmError> {
        let arguments = self.ticket(ticket)?.bound_arguments(&self.slots)?;
        Ok((arguments, &mut self.heap))
    }

    /// Borrow only supplied arguments; omission remains distinct from explicit null.
    pub fn host_provided_arguments(
        &self,
        ticket: HostTicket,
    ) -> Result<ProvidedArguments<'_>, VmError> {
        self.ticket(ticket)?
            .provided_arguments(&self.slots, &self.program)
    }

    /// Split the existing argument roots from mutable heap access for a native
    /// operation. The callback cannot resume the VM or outlive the native frame.
    pub fn with_host_provided_arguments<T>(
        &mut self,
        ticket: HostTicket,
        body: impl FnOnce(&mut Heap, ProvidedArguments<'_>) -> T,
    ) -> Result<T, VmError> {
        let provided = self
            .ticket(ticket)?
            .provided_arguments(&self.slots, &self.program)?;
        Ok(body(&mut self.heap, provided))
    }
    pub fn host_continuation(&self, ticket: HostTicket) -> Result<&[Value], VmError> {
        Ok(self.ticket(ticket)?.continuation_values(&self.slots)?)
    }
    /// Original value of the current callback or continued-wait resume input.
    pub fn host_resume_value(&self, ticket: HostTicket) -> Result<Value, VmError> {
        let n = self.ticket(ticket)?;
        if !matches!(
            ticket.input,
            NativeInput::CallbackReturned
                | NativeInput::CallbackFault
                | NativeInput::WaitingReturned
                | NativeInput::WaitingFault
        ) {
            return Err(VmError::InvalidTicket);
        }
        self.value(n.roots, 0)
    }
    pub fn host_callback_fault(&self, ticket: HostTicket) -> Result<Option<FaultInfo>, VmError> {
        let n = self.ticket(ticket)?;
        n.callback_fault
            .map(|id| self.heap.fault_info(id).map_err(VmError::from))
            .transpose()
    }
    pub fn host_faults(&self, ticket: HostTicket) -> Result<&[Value], VmError> {
        let n = self.ticket(ticket)?;
        self.initialized_prefix(n.roots, self.native_fault_base(), n.fault_count)
    }
    pub fn host_callback_cause(&self, ticket: HostTicket) -> Result<Option<Value>, VmError> {
        let Some(info) = self.host_callback_fault(ticket)? else {
            return Ok(None);
        };
        Ok(self
            .heap
            .fault_causes(info.id)?
            .next(&self.heap)?
            .map(|c| c.value))
    }
    pub(super) fn make_ticket(
        &self,
        n: &NativeFrame,
        task: TaskIdentity,
        serial: u64,
        input: NativeInput,
    ) -> HostTicket {
        HostTicket {
            heap: self.heap.id(),
            epoch: self.heap.epoch(),
            serial,
            frame: n.id,
            task: task.id,
            native: n.native,
            signature: n.signature,
            abi_version: self.program.package().natives[n.native.index()].abi_version,
            owner: task.owner,
            location: n.location,
            input,
            context: n.context,
            effects: n.effects,
            await_activation: n.await_activation,
            continuation: if input == NativeInput::Entry {
                None
            } else {
                Some(ContinuationState {
                    version: n.continuation_version,
                    stage: n.continuation_stage,
                })
            },
        }
    }
    pub(super) fn select_ticket(&mut self, ticket: HostTicket) -> Result<NativeFrame, VmError> {
        self.select_task(ticket.task)?;
        self.ticket_frame(&self.active, ticket)
    }

    pub(super) fn ticket(&self, ticket: HostTicket) -> Result<NativeFrame, VmError> {
        let task = self.task(ticket.task).map_err(|_| VmError::InvalidTicket)?;
        self.ticket_frame(task, ticket)
    }
    pub(super) fn ticket_frame(
        &self,
        task: &TaskState,
        ticket: HostTicket,
    ) -> Result<NativeFrame, VmError> {
        if task.is_retiring() {
            return Err(VmError::InvalidTicket);
        }
        let identity = task.identity.ok_or(VmError::InvalidTicket)?;
        let Some(Frame::Native(frame)) = task.frames.data.last() else {
            return Err(VmError::InvalidTicket);
        };
        let NativePhase::Issued { serial, input } = frame.phase else {
            return Err(VmError::InvalidTicket);
        };
        if self.make_ticket(frame, identity, serial, input) != ticket {
            return Err(VmError::InvalidTicket);
        }
        Ok(*frame)
    }
    /// Accept a response at an exclusive safe point without running a callback.
    /// Payload counts retain their configured limits. Root growth can relocate
    /// the full execution pool (bounded by its configured capacity); it admits
    /// replacement buffers including old/new overlap before publication. This
    /// host entry has no slice work budget. Borrowed inputs and their actual root
    /// window are admitted before ticket consumption. Failed growth preserves
    /// the issued ticket and previous continuation for retry or cancellation.
    pub fn respond(
        &mut self,
        ticket: HostTicket,
        response: HostResponse<'_>,
    ) -> Result<(), VmError> {
        let mut n = self
            .select_ticket(ticket)
            .map_err(|_| VmError::InvalidTicket)?;
        match response {
            HostResponse::Ready(value) => return self.complete_native(n, Completion::Ready(value)),
            HostResponse::Error(new) => return self.complete_native(n, Completion::Error(new)),
            HostResponse::ForwardFault(id) => {
                return self.complete_native(n, Completion::ForwardFault(id));
            }
            HostResponse::Pending(wait) => {
                if wait != ticket.wait_id() {
                    return Err(VmError::InvalidWait);
                }
                // NoWait constrains actual waiting, not the native's signature mask.
                if no_wait(n.context) || n.effects.0 & Effects::WAIT == 0 {
                    self.native_fault(&mut n, FaultKind::Effect)?;
                } else {
                    n.phase = NativePhase::Waiting(wait);
                }
            }
            HostResponse::Continue(continuation) => {
                self.save_continuation(&mut n, continuation, None)?;
            }
            HostResponse::CallScript {
                closure,
                arguments,
                continuation,
            } => {
                self.save_continuation(&mut n, continuation, Some((closure, arguments)))?;
            }
        }
        *self.active.frames.data.last_mut().unwrap() = Frame::Native(n);
        Ok(())
    }

    // The caller has selected either an issued ticket or a pending wait. Only
    // completion of a wait can resume its own continuation before committing.
    pub(super) fn complete_native(
        &mut self,
        mut native: NativeFrame,
        result: Completion,
    ) -> Result<(), VmError> {
        let resume = matches!(native.phase, NativePhase::Waiting(_)) && native.continuation_active;
        let (value, fault) = match result {
            Completion::Ready(value) => (value, None),
            Completion::Error(new) => {
                self.check_new_fault(new)?;
                // A cause may require growth. Reject an invalid author value
                // before reserving that window, while the old roots still apply.
                if new.cause.is_some() {
                    self.heap.root_insertion_barrier(new.value)?;
                }
                let seed = FaultSeed {
                    kind: new.code.kind,
                    location: native.location,
                    fault: None,
                    explicit: new.cause,
                    author_value: true,
                    awaited: None,
                };
                (new.value, Some(seed))
            }
            Completion::ForwardFault(id) => {
                let (info, value) = self.held_native_fault(native, id)?;
                (value, Some(native.forwarded_fault(info, !resume)))
            }
        };

        // Resolve the fault and reserve its storage before replacing root 0.
        // The exclusive VM borrow keeps validated fault handles live until put.
        let pending = fault.and_then(FaultSeed::pending_root);
        if pending.is_some() {
            let len = self.native_pending_slot() + 1;
            self.slots.grow(&mut self.heap, native.roots, len)?;
        }
        self.put(native.roots, 0, value)?;
        if let Some(id) = pending {
            self.put(native.roots, self.native_pending_slot(), id.as_value())?;
        } else if fault.is_some() {
            self.clear_native_pending(native.roots)?;
        }
        native.pending_fault = fault;
        native.phase = match (resume, fault.is_some()) {
            (false, failed) => NativePhase::Commit(failed),
            (true, false) => NativePhase::Resume(NativeInput::WaitingReturned),
            (true, true) => NativePhase::WaitingFaultBuild,
        };
        *self.active.frames.data.last_mut().unwrap() = Frame::Native(native);
        Ok(())
    }

    pub fn respond_language_error(
        &mut self,
        ticket: HostTicket,
        kind: FaultKind,
        details: Value,
    ) -> Result<(), VmError> {
        let mut n = self
            .select_ticket(ticket)
            .map_err(|_| VmError::InvalidTicket)?;
        self.native_fault(&mut n, kind)?;
        self.put(n.roots, 0, details)?;
        *self.active.frames.data.last_mut().unwrap() = Frame::Native(n);
        Ok(())
    }
    fn save_continuation(
        &mut self,
        n: &mut NativeFrame,
        c: Continuation<'_>,
        callback: Option<(Value, &[Value])>,
    ) -> Result<(), VmError> {
        self.prepare_native_continuation(n, c, callback)?;
        for (i, &v) in c.values.iter().enumerate() {
            self.put(n.roots, NativeFrame::CONTINUATION_START + i as u32, v)?;
        }
        for i in c.values.len() as u32..n.continuation_len {
            self.put(n.roots, NativeFrame::CONTINUATION_START + i, Value::NULL)?;
        }
        self.write_native_faults(n, c.faults)?;
        n.continuation_active = true;
        n.continuation_len = c.values.len() as u32;
        n.continuation_version = c.version;
        n.continuation_stage = c.stage;
        if let Some((closure, arguments)) = callback {
            self.put(n.roots, 1, closure)?;
            for (i, &value) in arguments.iter().enumerate() {
                self.put(n.roots, self.native_callback_base() + i as u32, value)?;
            }
            n.phase = NativePhase::Callback {
                count: arguments.len() as u32,
            };
        } else {
            n.phase = NativePhase::Continue;
        }
        Ok(())
    }
}
