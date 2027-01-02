//! Budgeted execution of the single shared verified-bytecode format.
//!
//! Each task owns a single value stack, plus its open captures and pending results.
//! Host entry and continuation-resume tickets are distinct, single-use identities.
use crate::budget::{ChargedVec, Reservation};
use crate::bytecode::*;
use crate::fault::{CodeLease, FaultData};
use crate::payload::{Bytes, Values};
use crate::*;
use std::cmp::Ordering;
use std::rc::Rc;

mod api;
mod arguments;
use arguments::{ArgumentBinding, ArgumentStep, ParameterNames};
mod awaitables;
mod builtins;
mod call_sites;
mod calls;
pub use call_sites::{HostCallSite, HostCallSites};
mod classes;
use calls::NativeSite;
#[cfg(test)]
mod collection_tests;
mod collections;
mod constants;
mod function_cache;
mod generators;
use generators::{GeneratorAction, GeneratorResume};
#[cfg(test)]
mod generator_tests;
mod iterators;
mod member_hints;
pub(crate) use member_hints::DictHint;
mod method_bindings;
mod models;
#[cfg(test)]
mod native_leaf_tests;
mod native_roots;
#[derive(Clone, Copy, Debug)]
pub(super) struct NativeParameters {
    pub(super) has_defaults: bool,
    pub(super) read_only_leaf: Option<ReadOnlyLeaf>,
}
mod reactive;
#[cfg(test)]
mod reactive_tests;
mod text;
use crate::type_checks as types;
use builtins::Builtin;
use collections::{DictAction, DictWork};
#[cfg(test)]
mod callback_tests;
#[cfg(test)]
mod cancellation_tests;
#[cfg(test)]
mod exit_tests;
mod faults;
mod parameters;
#[cfg(test)]
mod review_tests;
pub use api::*;

#[derive(Clone, Copy)]
struct FaultSeed {
    kind: FaultKind,
    location: Location,
    fault: Option<FaultId>,
    explicit: Option<FaultId>,
    value_ready: bool,
    awaited: Option<(FaultId, u64)>,
}
#[derive(Clone, Copy)]
struct FaultBuild {
    frame: FrameId,
    seed: FaultSeed,
    stack_index: u32,
    implicit: Option<FaultId>,
    event: u64,
}
#[derive(Clone, Copy)]
enum ReturnTo {
    Generator {
        frame: FrameId,
        call: Pc,
        action: GeneratorAction,
    },
    BuiltinCallback {
        frame: FrameId,
        call: Pc,
    },
    Class {
        frame: FrameId,
        call: Pc,
    },
    Delivery,
    Register {
        frame: FrameId,
        reg: Reg,
        call: Pc,
    },
    Native {
        frame: FrameId,
    },
    ReactiveRead {
        frame: FrameId,
        call: Pc,
    },
}
impl ReturnTo {
    fn caller(self) -> Option<(FrameId, Option<Pc>)> {
        match self {
            Self::Delivery => None,
            Self::Register { frame, call, .. }
            | Self::Class { frame, call }
            | Self::BuiltinCallback { frame, call }
            | Self::ReactiveRead { frame, call } => Some((frame, Some(call))),
            Self::Generator { frame, call, .. } => Some((frame, Some(call))),
            Self::Native { frame } => Some((frame, None)),
        }
    }
}
#[derive(Clone, Copy)]
enum ArgSource {
    BuiltinCallback {
        frame: FrameId,
    },
    None,
    Await {
        frame: FrameId,
        value: Reg,
    },
    Caller {
        frame: FrameId,
        descriptor: DescriptorId,
    },
    CheckedCaller {
        frame: FrameId,
        descriptor: DescriptorId,
        contract: TypeId,
    },
    Native {
        frame: FrameId,
    },
}
#[derive(Clone, Copy)]
// Only unfinished language operations keep data here. Uninterrupted instructions
// execute directly from the PC. No cursor controls task scheduling.
enum Pending {
    Arguments(CallArguments),
    GeneratorCapture {
        part: u32,
        index: u32,
        created: bool,
    },
    GeneratorStart {
        action: GeneratorAction,
        call: Pc,
    },
    GeneratorRestore {
        part: u32,
        index: u32,
        resume: GeneratorResume,
    },
    Search(builtins::SearchWork),
    Sort(builtins::SortWork),
    Class(classes::ClassStep),
    Constant(constants::ConstantWork),
    Literal {
        dest: Reg,
        descriptor: DescriptorId,
        index: u32,
    },
    Spread(collections::SpreadCapture),
    DictSpread(collections::DictSpread),
    KeyPath {
        index: u32,
    },
    Dictionary,
    HostMethod {
        object: Reg,
        dest: Reg,
    },
    Builtin(builtins::BuiltinCall),
    Bulk(builtins::BulkWork),
    TextBuiltin(builtins::TextWork),
    TextPush {
        builder: Reg,
        input: Reg,
        offset: u32,
    },
    TextFinish {
        dest: Reg,
        input: Reg,
        offset: u32,
        version: u64,
        utf8: text::Utf8,
    },
    Concat {
        dest: Reg,
        left: Reg,
        right: Reg,
        offset: u32,
    },
    Equality {
        dest: Reg,
        negated: bool,
    },
    Exit {
        // Binding errors bypass handlers in code that has not started yet.
        origin: Option<Pc>,
        reason: ExitReason,
        skip: Option<RegionId>,
    },
    Predicate(builtins::PredicateWork),
    EntryFactory {
        call: builtins::BuiltinCall,
        waiting: bool,
    },
    PropertyInput {
        bytes: [[u8; 32]; 2],
        len: u8,
    },
}
#[derive(Clone, Copy)]
enum ExitReason {
    Return,
    GeneratorClose { logical_id: u64, activation: u64 },
    Throw(FaultSeed),
    Leave(Pc),
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct StackSlice {
    pub base: u32,
    pub len: u32,
}

impl StackSlice {
    pub const EMPTY: Self = Self { base: 0, len: 0 };

    #[inline(always)]
    fn read_from(self, stack: &[Value], index: u32) -> Result<Value, HeapError> {
        if index >= self.len {
            return Err(HeapError::OutOfBounds);
        }
        let value = stack[(self.base + index) as usize];
        if value.is_uninit() {
            Err(HeapError::UninitializedSlot)
        } else {
            Ok(value)
        }
    }

    fn window(self, stack: &[Value], start: u32, len: u32) -> Result<&[Value], HeapError> {
        let end = start
            .checked_add(len)
            .filter(|&n| n <= self.len)
            .ok_or(HeapError::OutOfBounds)?;
        let values = &stack[(self.base + start) as usize..(self.base + end) as usize];
        if values.iter().any(|v| v.is_uninit()) {
            return Err(HeapError::UninitializedSlot);
        }
        Ok(values)
    }

    #[inline(always)]
    fn slot_read(self, vm: &Vm, index: u32) -> Result<Value, HeapError> {
        self.read_from(&vm.active.stack, index)
    }

    #[inline(always)]
    fn slot_write(self, vm: &mut Vm, index: u32, value: Value) -> Result<(), HeapError> {
        if index >= self.len {
            return Err(HeapError::OutOfBounds);
        }
        vm.active.stack[(self.base + index) as usize] = value;
        Ok(())
    }

    #[inline(always)]
    fn slot_clear(self, vm: &mut Vm, index: u32) -> Result<(), HeapError> {
        if index >= self.len {
            return Err(HeapError::OutOfBounds);
        }
        vm.active.stack[(self.base + index) as usize] = Value::UNINIT;
        Ok(())
    }
}

#[derive(Clone, Copy, Default)]
struct ScriptContinuation {
    pending: Option<Pending>,
    dict_work: Option<DictWork>,
}

#[derive(Clone)]
struct ScriptFrame {
    id: FrameId,
    code: CodeRef,
    module: ModuleInstanceId,
    pc: Pc,
    instruction_end: Pc,
    member_symbol: Option<SymbolId>,
    stack_base: u32,
    regs: StackSlice,
    env: StackSlice,
    args: StackSlice,
    argument_count: u32,
    closure: bool,
    effects: Effects,
    context: ContextFlags,
    ret: ReturnTo,
    cold: Option<ScriptContinuation>,
    generator: bool,
}

impl ScriptFrame {
    #[inline]
    fn pending(&self) -> Option<Pending> {
        self.cold.as_ref().and_then(|c| c.pending)
    }

    #[inline]
    fn pending_mut(&mut self) -> Option<&mut Pending> {
        self.cold.as_mut().and_then(|c| c.pending.as_mut())
    }

    #[inline]
    fn has_pending(&self) -> bool {
        self.cold.as_ref().is_some_and(|c| c.pending.is_some())
    }

    #[inline]
    fn set_pending(&mut self, pending: Option<Pending>) {
        match (self.cold.as_mut(), pending) {
            (Some(cold), Some(p)) => cold.pending = Some(p),
            (Some(cold), None) => {
                cold.pending = None;
                if cold.dict_work.is_none() {
                    self.cold = None;
                }
            }
            (None, Some(p)) => {
                self.cold = Some(ScriptContinuation {
                    pending: Some(p),
                    dict_work: None,
                });
            }
            (None, None) => {}
        }
    }

    #[inline]
    fn dict_work(&self) -> Option<DictWork> {
        self.cold.as_ref().and_then(|c| c.dict_work)
    }

    #[inline]
    fn dict_work_mut(&mut self) -> Option<&mut DictWork> {
        self.cold.as_mut().and_then(|c| c.dict_work.as_mut())
    }

    #[inline]
    fn set_dict_work(&mut self, dict_work: Option<DictWork>) {
        match (self.cold.as_mut(), dict_work) {
            (Some(cold), Some(w)) => cold.dict_work = Some(w),
            (Some(cold), None) => {
                cold.dict_work = None;
                if cold.pending.is_none() {
                    self.cold = None;
                }
            }
            (None, Some(w)) => {
                self.cold = Some(ScriptContinuation {
                    pending: None,
                    dict_work: Some(w),
                });
            }
            (None, None) => {}
        }
    }

    #[inline]
    fn take_for_resume(&mut self) -> Self {
        Self {
            cold: self.cold.take(),
            ..self.body_unchecked()
        }
    }

    #[inline]
    fn body_unchecked(&self) -> Self {
        Self {
            id: self.id,
            code: self.code,
            module: self.module,
            pc: self.pc,
            instruction_end: self.instruction_end,
            member_symbol: self.member_symbol,
            stack_base: self.stack_base,
            regs: self.regs,
            env: self.env,
            args: self.args,
            argument_count: self.argument_count,
            closure: self.closure,
            effects: self.effects,
            context: self.context,
            ret: self.ret,
            cold: None,
            generator: self.generator,
        }
    }
}
#[derive(Clone, Copy)]
enum NativeAction {
    Arguments(CallArguments),
    Invoke(NativeInput),
    Callback { count: u32 },
    Return,
}
#[derive(Clone, Copy)]
struct NativeFrame {
    positional_start: Option<u32>,
    id: FrameId,
    native: NativeId,
    signature: SignatureId,
    args: StackSlice,
    bound: StackSlice,
    module: ModuleInstanceId,
    has_defaults: bool,
    roots: StackSlice,
    faults: StackSlice,
    argument_count: u32,
    continuation_len: u32,
    continuation_active: bool,
    continuation_version: u64,
    continuation_stage: u64,
    effects: Effects,
    context: ContextFlags,
    location: Location,
    ret: ReturnTo,
    callback_fault: Option<FaultId>,
    derived_output: Option<Value>,
    fault_count: u32,
    pending_fault: Option<FaultSeed>,
    action: NativeAction,
    await_activation: Option<u64>,
}
#[derive(Clone)]
enum Frame {
    Script(ScriptFrame),
    Native(NativeFrame),
}
impl Frame {
    fn id(&self) -> FrameId {
        match self {
            Self::Script(s) => s.id,
            Self::Native(n) => n.id,
        }
    }
}
#[derive(Clone, Copy)]
struct Unwind {
    frame: FrameId,
    origin: Pc,
    reason: ExitReason,
    region: RegionId,
    value: [Value; 2],
    replacement_event: Option<u64>,
}
#[derive(Clone, Copy)]
enum Execution {
    Running,
    HostCall { serial: u64 },
    Waiting(WaitId),
    Fault(DeliveryId, FaultSeed),
    Done(DeliveryId),
}
impl Execution {
    fn terminal(self) -> Option<Terminal> {
        match self {
            Self::Done(id) => Some(Terminal { id, fault: None }),
            Self::Fault(id, fault) => Some(Terminal {
                id,
                fault: Some(fault),
            }),
            _ => None,
        }
    }
}

struct Terminal {
    id: DeliveryId,
    fault: Option<FaultSeed>,
}

#[derive(Clone, Copy)]
struct CaughtFault {
    frame: FrameId,
    region: RegionId,
    info: FaultSeed,
    activation: u64,
}

#[derive(Clone, Copy)]
struct TaskIdentity {
    id: TaskId,
    owner: RootOwner,
}

#[derive(Clone, Copy)]
enum Cancellation {
    None,
    Cooperative,
    Retire(Retirement),
}

#[derive(Clone, Copy)]
enum Retirement {
    Task,
    CancelCallback(FrameId),
    ReturnCallback(FrameId),
}

/// One shared heap/module set, with independently owned task state machines.
struct TaskState {
    stack: Vec<Value>,
    open: Vec<Value>,
    // Keep native calls and continuations inline. A warmed task must not
    // allocate while switching between a derived read and its native callee.
    frames: ChargedVec<Frame>,
    unwinds: ChargedVec<Unwind>,
    caught: ChargedVec<CaughtFault>,
    equality_cursors: ChargedVec<u32>,
    equality_roots: Vec<[Value; 2]>,
    delivery: [Value; 2],
    identity: Option<TaskIdentity>,
    execution: Execution,
    cancellation: Cancellation,
    fault_build: Option<FaultBuild>,
    blocked: Option<ResourceBlocked>,
    model_copy: Option<models::ModelCopy>,
    deferred_work: u64,
}
impl TaskState {
    fn roots(&self, part: usize) -> Option<&[Value]> {
        Some(match part {
            0 => &self.stack,
            1 => &self.open,
            2 => &self.delivery,
            3 => self.equality_roots.as_flattened(),
            _ => &self.unwinds.data.get(part - 4)?.value,
        })
    }

    fn push_comparison(&mut self, left: Value, right: Value, offset: u32) {
        self.equality_roots.push([left, right]);
        self.equality_cursors.data.push(offset);
    }

    fn pop_comparison(&mut self) {
        self.equality_cursors.data.pop();
        self.equality_roots.pop();
    }

    fn clear_comparison(&mut self) {
        self.equality_cursors.data.clear();
        self.equality_roots.clear();
    }

    fn is_retiring(&self) -> bool {
        matches!(self.cancellation, Cancellation::Retire(_))
    }
}

/// Shared program and heap with independently resumable task stacks.
pub struct Vm {
    program: Rc<CodeLease>,
    functions: function_cache::FunctionCache,
    active: TaskState,
    // The selected slot owns its state through active. Only that slot is
    // empty in tasks, so selection moves no root windows or frame buffers.
    tasks: ChargedVec<Option<TaskState>>,
    // Serial order makes identity queries independent of the pooled task layout.
    task_index: ChargedVec<(u64, usize)>,
    wait_revision: u64,
    scratch: ChargedVec<Value>,
    text_scratch: ChargedVec<u8>,
    native_parameters: ChargedVec<NativeParameters>,
    native_values: ChargedVec<(FunctionId, u32)>,
    type_checks: Rc<types::TypeChecks>,
    init_symbol: Option<SymbolId>,
    globals: Vec<Value>,
    constants: Vec<Value>,
    constant_cache: ChargedVec<Option<(ConstId, crate::slots::ObjRef)>>,
    member_hints: member_hints::MemberHints,
    class_members: member_hints::ClassMembers,
    call_sites: call_plans::CallSites,
    method_bindings: method_bindings::MethodBindings,
    heap: Heap,
    limits: VmLimits,
    control_charge: Reservation,
    next_id: u64,
    native_entries: u64,
    native_binding_hits: u64,
    native_binding_misses: u64,
    script_binding_hits: u64,
    script_binding_misses: u64,
    native_resumes: u64,
    slices: u64,
    cumulative_instructions: u64,
    cumulative_work: u64,
    derived_starts: u64,
    derived_outputs: u64,

    last_usage: SliceUsage,
}
mod body_operations;
mod call_plans;
mod completion;
mod instructions;
mod loading;
mod meter;
use meter::Meter;
mod native_calls;
mod scalars;
mod script_body;
mod script_frames;
use parameters::CallArguments;
mod script_step;
mod snapshot;
pub use snapshot::VmSnapshot;
mod task_control;
mod upvalues;

impl Vm {
    pub fn program(&self) -> &VerifiedProgram {
        &self.program
    }
    /// Read the current value of an initialized module global cell.
    pub fn global_value(&self, module: ModuleId, global: GlobalId) -> Result<Value, HeapError> {
        let binding = self
            .program
            .global_binding(module, global)
            .map_err(|_| HeapError::InvalidHandle)?;
        let cell = *self
            .globals
            .get(binding.offset as usize)
            .ok_or(HeapError::OutOfBounds)?;
        self.heap.cell_read(cell)
    }
    /// Find an initialized module-level Class value by its canonical `module::Name`.
    pub fn class_by_name(&self, full_name: &str) -> Option<Value> {
        let (module_path, name) = full_name.rsplit_once("::")?;
        let p = self.program.package();
        let mut offset = 0usize;
        for m in &p.modules {
            let matches_module = p.symbols[m.path.index()] == module_path;
            for g in &m.globals {
                if matches_module && p.symbols[g.name.index()] == name {
                    let cell = *self.globals.get(offset)?;
                    let value = self.heap.cell_read(cell).ok()?;
                    if self.heap.class_name(value).ok().flatten().as_deref() == Some(full_name) {
                        return Some(value);
                    }
                }
                offset += 1;
            }
        }
        None
    }
    pub fn limits(&self) -> VmLimits {
        self.limits
    }
    /// Slice count and quota usage recorded by the most recent `run_slice` call.
    /// Reads stored counters in constant time without traversing tasks.
    #[inline]
    pub fn last_slice_usage(&self) -> (u64, SliceUsage) {
        (self.slices, self.last_usage)
    }
    pub fn task_id(&self) -> Option<TaskId> {
        self.active
            .identity
            .or_else(|| {
                self.tasks
                    .data
                    .iter()
                    .flatten()
                    .find_map(|task| task.identity)
            })
            .map(|task| task.id)
    }
    /// Current instruction or native call site, available without allocating a
    /// fault record. A task without execution frames has no current location.
    pub fn task_location(&self, task: TaskId) -> Result<Option<Location>, VmError> {
        Ok(self
            .task(task)?
            .frames
            .data
            .last()
            .map(|frame| match frame {
                Frame::Script(script) => self.loc(script.code, script.pc),
                Frame::Native(native) => native.location,
            }))
    }
    pub fn is_idle(&self) -> bool {
        self.task_index.data.is_empty()
    }
    pub fn heap(&self) -> &Heap {
        &self.heap
    }
    /// Allocation/mutation access for host results. Collection must use Vm::gc_step.
    pub fn heap_mut(&mut self) -> &mut Heap {
        &mut self.heap
    }
    pub fn begin_collection(&mut self) -> Result<(), HeapError> {
        self.heap.begin_collection()
    }
    /// Trace VM roots and advance collection within the supplied budget.
    pub fn gc_step(&mut self, budget: GcBudget) -> Result<GcProgress, HeapError> {
        self.collect_step(budget, false)
    }

    fn collect_step(&mut self, budget: GcBudget, mark_only: bool) -> Result<GcProgress, HeapError> {
        let active = &self.active;
        let tasks = &self.tasks.data;
        self.heap
            .gc_step_impl(budget, mark_only, 1 + tasks.len(), |group, part| {
                if group == 0 {
                    return match part {
                        0 => Some(&self.globals),
                        1 => Some(&self.constants),
                        _ => None,
                    };
                }
                tasks[group - 1].as_ref().unwrap_or(active).roots(part)
            })
    }

    pub fn stats(&self) -> VmStats {
        let mut stack_values = self.active.stack.len();
        let mut frames = self.active.frames.data.len();
        let mut unwinds = self.active.unwinds.data.len();
        let mut comparison_depth = self.active.equality_cursors.data.len();
        for task in self.tasks.data.iter().flatten() {
            stack_values += task.stack.len();
            frames += task.frames.data.len();
            unwinds += task.unwinds.data.len();
            comparison_depth += task.equality_cursors.data.len();
        }
        VmStats {
            frames: frames as u32,
            unwinds: unwinds as u32,
            comparison_depth: comparison_depth as u32,
            native_entries: self.native_entries,
            native_binding_hits: self.native_binding_hits,
            native_binding_misses: self.native_binding_misses,
            script_binding_hits: self.script_binding_hits,
            script_binding_misses: self.script_binding_misses,
            native_resumes: self.native_resumes,
            slices: self.slices,
            cumulative_instructions: self.cumulative_instructions,
            cumulative_work: self.cumulative_work,
            derived_starts: self.derived_starts,
            derived_outputs: self.derived_outputs,
            usage: self.last_usage,
            heap: self.heap.stats(),
            stack_values,
            program_bytes: self.program.charge.bytes(),
            function_cache_bytes: self.functions.charge.bytes(),
            function_loads: self.functions.loads,
            function_evictions: self.functions.evictions,
            control_bytes: self.control_charge.bytes(),
        }
    }
    fn serial(&mut self) -> Result<u64, VmError> {
        let id = self.next_id;
        self.next_id = self.next_id.checked_add(1).ok_or(VmError::Limit)?;
        Ok(id)
    }
    #[inline]
    fn index(&self, id: FrameId) -> Result<usize, VmError> {
        // Explicit stack return/argument targets are the current frame or its
        // immediate caller. No per-register or per-call map/linear search.
        let len = self.active.frames.data.len();
        if len > 0 && self.active.frames.data[len - 1].id() == id {
            return Ok(len - 1);
        }
        if len > 1 && self.active.frames.data[len - 2].id() == id {
            return Ok(len - 2);
        }
        Err(VmError::Contract("missing immediate caller"))
    }
    fn loc(&self, code: CodeRef, pc: Pc) -> Location {
        Location {
            code,
            pc,
            source: self.program.source_at(code.function, pc),
        }
    }
    fn binding_location(&self, s: &ScriptFrame) -> Location {
        if let Some((frame, pc)) = s.ret.caller()
            && let Ok(index) = self.index(frame)
        {
            match &self.active.frames.data[index] {
                Frame::Script(parent) => return self.loc(parent.code, pc.unwrap_or(parent.pc)),
                Frame::Native(n) => return n.location,
            }
        }
        self.loc(s.code, s.pc)
    }
    fn contract(&self, module: ModuleId, ty: TypeId, mutable: bool) -> CellContract {
        let kind = match self.program.package().types[ty.index()] {
            TypeDef::Builtin(kind) => kind,
            _ => BuiltinType::Any,
        };
        CellContract {
            mutable,
            ty: kind,
            type_id: Some(ty),
            module,
            code_version: self.program.package().content_version,
            module_version: self.program.package().content_version,
        }
    }
    #[inline]
    fn check_type(&self, ty: TypeId, value: Value) -> Result<(), FaultKind> {
        if self
            .type_checks
            .accepts(self.program.package(), &self.heap, ty, value)
            .map_err(heap_fault)?
        {
            Ok(())
        } else {
            Err(FaultKind::Type)
        }
    }
    #[inline(always)]
    fn read(&self, regs: StackSlice, reg: Reg) -> Result<Value, FaultKind> {
        regs.slot_read(self, reg.operand()).map_err(heap_fault)
    }
    #[inline(always)]
    fn read_pair(
        &self,
        regs: StackSlice,
        first: u32,
        second: u32,
    ) -> Result<(Value, Value), FaultKind> {
        let a = regs.slot_read(self, first).map_err(heap_fault)?;
        let b = regs.slot_read(self, second).map_err(heap_fault)?;
        Ok((a, b))
    }
    #[inline(always)]
    fn write(&mut self, regs: StackSlice, reg: Reg, v: Value) -> Result<(), FaultKind> {
        regs.slot_write(self, reg.operand(), v).map_err(heap_fault)
    }
    #[inline(always)]
    fn value(&self, r: StackSlice, i: u32) -> Result<Value, VmError> {
        Ok(r.slot_read(self, i)?)
    }
    #[inline(always)]
    fn put(&mut self, r: StackSlice, i: u32, v: Value) -> Result<(), VmError> {
        Ok(r.slot_write(self, i, v)?)
    }
    #[inline(always)]
    fn clear(&mut self, r: StackSlice, i: u32) -> Result<(), VmError> {
        Ok(r.slot_clear(self, i)?)
    }
    #[inline(always)]
    fn is_initialized(&self, r: StackSlice, i: u32) -> bool {
        r.slot_read(self, i).is_ok()
    }
    #[inline]
    fn alloc_stack_slice(&mut self, len: u32) -> Result<StackSlice, VmError> {
        let base = self.active.stack.len();
        let new_len = base
            .checked_add(len as usize)
            .ok_or(VmError::Heap(HeapError::WindowCapacity))?;
        if new_len > self.limits.max_stack_values as usize {
            return Err(VmError::Heap(HeapError::WindowCapacity));
        }
        self.active.stack.resize(new_len, Value::UNINIT);
        Ok(StackSlice {
            base: base as u32,
            len,
        })
    }
    pub fn run_slice(
        &mut self,
        task: TaskId,
        budget: SliceBudget,
        mut now: impl FnMut() -> u64,
    ) -> Result<RunOutcome, VmError> {
        self.select_task(task)?;
        self.slices += 1;
        let mut meter = Meter::new(budget);
        meter.charge_extra_work(std::mem::take(&mut self.active.deferred_work));
        let result = match self.run(&mut meter, &mut now) {
            Err(VmError::Source(e)) if e.kind() == std::io::ErrorKind::WouldBlock => {
                Ok(RunOutcome::ResourceBlocked(ResourceBlocked {
                    task,
                    resource: BlockedResource::Program,
                    current: 0,
                    required: 1,
                    progressed: meter.usage.consumed_budget(),
                }))
            }
            result => result,
        };
        self.active.deferred_work = meter.deferred_work;
        self.cumulative_instructions += u64::from(meter.usage.instructions);
        self.cumulative_work += meter.usage.work;
        self.last_usage = meter.usage;
        result
    }
    fn run(&mut self, m: &mut Meter, now: &mut impl FnMut() -> u64) -> Result<RunOutcome, VmError> {
        // Keep the final mark pass stable across short slices. Only gc_step
        // crosses the weak cutoff, so a host can still publish pending inputs.
        if self.heap.has_final_mark_work(self.tasks.data.len())
            && (matches!(self.active.execution, Execution::Running)
                || !matches!(self.active.cancellation, Cancellation::None))
        {
            while self.heap.has_final_mark_work(self.tasks.data.len()) {
                if m.deadline_reached(now) || !m.admits(0, 1, 0) {
                    return Ok(RunOutcome::BudgetYield(m.usage));
                }
                let units = (m.budget.work - m.usage.work).min(128) as u32;
                let progress = self.collect_step(
                    GcBudget {
                        units,
                        ..Default::default()
                    },
                    true,
                )?;
                assert!(m.take(0, u64::from(progress.units), 0));
            }
        }
        self.active.blocked = None;
        loop {
            if m.deferred_work != 0 {
                m.usage.required_work = m.deferred_work;
                return Ok(RunOutcome::BudgetYield(m.usage));
            }
            if let Some(blocked) = self.active.blocked {
                return Ok(RunOutcome::ResourceBlocked(blocked));
            }
            match self.active.execution {
                Execution::Running => {}
                Execution::HostCall { serial } => {
                    let Some(Frame::Native(native)) = self.active.frames.data.last() else {
                        unreachable!()
                    };
                    let NativeAction::Invoke(input) = native.action else {
                        unreachable!()
                    };
                    return Ok(RunOutcome::HostCall(self.make_ticket(
                        native,
                        self.active.identity.unwrap(),
                        serial,
                        input,
                    )));
                }
                Execution::Waiting(id) => return Ok(RunOutcome::Waiting(id)),
                Execution::Fault(id, _) => return Ok(RunOutcome::Fault(id)),
                Execution::Done(id) => return Ok(RunOutcome::Returned(id)),
            }
            if m.deadline_reached(now) {
                return Ok(RunOutcome::BudgetYield(m.usage));
            }
            if let Cancellation::Retire(target) = self.active.cancellation {
                if !self.retire_step(target, m)? {
                    return Ok(RunOutcome::BudgetYield(m.usage));
                }
                continue;
            }
            if self.active.fault_build.is_some() {
                if !self.track_capacity_step(m, Self::fault_build_step)? {
                    return Ok(RunOutcome::BudgetYield(m.usage));
                }
                continue;
            }
            // A resumed generator's handlers must see the full saved environment.
            // A fresh generator has not entered any protected range yet.
            if matches!(self.active.cancellation, Cancellation::Cooperative)
                && !matches!(self.active.frames.data.last(),Some(Frame::Script(s))
                        if matches!(s.pending(), Some(Pending::GeneratorRestore {resume: GeneratorResume::Next | GeneratorResume::Close, ..})))
            {
                if !m.take(
                    0,
                    2 * self.active.frames.data.len() as u64 + self.program_lookup_work() + 3,
                    0,
                ) {
                    return Ok(RunOutcome::BudgetYield(m.usage));
                }
                self.seed_cancellation()?;
                self.active.cancellation = Cancellation::None;
                continue;
            }
            if let Some((frame, seed)) = self.unbuilt_fault() {
                if !m.take(0, self.active.caught.data.len() as u64 + 1, 0) {
                    return Ok(RunOutcome::BudgetYield(m.usage));
                }
                let implicit = if seed.explicit.is_none() {
                    self.active
                        .caught
                        .data
                        .iter()
                        .max_by_key(|c| c.activation)
                        .and_then(|c| c.info.fault)
                } else {
                    None
                };
                self.active.fault_build = Some(FaultBuild {
                    frame,
                    seed,
                    stack_index: 0,
                    implicit,
                    event: self.serial()?,
                });
                continue;
            }
            if self.functions.paged()
                && let Some(Frame::Script(s)) = self.active.frames.data.last()
            {
                self.functions
                    .select(s.code.function, &self.active, &self.tasks.data)?;
            }
            let progressed = match self.active.frames.data.last_mut() {
                Some(Frame::Script(s)) if matches!(s.pending(), Some(Pending::Arguments(_))) => {
                    let Some(Pending::Arguments(cursor)) = s.pending() else {
                        unreachable!()
                    };
                    self.track_capacity_step(m, |vm, m| vm.prepare_call(cursor, m))?
                }
                Some(Frame::Native(n)) if matches!(n.action, NativeAction::Arguments(_)) => {
                    let NativeAction::Arguments(cursor) = n.action else {
                        unreachable!()
                    };
                    self.track_capacity_step(m, |vm, m| vm.prepare_call(cursor, m))?
                }
                Some(Frame::Script(s)) if s.has_pending() => {
                    let mut frame = s.take_for_resume();
                    self.resume_script(&mut frame, m)?
                }
                Some(Frame::Script(s)) => {
                    let mut frame = s.body();
                    self.run_body_loop(&mut frame, m, now)?
                }
                Some(Frame::Native(n)) => {
                    let frame = *n;
                    self.track_capacity_step(m, |vm, m| vm.run_native(frame, m))?
                }
                None => return Err(VmError::Idle),
            };
            if !progressed {
                return Ok(RunOutcome::BudgetYield(m.usage));
            }
        }
    }
    fn preparation_fault(&mut self, s: &mut ScriptFrame, kind: FaultKind) -> Result<(), VmError> {
        self.put(s.env, 1, Value::NULL)?;
        self.clear(s.env, 2)?;
        let location = self.binding_location(s);
        s.set_pending(Some(Pending::Exit {
            origin: None,
            skip: None,
            reason: ExitReason::Throw(FaultSeed {
                fault: None,
                explicit: None,
                value_ready: false,
                awaited: None,
                kind,
                location,
            }),
        }));
        Ok(())
    }
    fn native_fault(&mut self, n: &mut NativeFrame, kind: FaultKind) -> Result<(), VmError> {
        self.put(n.roots, 0, Value::NULL)?;
        self.clear_native_pending(n.roots)?;
        n.pending_fault = Some(FaultSeed {
            fault: None,
            explicit: None,
            value_ready: false,
            awaited: None,
            kind,
            location: n.location,
        });
        n.action = NativeAction::Return;
        Ok(())
    }
}
fn inherit(parent: ContextFlags, child: Context) -> ContextFlags {
    let c = ContextFlags::from(child);
    ContextFlags {
        no_wait: parent.no_wait || c.no_wait,
        init: parent.init || c.init,
        derived: parent.derived || c.derived,
    }
}
fn no_wait(context: ContextFlags) -> bool {
    context.no_wait || context.init || context.derived
}
fn heap_fault(e: HeapError) -> FaultKind {
    match e {
        HeapError::UninitializedSlot | HeapError::UninitializedCell => FaultKind::Uninitialized,
        HeapError::UninitializedField => FaultKind::UninitializedField,
        HeapError::ConstructionFailed => FaultKind::ConstructionFailed,
        HeapError::ReadOnly => FaultKind::ReadOnly,
        HeapError::TypeMismatch | HeapError::WrongKind | HeapError::PropertyInput(_) => {
            FaultKind::Type
        }
        HeapError::AlreadyInitialized => FaultKind::AlreadyInitialized,
        HeapError::InvalidHandle | HeapError::RetiredHost | HeapError::BindingCycle => {
            FaultKind::InvalidState
        }
        _ => FaultKind::Resource,
    }
}
fn language_fault(e: VmError) -> Result<FaultKind, VmError> {
    match e {
        VmError::Effect => Ok(FaultKind::Effect),
        VmError::Limit => Ok(FaultKind::Resource),
        VmError::Contract("invalid argument name") => Ok(FaultKind::Type),
        VmError::Heap(
            h @ (HeapError::UninitializedSlot
            | HeapError::UninitializedField
            | HeapError::ConstructionFailed
            | HeapError::UninitializedCell
            | HeapError::AlreadyInitialized
            | HeapError::ReadOnly
            | HeapError::TypeMismatch
            | HeapError::WrongKind
            | HeapError::OutOfBounds
            | HeapError::ObjectCapacity
            | HeapError::RootCapacity
            | HeapError::WindowCapacity
            | HeapError::AllocationFailure
            | HeapError::OperationLimit { .. }
            | HeapError::ResourceLimit { .. }),
        ) => Ok(heap_fault(h)),
        other => Err(other),
    }
}
fn vm_fault(e: VmError) -> FaultKind {
    match e {
        VmError::Effect => FaultKind::Effect,
        VmError::Heap(e) => heap_fault(e),
        _ => FaultKind::Resource,
    }
}
fn number_matches(heap: &Heap, subject: Value, literal: &Const) -> bool {
    heap.number(subject)
        .and_then(|n| n.compare(literal.numeric_value()?))
        == Some(Ordering::Equal)
}

#[inline]
fn scalar_eq(heap: &Heap, a: Value, b: Value) -> bool {
    if matches!(a.tag(), ValueTag::Int | ValueTag::Float) {
        heap.numeric_cmp(a, b) == Some(Ordering::Equal)
    } else {
        a.same_bits(b)
    }
}

#[cfg(test)]
fn test_pc(vm: &Vm, function: u32, ordinal: u32) -> Pc {
    let code = &vm.program.package().functions[function as usize].code;
    Pc(code.indexed_iter().nth(ordinal as usize).map_or_else(
        || {
            assert_eq!(ordinal as usize, code.len());
            code.end_pc()
        },
        |item| item.0,
    ) as u32)
}
