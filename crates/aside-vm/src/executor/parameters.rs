//! Script parameters bind into the register prefix. Natives retain a host argument window.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct CallArguments {
    pub source: ArgSource,
    pub copied: u32,
    pub binding: ArgumentBinding,
    pub parameter: u32,
    // Supplied arguments are checked when bound. Receivers and pool defaults bypass that step.
    check_value: bool,
    pub literal: Option<constants::ConstantWork>,
}

impl CallArguments {
    pub fn new(source: ArgSource, prefix: u32) -> Self {
        Self {
            source,
            copied: 0,
            binding: ArgumentBinding::new(prefix),
            parameter: 0,
            check_value: prefix != 0,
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
        let result = loop {
            let step = match self.bind_call(top, &mut cursor, meter) {
                Ok(step) => step,
                Err(error) => {
                    match &mut self.active.frames.data[top] {
                        Frame::Script(s) => s.set_pending(Some(Pending::Arguments(cursor))),
                        Frame::Native(n) => n.action = NativeAction::Arguments(cursor),
                    }
                    return Err(error);
                }
            };
            if !matches!(step, ArgumentStep::More) || !meter.next_short_step() {
                break step;
            }
        };
        let progressed = !matches!(result, ArgumentStep::Blocked);
        match &mut self.active.frames.data[top] {
            Frame::Script(s) => {
                let mut s = s.take_for_resume();
                s.set_pending(Some(Pending::Arguments(cursor)));
                match result {
                    ArgumentStep::Ready(Err(kind)) => self.preparation_fault(&mut s, kind)?,
                    ArgumentStep::Ready(Ok(())) => {
                        self.active.stack.truncate(s.args.base as usize);
                        s.args = StackSlice::EMPTY;
                        s.set_pending(None);
                    }
                    _ => {}
                }
                self.publish_script_frame(top, &mut s);
            }
            Frame::Native(n) => {
                let mut n = **n;
                match result {
                    ArgumentStep::Ready(Err(kind)) => self.native_fault(&mut n, kind)?,
                    ArgumentStep::Ready(Ok(())) => {
                        n.action = NativeAction::Invoke(NativeInput::Entry)
                    }
                    _ => n.action = NativeAction::Arguments(cursor),
                }
                let Frame::Native(slot) = &mut self.active.frames.data[top] else {
                    unreachable!()
                };
                **slot = n;
            }
        }
        Ok(progressed)
    }

    fn bind_call(
        &mut self,
        top: usize,
        c: &mut CallArguments,
        m: &mut Meter,
    ) -> Result<ArgumentStep<()>, VmError> {
        use ArgumentStep::*;
        let (signature, count, args, native_info) = match &self.active.frames.data[top] {
            Frame::Script(s) => (
                self.program.package().functions[s.code.function.index()].signature,
                s.argument_count,
                s.args,
                None,
            ),
            Frame::Native(n) => (n.signature, n.argument_count, n.args, Some(**n)),
        };
        let sig = &self.program.package().signatures[signature.index()];
        let fixed = sig.parameters.len() as u32;
        let bound = match &self.active.frames.data[top] {
            Frame::Script(s) => StackSlice {
                base: s.regs.base,
                len: fixed + u32::from(sig.rest.is_some()),
            },
            Frame::Native(n) => n.bound,
        };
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
            return Ok(
                match self.bind_argument_step(
                    signature,
                    bound,
                    args,
                    &mut c.binding,
                    m,
                    native_info.is_some(),
                )? {
                    Ready(Ok(())) => More,
                    result => result,
                },
            );
        }
        if let Some(n) = native_info
            && !n.has_defaults
            && !c.check_value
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
        if !self.is_initialized(bound, i) {
            match p.default {
                Some(ParameterDefault::Inline) => {
                    if !m.take(0, 1, 0) {
                        return Ok(Blocked);
                    }
                    c.parameter += 1;
                }
                Some(ParameterDefault::Constant(id)) => {
                    let Some(n) = native_info else {
                        unreachable!()
                    };
                    let roots = n.roots;
                    let slots = [0, 1];
                    if let Some(work) = &mut c.literal {
                        match self.constant_step(roots, slots, work, m)? {
                            constants::ConstantStep::Blocked => return Ok(Blocked),
                            constants::ConstantStep::Pending => return Ok(More),
                            constants::ConstantStep::Fault(kind) => return Ok(Ready(Err(kind))),
                            constants::ConstantStep::Ready(value) => {
                                self.put(bound, i, value)?;
                                self.finish_constant(roots, slots)?;
                                c.literal = None;
                                c.check_value = true;
                                return Ok(More);
                            }
                        }
                    }
                    let load = self.plan_constant(id);
                    let bytes = load.allocation_bytes(&self.heap);
                    if !m.admits(0, 2, bytes) {
                        return Ok(Blocked);
                    }
                    let load = load.fetch(self)?;
                    m.commit(0, 2, bytes);
                    match self.start_constant(load, roots, slots) {
                        Ok(Some(value)) => {
                            self.put(bound, i, value)?;
                            c.check_value = true;
                        }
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
        let cell = if let Frame::Script(s) = &self.active.frames.data[top]
            && self.program.package().functions[s.code.function.index()]
                .bindings
                .get(i as usize)
                .is_some_and(|b| {
                    matches!(b.initialization, BindingInitialization::Parameter(_))
                        && matches!(b.storage, BindingStorage::Cell(_))
                }) {
            Some(self.contract(ModuleId(s.module.0), p.ty, p.mutable))
        } else {
            None
        };
        let bytes = if cell.is_some() {
            crate::cell::CELL_BYTES
        } else {
            0
        };
        let check = c.check_value || i == fixed;
        let work = if check {
            3 + self.type_checks.extra(p.ty)
        } else {
            1
        };
        if !m.take(0, work, bytes) {
            return Ok(Blocked);
        }
        let input = self.value(bound, i)?;
        if check && let Err(kind) = self.check_type(p.ty, input) {
            return Ok(Ready(Err(kind)));
        }
        c.check_value = false;
        if let Some(contract) = cell {
            let handle = match self.heap.alloc_language_cell(contract) {
                Ok(cell) => cell,
                Err(e) => return Ok(Ready(Err(heap_fault(e)))),
            };
            self.heap.cell_initialize(handle, input)?;
            self.put(bound, i, handle)?;
        }
        c.parameter += 1;
        Ok(More)
    }
}
