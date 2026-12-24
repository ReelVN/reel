//! Budgeted execution of the single shared verified-bytecode format.
//!
//! Values in frames, continuations and terminal deliveries are held in FrameSlots.
//! Host entry and continuation-resume tickets are distinct, single-use identities.
use crate::bytecode::*;
use crate::fault::{CodeLease, FaultData};
use crate::payload::{Bytes, Values};
use crate::root_ranges::{ChargedVec, Reservation};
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
mod frame_windows;
mod generators;
use generators::GeneratorAction;
#[cfg(test)]
mod generator_tests;
mod iterators;
mod member_hints;
mod method_bindings;
mod models;
mod native_leaf;
#[cfg(test)]
mod native_leaf_tests;
mod native_roots;
use native_leaf::NativeParameters;
mod reactive;
pub(crate) mod resume;
pub(crate) mod snapshot;
mod state;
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

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct FaultSeed {
    kind: FaultKind,
    location: Location,
    fault: Option<FaultId>,
    explicit: Option<FaultId>,
    author_value: bool,
    awaited: Option<(FaultId, u64)>,
}
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
enum BuildPhase {
    ErrorValue,
    Envelope,
    Stack(u32),
    Cause,
    Awaited,
    Complete,
}
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct FaultBuild {
    frame: FrameId,
    seed: FaultSeed,
    phase: BuildPhase,
    implicit: Option<FaultId>,
    event: u64,
}
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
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
    Default {
        frame: FrameId,
        parameter: u32,
        call: Pc,
    },
    Native {
        frame: FrameId,
    },
    NativeDefault {
        frame: FrameId,
        parameter: u32,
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
            | Self::Default { frame, call, .. }
            | Self::Class { frame, call }
            | Self::BuiltinCallback { frame, call }
            | Self::ReactiveRead { frame, call } => Some((frame, Some(call))),
            Self::Generator { frame, call, .. } => Some((frame, Some(call))),
            Self::Native { frame } | Self::NativeDefault { frame, .. } => Some((frame, None)),
        }
    }
}
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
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
    Prefix {
        frame: FrameId,
    },
}
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
enum ScriptPhase {
    GeneratorCreate,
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
        closing: bool,
    },
    Search(builtins::SearchWork),
    Sort(builtins::SortWork),
    Class(classes::ClassStep),
    Copy {
        source: ArgSource,
        index: u32,
    },
    Rest,
    Bind(ArgumentBinding),
    Defaults {
        parameter: u32,
    },
    DefaultCall {
        parameter: u32,
        function: FunctionId,
    },
    Parameter {
        parameter: u32,
        storage: BindingStorage,
    },
    Install {
        binding: u32,
    },
    Body,
    Constant(constants::ConstantWork),
    DefaultConstant {
        parameter: u32,
        work: constants::ConstantWork,
    },
    Spread(collections::SpreadCapture),
    DictSpread(collections::DictSpread),
    KeyPath {
        index: u32,
    },
    DictValidate,
    DictScan,
    HostMethod {
        object: Reg,
        dest: Reg,
    },
    Builtin(builtins::BuiltinCall),
    Bulk(builtins::BulkWork),
    TextBuiltin(builtins::TextWork),
    Sequence {
        dest: Reg,
        window: RegWindow,
        index: u32,
        tuple: bool,
    },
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
    EqualityCleanup {
        dest: Reg,
        negated: bool,
        result: Result<bool, FaultKind>,
    },
    Exit {
        origin: Pc,
        reason: ExitReason,
        skip: Option<RegionId>,
    },
    ExitApply {
        origin: Pc,
        reason: ExitReason,
        handler: Option<HandlerTarget>,
    },
    Release {
        reason: ExitReason,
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
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
enum ExitReason {
    Return,
    GeneratorClose { logical_id: u64, activation: u64 },
    Throw(FaultSeed),
    Leave(Pc),
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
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
}

pub(super) trait SlotTarget: Copy {
    fn slot_read(self, vm: &Vm, index: u32) -> Result<Value, HeapError>;
    fn slot_write(self, vm: &mut Vm, index: u32, value: Value) -> Result<(), HeapError>;
    fn slot_clear(self, vm: &mut Vm, index: u32) -> Result<(), HeapError>;
}

impl SlotTarget for StackSlice {
    #[inline(always)]
    fn slot_read(self, vm: &Vm, index: u32) -> Result<Value, HeapError> {
        self.read_from(&vm.active.stack, index)
    }

    #[inline(always)]
    fn slot_write(self, vm: &mut Vm, index: u32, value: Value) -> Result<(), HeapError> {
        if index >= self.len {
            return Err(HeapError::OutOfBounds);
        }
        if vm.heap.gc_marking() {
            vm.heap.shade_value(value);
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

#[derive(Clone, Copy)]
pub(super) enum AnySlot {
    Stack(StackSlice),
    Range(RootRangeToken),
}

impl SlotTarget for AnySlot {
    #[inline(always)]
    fn slot_read(self, vm: &Vm, index: u32) -> Result<Value, HeapError> {
        match self {
            Self::Stack(s) => s.slot_read(vm, index),
            Self::Range(r) => r.slot_read(vm, index),
        }
    }
    #[inline(always)]
    fn slot_write(self, vm: &mut Vm, index: u32, value: Value) -> Result<(), HeapError> {
        match self {
            Self::Stack(s) => s.slot_write(vm, index, value),
            Self::Range(r) => r.slot_write(vm, index, value),
        }
    }
    #[inline(always)]
    fn slot_clear(self, vm: &mut Vm, index: u32) -> Result<(), HeapError> {
        match self {
            Self::Stack(s) => s.slot_clear(vm, index),
            Self::Range(r) => r.slot_clear(vm, index),
        }
    }
}

impl SlotTarget for RootRangeToken {
    #[inline(always)]
    fn slot_read(self, vm: &Vm, index: u32) -> Result<Value, HeapError> {
        vm.slots.read_vm(at(self, index))
    }

    #[inline(always)]
    fn slot_write(self, vm: &mut Vm, index: u32, value: Value) -> Result<(), HeapError> {
        vm.slots.write_vm(&mut vm.heap, at(self, index), value)
    }

    #[inline(always)]
    fn slot_clear(self, vm: &mut Vm, index: u32) -> Result<(), HeapError> {
        vm.slots.clear_vm(&mut vm.heap, at(self, index))
    }
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct ScriptFrame {
    id: FrameId,
    code: CodeRef,
    module: ModuleInstanceId,
    pc: Pc,
    #[serde(skip)]
    instruction_end: Pc,
    #[serde(skip)]
    member_symbol: Option<SymbolId>,
    #[serde(skip)]
    instruction: Option<Instruction>,
    #[serde(skip)]
    instruction_pc: Pc,
    stack_base: u32,
    regs: StackSlice,
    env: StackSlice,
    args: StackSlice,
    bound: StackSlice,
    argument_count: u32,
    closure: bool,
    shared_parameters: bool,
    // Shared prefix Cells belong to the binder that prepared them, while this
    // frame's code, captures, locals and diagnostics retain its lexical module.
    parameter_module: ModuleInstanceId,
    effects: Effects,
    context: ContextFlags,
    ret: ReturnTo,
    phase: ScriptPhase,
    dict_work: Option<DictWork>,
    generator: bool,
}
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
enum NativePhase {
    PlannedCheck {
        source: ArgSource,
    },
    PlannedCopy {
        source: ArgSource,
        index: u32,
    },
    Copy {
        source: ArgSource,
        index: u32,
    },
    Rest,
    Bind(ArgumentBinding),
    Defaults {
        parameter: u32,
    },
    Parameter {
        parameter: u32,
        storage: BindingStorage,
    },
    DefaultCall {
        parameter: u32,
        function: FunctionId,
    },
    DefaultConstant {
        parameter: u32,
        work: constants::ConstantWork,
    },
    Project {
        index: u32,
        input: NativeInput,
    },
    Issue(NativeInput),
    Issued {
        serial: u64,
        input: NativeInput,
    },
    Waiting(WaitId),
    Continue,
    Callback {
        count: u32,
    },
    Resume(NativeInput),
    CallbackFaultBuild,
    WaitingFaultBuild,
    Commit(bool),
    Release(bool),
}
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
enum NativeArgumentPlan {
    Fixed(u32),
    PositionalReceiver,
}
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct NativeFrame {
    // A standard derived commit borrows its sole argument from callback root 1.
    inline_argument: bool,
    argument_plan: Option<NativeArgumentPlan>,
    id: FrameId,
    native: NativeId,
    signature: SignatureId,
    args: RootRangeToken,
    bound: RootRangeToken,
    bindings: Option<RootRangeToken>,
    module: ModuleInstanceId,
    has_defaults: bool,
    roots: RootRangeToken,
    argument_count: u32,
    receiver: bool,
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
    phase: NativePhase,
    await_activation: Option<u64>,
}
impl NativeFrame {
    fn root_count(self) -> u64 {
        3 + u64::from(self.bindings.is_some())
    }
}
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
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
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct Unwind {
    frame: FrameId,
    origin: Pc,
    reason: ExitReason,
    region: RegionId,
    value: RootRangeToken,
    replacement_event: Option<u64>,
}
#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct Terminal {
    id: DeliveryId,
    fault: Option<FaultSeed>,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct CaughtFault {
    frame: FrameId,
    region: RegionId,
    info: FaultSeed,
    activation: u64,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
struct TaskIdentity {
    id: TaskId,
    owner: RootOwner,
}

impl TaskIdentity {
    // Frame windows belong to the VM until their budgeted cleanup. The host
    // can revoke its own roots without invalidating any executing frame.
    fn frame_owner(self) -> RootOwner {
        RootOwner(u64::MAX - 1 - self.id.serial)
    }
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
enum Cancellation {
    None,
    Cooperative,
    Retire(Retirement),
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
enum Retirement {
    Task,
    CancelCallback(FrameId),
    ReturnCallback(FrameId),
}

/// One shared heap/module set, with independently owned task state machines.
struct TaskState {
    stack: Vec<Value>,
    open: Vec<Value>,
    frames: ChargedVec<Frame>,
    unwinds: ChargedVec<Unwind>,
    caught: ChargedVec<CaughtFault>,
    equality_cursors: ChargedVec<u32>,
    equality_roots: RootRangeToken,
    delivery: RootRangeToken,
    identity: Option<TaskIdentity>,
    terminal: Option<Terminal>,
    cancellation: Cancellation,
    fault_build: Option<FaultBuild>,
    blocked: Option<ResourceBlocked>,
    abort_equality: bool,
    model_copy: Option<models::ModelCopy>,
}
impl TaskState {
    fn is_retiring(&self) -> bool {
        matches!(self.cancellation, Cancellation::Retire(_))
    }
}

/// Task selection swaps bounded state owners; all registered windows remain in
/// the single FrameSlots provider. Field order deallocates before budget refunds.
pub struct Vm {
    program: Rc<CodeLease>,
    code_window: crate::bytecode::CodeWindow,
    slots: FrameSlots,
    active: TaskState,
    // The selected slot owns its state through active. Only that slot is
    // empty in tasks, so selection moves no root windows or frame buffers.
    tasks: ChargedVec<Option<TaskState>>,
    // Serial order makes identity queries independent of the pooled task layout.
    task_index: ChargedVec<(u64, usize)>,
    active_slot: usize,
    wait_revision: u64,
    scratch: ChargedVec<Value>,
    text_scratch: ChargedVec<u8>,
    native_parameters: ChargedVec<NativeParameters>,
    native_values: ChargedVec<(FunctionId, u32)>,
    type_checks: Rc<types::TypeChecks>,
    init_symbol: Option<SymbolId>,
    globals: RootRangeToken,
    constants: RootRangeToken,
    constant_cache: ChargedVec<Option<crate::slots::HeapKey>>,
    member_hints: member_hints::MemberHints,
    dict_queries: collections::query_cache::Queries,
    class_member_hints: member_hints::MemberHints<{ member_hints::CLASS_SLOTS }>,
    class_ic: member_hints::ClassIc,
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
use call_plans::InstructionPlan;
mod instructions;
mod loading;
mod meter;
use meter::Meter;
mod native_calls;
mod scalars;
mod script_body;
mod script_execution;
mod script_frames;
mod script_preparation;
mod script_step;
mod task_control;
mod upvalues;

impl Vm {
    pub fn program(&self) -> &VerifiedProgram {
        &self.program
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
    pub fn gc_step(&mut self, budget: GcBudget) -> Result<GcProgress, HeapError> {
        // The selected task leaves a hole at its original slot. Never reorder
        // or compact the stacks under an incremental collector's cursor.
        self.heap
            .gc_step_impl(budget, Some(self.slots.roots()), |i| {
                let task = self.tasks.data.get(i / 2)?.as_ref().unwrap_or(&self.active);
                Some(if i % 2 == 0 { &task.stack } else { &task.open })
            })
    }
    pub fn stats(&self) -> VmStats {
        let mut frames = self.active.frames.data.len();
        let mut unwinds = self.active.unwinds.data.len();
        let mut comparison_depth = self.active.equality_cursors.data.len();
        for task in self.tasks.data.iter().flatten() {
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
            compact_derived_starts: 0,
            derived_outputs: self.derived_outputs,
            compact_derived_outputs: 0,
            usage: self.last_usage,
            heap: self.heap.stats(),
            slots: self.slots.stats(),
            program_bytes: self.program.charge.bytes(),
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
    fn binding_location(&self, s: ScriptFrame) -> Location {
        let mut current = s;
        let mut index = self.index(s.id).unwrap_or(0);
        loop {
            match current.ret {
                ReturnTo::Default { frame, .. } => {
                    if index > 0
                        && let Frame::Script(parent) = self.active.frames.data[index - 1]
                        && parent.id == frame
                    {
                        current = parent;
                        index -= 1;
                    } else {
                        return self.loc(current.code, current.pc);
                    }
                }
                ReturnTo::Register { frame, call, .. }
                | ReturnTo::Class { frame, call }
                | ReturnTo::BuiltinCallback { frame, call }
                | ReturnTo::ReactiveRead { frame, call } => {
                    return match index.checked_sub(1).map(|i| self.active.frames.data[i]) {
                        Some(Frame::Script(parent)) if parent.id == frame => {
                            self.loc(parent.code, call)
                        }
                        _ => self.loc(current.code, current.pc),
                    };
                }
                ReturnTo::Generator { frame, call, .. } => {
                    return match index.checked_sub(1).map(|i| self.active.frames.data[i]) {
                        Some(Frame::Script(parent)) if parent.id == frame => {
                            self.loc(parent.code, call)
                        }
                        _ => self.loc(current.code, current.pc),
                    };
                }
                ReturnTo::Native { frame } | ReturnTo::NativeDefault { frame, .. } => {
                    return match index.checked_sub(1).map(|i| self.active.frames.data[i]) {
                        Some(Frame::Native(n)) if n.id == frame => n.location,
                        _ => self.loc(current.code, current.pc),
                    };
                }
                ReturnTo::Delivery => return self.loc(current.code, current.pc),
            }
        }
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
        regs.slot_read(self, reg.0).map_err(heap_fault)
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
        regs.slot_write(self, reg.0, v).map_err(heap_fault)
    }
    #[inline(always)]
    fn value(&self, r: impl SlotTarget, i: u32) -> Result<Value, VmError> {
        Ok(r.slot_read(self, i)?)
    }
    #[inline(always)]
    fn put(&mut self, r: impl SlotTarget, i: u32, v: Value) -> Result<(), VmError> {
        Ok(r.slot_write(self, i, v)?)
    }
    #[inline(always)]
    fn clear(&mut self, r: impl SlotTarget, i: u32) -> Result<(), VmError> {
        Ok(r.slot_clear(self, i)?)
    }
    #[inline(always)]
    fn is_initialized(&self, r: impl SlotTarget, i: u32) -> bool {
        r.slot_read(self, i).is_ok()
    }
    #[inline]
    fn borrow_stack_window(
        &self,
        slice: StackSlice,
        start: u32,
        len: u32,
    ) -> Result<&[Value], HeapError> {
        let end = start
            .checked_add(len)
            .filter(|&n| n <= slice.len)
            .ok_or(HeapError::OutOfBounds)?;
        let raw = &self.active.stack[(slice.base + start) as usize..(slice.base + end) as usize];
        if raw.iter().any(|v| v.is_uninit()) {
            return Err(HeapError::UninitializedSlot);
        }
        Ok(raw)
    }
    #[inline]
    fn alloc_stack_slice(&mut self, len: u32) -> Result<StackSlice, VmError> {
        let base = self.active.stack.len();
        let new_len = base
            .checked_add(len as usize)
            .ok_or(VmError::Heap(HeapError::WindowCapacity))?;
        if new_len > self.limits.slots.max_capacity as usize {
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
        // The exclusive Vm borrow keeps Heap/provider ownership stable across
        // clock calls and read-only validators. Native tickets leave after Drop.
        let root_access = self.slots.begin_vm_access(&self.heap);
        let result = self.run(&mut meter, &mut now);
        drop(root_access);
        self.code_window = crate::bytecode::CodeWindow::default();
        self.cumulative_instructions += u64::from(meter.usage.instructions);
        self.cumulative_work += meter.usage.work;
        self.last_usage = meter.usage;
        result
    }
    fn run(&mut self, m: &mut Meter, now: &mut impl FnMut() -> u64) -> Result<RunOutcome, VmError> {
        self.active.blocked = None;
        loop {
            if let Some(blocked) = self.active.blocked {
                return Ok(RunOutcome::ResourceBlocked(blocked));
            }
            if let Some(t) = self.active.terminal {
                return Ok(if t.fault.is_some() {
                    RunOutcome::Fault(t.id)
                } else {
                    RunOutcome::Returned(t.id)
                });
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
            if self.active.abort_equality {
                if !m.take(0, 3, 0) {
                    return Ok(RunOutcome::BudgetYield(m.usage));
                }
                if !self.active.equality_cursors.data.is_empty() {
                    let depth = self.active.equality_cursors.data.len() as u32 - 1;
                    self.clear(self.active.equality_roots, depth * 2)?;
                    self.clear(self.active.equality_roots, depth * 2 + 1)?;
                    self.active.equality_cursors.data.pop();
                } else {
                    self.active.abort_equality = false;
                }
                continue;
            }
            if matches!(self.active.cancellation, Cancellation::Cooperative) {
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
                    phase: BuildPhase::ErrorValue,
                    implicit,
                    event: self.serial()?,
                });
                continue;
            }
            if matches!(self.active.frames.data.last(), Some(Frame::Script(frame)) if !matches!(frame.phase, ScriptPhase::Body))
            {
                if !self.script_execution_block(m, now)? {
                    return Ok(RunOutcome::BudgetYield(m.usage));
                }
                continue;
            }
            let scalar = self.scalar_step_clocked(m, now)?;
            match scalar {
                scalars::ScalarStep::Done => continue,
                scalars::ScalarStep::Budget => return Ok(RunOutcome::BudgetYield(m.usage)),
                scalars::ScalarStep::General | scalars::ScalarStep::Body(_) => {}
            }
            match self.active.frames.data.last() {
                Some(Frame::Script(source)) => {
                    let depth = self.active.frames.data.len();
                    let mut working;
                    if !{
                        working = self.script_working_copy(source);
                        match scalar {
                            scalars::ScalarStep::Body(opcode) => {
                                self.script_body_decoded_step(&mut working, m, opcode)
                            }
                            _ => self.script_step(&mut working, m),
                        }
                    }? || !self.script_block(&mut working, m, depth, now)?
                    {
                        return Ok(RunOutcome::BudgetYield(m.usage));
                    }
                }
                Some(Frame::Native(n)) => {
                    if let Some(out) = {
                        let n = *n;
                        self.native_step(n, m)
                    }? {
                        return Ok(out);
                    }
                }
                None => return Err(VmError::Idle),
            }
        }
    }
    fn preparation_fault(&mut self, s: &mut ScriptFrame, kind: FaultKind) -> Result<(), VmError> {
        self.put(s.env, 1, Value::NULL)?;
        self.clear(s.env, 2)?;
        s.phase = ScriptPhase::Release {
            reason: ExitReason::Throw(FaultSeed {
                fault: None,
                explicit: None,
                author_value: false,
                awaited: None,
                kind,
                location: self.binding_location(*s),
            }),
        };
        Ok(())
    }
    fn native_fault(&mut self, n: &mut NativeFrame, kind: FaultKind) -> Result<(), VmError> {
        self.put(n.roots, 0, Value::NULL)?;
        self.clear_native_pending(n.roots)?;
        n.pending_fault = Some(FaultSeed {
            fault: None,
            explicit: None,
            author_value: false,
            awaited: None,
            kind,
            location: n.location,
        });
        n.phase = NativePhase::Commit(true);
        Ok(())
    }
}
fn at(range: RootRangeToken, index: u32) -> RangePosition {
    RangePosition { range, index }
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
            | HeapError::RootRangeCapacity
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
fn unary(op: Opcode, v: Value) -> Result<Value, FaultKind> {
    Ok(match op {
        Opcode::Not => Value::bool(!v.as_bool().ok_or(FaultKind::Type)?),
        Opcode::BitNot => Value::int(!v.as_int().ok_or(FaultKind::Type)?),
        Opcode::Pos if matches!(v.tag(), ValueTag::Int | ValueTag::Float) => v,
        Opcode::Neg => {
            if let Some(i) = v.as_int() {
                Value::int(i.checked_neg().ok_or(FaultKind::Overflow)?)
            } else {
                Value::float(-v.as_float().ok_or(FaultKind::Type)?)
            }
        }
        _ => return Err(FaultKind::Type),
    })
}
fn number_matches(subject: Value, literal: &Const) -> bool {
    subject.numeric_cmp(literal.numeric_value().expect("verified numeric literal"))
        == Some(Ordering::Equal)
}

fn binary(op: Opcode, a: Value, b: Value) -> Result<Value, FaultKind> {
    use Opcode::*;
    if matches!(op, Eq | Ne) {
        let equal = if matches!(a.tag(), ValueTag::Int | ValueTag::Float)
            && matches!(b.tag(), ValueTag::Int | ValueTag::Float)
        {
            a.numeric_cmp(b) == Some(Ordering::Equal)
        } else {
            a.same_bits(b)
        };
        return Ok(Value::bool(if op == Eq { equal } else { !equal }));
    }
    if matches!(op, Lt | Le | Gt | Ge) {
        if !matches!(a.tag(), ValueTag::Int | ValueTag::Float)
            || !matches!(b.tag(), ValueTag::Int | ValueTag::Float)
        {
            return Err(FaultKind::Type);
        }
        let order = a.numeric_cmp(b);
        return Ok(Value::bool(match op {
            Lt => order == Some(Ordering::Less),
            Le => matches!(order, Some(Ordering::Less | Ordering::Equal)),
            Gt => order == Some(Ordering::Greater),
            Ge => matches!(order, Some(Ordering::Greater | Ordering::Equal)),
            _ => unreachable!(),
        }));
    }
    if let (Some(x), Some(y)) = (a.as_int(), b.as_int()) {
        return Ok(Value::int(match op {
            Add => x.checked_add(y).ok_or(FaultKind::Overflow)?,
            Sub => x.checked_sub(y).ok_or(FaultKind::Overflow)?,
            Mul => x.checked_mul(y).ok_or(FaultKind::Overflow)?,
            Div | Rem => {
                if y == 0 {
                    return Err(FaultKind::DivisionByZero);
                }
                if x == i64::MIN && y == -1 {
                    return Err(FaultKind::Overflow);
                }
                if op == Div { x / y } else { x % y }
            }
            BitAnd => x & y,
            BitOr => x | y,
            BitXor => x ^ y,
            Shl | Shr => {
                if !(0..64).contains(&y) {
                    return Err(FaultKind::Type);
                }
                if op == Shl {
                    x.wrapping_shl(y as u32)
                } else {
                    x >> y
                }
            }
            _ => return Err(FaultKind::Type),
        }));
    }
    let numeric = |v: Value| {
        v.as_float()
            .or_else(|| v.as_int().map(|n| n as f64))
            .ok_or(FaultKind::Type)
    };
    let (x, y) = (numeric(a)?, numeric(b)?);
    Ok(Value::float(match op {
        Add => x + y,
        Sub => x - y,
        Mul => x * y,
        Div | Rem => {
            if y == 0.0 {
                return Err(FaultKind::DivisionByZero);
            }
            if op == Div { x / y } else { x % y }
        }
        _ => return Err(FaultKind::Type),
    }))
}

#[cfg(test)]
fn test_pc(vm: &Vm, function: u32, ordinal: u32) -> Pc {
    let code = &vm.program.package().functions[function as usize].code;
    Pc(code.indexed_iter().nth(ordinal as usize).map_or_else(
        || {
            assert_eq!(ordinal as usize, code.len());
            code.end_pc()
        },
        |item| item.unwrap().0,
    ) as u32)
}

#[cfg(test)]
mod native_plan_tests;
