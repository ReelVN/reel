//! One control-flow analysis shared by compiler metadata production and verification.
use super::*;
use crate::bytecode::{self as bc, InstructionSequence};
use std::ops::{Index, IndexMut};

/// Derived current-code continuation layout. Numeric slots never enter saved descriptors.
#[derive(Clone, Debug)]
pub struct SiteLayout {
    pub after_call: Pc,
    pub result: Reg,
    pub live: Vec<BindingId>,
    pub cells: Vec<BindingId>,
    pub initialized_dead: Vec<BindingId>,
    pub work_units: u64,
    pub capacity_bytes: usize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Known {
    Unknown,
    Function(FunctionId),
    Array(Pc),
}

struct Op {
    pc: Pc,
    end: Pc,
    instruction: bc::Instruction,
    next: [u32; 2],
    next_count: u8,
    incoming: Option<(Pc, Pc)>,
    block_entry: Pc,
    operand: Known,
}
impl Op {
    fn successors(&self) -> impl ExactSizeIterator<Item = usize> + Clone {
        self.next[..self.next_count as usize]
            .iter()
            .map(|&to| to as usize)
    }
}

/// Shared control-flow and binding facts for every continuation site in one function.
pub struct FlowAnalysis<'a> {
    program: &'a bc::VerifiedProgram,
    function: FunctionId,
    ops: Vec<Op>,
    live: Matrix,
    reachable: Vec<bool>,
    bindings: Matrix,
    /// Work and temporary storage charged once for this function.
    pub work_units: u64,
    pub capacity_bytes: usize,
}

/// Derive live bindings and initialized lexical cells at a verified call or await boundary.
/// `prepare` is supplied only for a point; return sites resume after the call.
/// Trusted host declarations resolve typed method calls in read-only preparation.
pub fn analyze_site(
    program: &bc::VerifiedProgram,
    function: FunctionId,
    prepare: Option<Pc>,
    call: Pc,
    host_types: &[crate::HostTypeSupport],
    limits: ResumeLimits,
) -> Result<SiteLayout, ResumeError> {
    let mut budget = Verification::new(limits);
    let flow = prepare_flow(program, function, &mut budget).map_err(|e| e.at(function, call))?;
    let mut site = flow.site_in(prepare, call, host_types, &mut budget)?;
    site.work_units = budget.work;
    site.capacity_bytes = budget.bytes;
    Ok(site)
}
pub(crate) fn prepare_flow<'a>(
    program: &'a bc::VerifiedProgram,
    function: FunctionId,
    b: &mut Verification,
) -> Result<FlowAnalysis<'a>, ResumeError> {
    let (start_work, start_bytes) = (b.work, b.bytes);
    let f = program
        .package()
        .functions
        .get(function.index())
        .ok_or_else(|| ResumeError::new("resume function index"))?;
    if f.kind != bc::FunctionKind::Plain || !f.captures.is_empty() {
        return Err(ResumeError::new(
            "resume flow requires a plain function without captures",
        ));
    }
    let registers = f.register_count as usize;
    let count = f.bindings.len();
    admit_scratch(f.code.len(), registers, count, b)?;
    let mut ops = Vec::new();
    reserve(&mut ops, f.code.len())?;
    for item in f.code.ranged_iter() {
        b.work(1)?;
        let (range, instruction) = item.map_err(|e| ResumeError::new(e.to_string()))?;
        ops.push(Op {
            pc: Pc(range.start as u32),
            end: Pc(range.end as u32),
            instruction,
            next: [0; 2],
            next_count: 0,
            incoming: None,
            block_entry: Pc(0),
            operand: Known::Unknown,
        });
    }
    let search_work = u64::from(ops.len().max(1).ilog2()) + 1;
    // A lowered for loop leaves through an iterator-only finally. Modeling
    // Leave as an edge to its destination is valid for lexical binding facts
    // once that cleanup has finished. Arbitrary catch/finally can write bindings.
    for (id, region) in f.regions.iter().enumerate() {
        b.work(search_work)?;
        let cleanup = region.finally.filter(|_| region.catch.is_none());
        let valid = cleanup.is_some_and(|range| {
            ops.binary_search_by_key(&range.start, |op| op.pc)
                .ok()
                .is_some_and(|index| {
                    matches!(ops.get(index..index + 2), Some([close, finish])
                    if close.instruction.opcode == bc::Opcode::IterClose as u16
                    && finish.instruction.opcode == bc::Opcode::EndFinally as u16
                    && finish.instruction.operands[0] as usize == id
                    && finish.end == range.end)
                })
        });
        if !valid {
            return Err(ResumeError::new(
                "resume flow cannot analyze a catch or a finally that changes story state",
            ));
        }
    }
    b.work(ops.len() as u64)?;
    for i in 0..ops.len() {
        let pc = ops[i].pc;
        let instruction = ops[i].instruction;
        let spec = bc::instruction_spec(instruction.opcode).unwrap();
        let mut targets = [0; 2];
        let next_count = match spec.flow {
            bc::Flow::Next if i + 1 < ops.len() => {
                targets[0] = i + 1;
                1
            }
            bc::Flow::Jump | bc::Flow::Leave => {
                b.work(search_work)?;
                targets[0] = ops
                    .binary_search_by_key(&Pc(instruction.operands[0]), |op| op.pc)
                    .map_err(|_| ResumeError::new("resume control-flow target"))?;
                1
            }
            bc::Flow::Branch => {
                b.work(search_work)?;
                targets[0] = i + 1;
                targets[1] = ops
                    .binary_search_by_key(&Pc(instruction.operands[1]), |op| op.pc)
                    .map_err(|_| ResumeError::new("resume branch target"))?;
                2
            }
            _ => 0,
        };
        for &to in &targets[..next_count] {
            let (low, high) = ops[to].incoming.unwrap_or((pc, pc));
            ops[to].incoming = Some((low.min(pc), high.max(pc)));
            if spec.flow != bc::Flow::Next {
                ops[to].block_entry = ops[to].pc;
            }
        }
        ops[i].next = targets.map(|target| target as u32);
        ops[i].next_count = next_count as u8;
    }
    let register_words = registers.div_ceil(usize::BITS as usize);
    let binding_words = count.div_ceil(usize::BITS as usize);
    let mut access = Matrix::new(ops.len(), 2 * register_words.max(binding_words))?;
    // Callees are local to a basic block. A private array can span a forward
    // join only if every incoming path goes through its allocation.
    let mut known = filled(registers, Known::Unknown)?;
    let mut new_block = true;
    let mut entry = Pc(0);
    for (i, op) in ops.iter_mut().enumerate() {
        entry = entry.max(op.block_entry);
        op.block_entry = entry;
        let spec = bc::instruction_spec(op.instruction.opcode).unwrap();
        if new_block || op.pc == op.block_entry {
            b.work(registers as u64)?;
            for value in &mut known {
                if let Known::Array(created) = *value
                    && op
                        .incoming
                        .is_some_and(|(lo, hi)| lo >= created && hi < op.pc)
                {
                    continue;
                }
                *value = Known::Unknown;
            }
        }
        new_block = spec.flow != bc::Flow::Next;
        let [a, d, _] = op.instruction.operands.map(|value| value as usize);
        if spec.opcode.is_call()
            && let bc::Descriptor::Call(call) = &f.descriptors[d]
            && let bc::CallTarget::Register(reg) = call.target
        {
            op.operand = known[reg.index()];
        } else if spec.opcode == bc::Opcode::ArrayPush {
            op.operand = known[a];
        }
        let (destination, target) = match spec.opcode {
            bc::Opcode::CheckType => (a, Known::Unknown),
            bc::Opcode::Move => (a, known[d]),
            bc::Opcode::GlobalRead => {
                let bc::Descriptor::Global { module, global } = f.descriptors[d] else {
                    unreachable!("verified global descriptor");
                };
                let target = program.package().modules[module.index()]
                    .globals
                    .get(global.index())
                    .and_then(|binding| binding.linked_function);
                (a, target.map_or(Known::Unknown, Known::Function))
            }
            bc::Opcode::MakeClosure => {
                let bc::Descriptor::Closure {
                    function,
                    ref captures,
                } = f.descriptors[d]
                else {
                    unreachable!("verified closure descriptor");
                };
                (
                    a,
                    if captures.is_empty() {
                        Known::Function(function)
                    } else {
                        Known::Unknown
                    },
                )
            }
            bc::Opcode::BindRead if !f.bindings[d].mutable => {
                (a, known[f.bindings[d].storage.reg().index()])
            }
            bc::Opcode::BindInit => (f.bindings[a].storage.reg().index(), known[d]),
            _ => (registers, Known::Unknown),
        };
        let (uses, defs) = access[i].split_at_mut(register_words);
        spec.visit_registers_budgeted(
            f,
            &op.instruction,
            |n| {
                b.work(n)
                    .map_err(|e| bc::Error::new(bc::ErrorKind::Limit, e.detail))
            },
            |reg, access| {
                let reg = reg.index();
                if access != bc::Access::Read {
                    known[reg] = Known::Unknown;
                }
                match access {
                    bc::Access::Read => set_bit(uses, reg),
                    bc::Access::Write => set_bit(defs, reg),
                    bc::Access::ReadWrite => {
                        set_bit(uses, reg);
                        set_bit(defs, reg);
                    }
                    bc::Access::ConditionalWrite => {}
                }
            },
        )
        .map_err(|e| ResumeError::new(e.to_string()))?;
        if matches!(
            spec.opcode,
            bc::Opcode::MakeArray | bc::Opcode::MakeConstArray
        ) {
            known[a] = Known::Array(op.pc);
        } else if destination < registers && !matches!(target, Known::Array(_)) {
            known[destination] = target;
        }
    }
    drop(known);
    let mut live = Matrix::new(ops.len(), register_words)?;
    loop {
        let mut changed = false;
        for i in (0..ops.len()).rev() {
            let successors = ops[i].successors();
            let mut updated = false;
            b.work(registers as u64 * (1 + successors.len() as u64))?;
            let (uses, defs) = access[i].split_at(register_words);
            for (word, (&used, &defined)) in uses.iter().zip(defs).enumerate() {
                let live_out = successors.clone().fold(0, |bits, to| bits | live[to][word]);
                let live_in = used | (live_out & !defined);
                updated |= live[i][word] != live_in;
                live[i][word] = live_in;
            }
            // Earlier predecessors will see these facts later in this sweep.
            changed |= updated && ops[i].incoming.is_some_and(|(_, last)| last >= ops[i].pc);
        }
        if !changed {
            break;
        }
    }
    // Register reads and writes are dead after the backward pass. The forward
    // pass writes a complete binding row when it first reaches an instruction.
    let mut bindings = access;
    bindings.columns = 2 * binding_words;
    bindings[0].fill(0);
    let (initialized, cells) = bindings[0].split_at_mut(binding_words);
    let mut reachable = filled(ops.len(), false)?;
    for (index, def) in f.bindings.iter().enumerate() {
        if matches!(def.initialization, bc::BindingInitialization::Parameter(_)) {
            set_bit(initialized, index);
            if matches!(def.storage, bc::BindingStorage::Cell(_)) {
                set_bit(cells, index);
            }
        }
    }
    reachable[0] = true;
    let mut outgoing = filled(bindings.columns, 0usize)?;
    loop {
        let mut changed = false;
        for (i, op) in ops.iter().enumerate() {
            if !reachable[i] {
                continue;
            }
            b.work(count as u64 * 2)?;
            outgoing.copy_from_slice(&bindings[i]);
            let (init, allocated) = outgoing.split_at_mut(binding_words);
            let instruction = op.instruction;
            match bc::instruction_spec(instruction.opcode).unwrap().opcode {
                bc::Opcode::BindInit => set_bit(init, instruction.operands[0] as usize),
                bc::Opcode::CellNew => {
                    let at = instruction.operands[0] as usize;
                    set_bit(allocated, at);
                    clear_bit(init, at);
                }
                bc::Opcode::Clear | bc::Opcode::Clear2 | bc::Opcode::Clear3 => {
                    let n = if instruction.opcode == bc::Opcode::Clear as u16 {
                        1
                    } else if instruction.opcode == bc::Opcode::Clear2 as u16 {
                        2
                    } else {
                        3
                    };
                    for (index, binding) in f.bindings.iter().enumerate() {
                        if instruction.operands[..n].contains(&binding.storage.reg().operand()) {
                            clear_bit(init, index);
                            clear_bit(allocated, index);
                        }
                    }
                }
                _ => {}
            }
            for to in op.successors() {
                b.work(count as u64 * 2)?;
                if !reachable[to] {
                    reachable[to] = true;
                    bindings[to].copy_from_slice(&outgoing);
                    changed |= to <= i;
                } else {
                    for (previous, &incoming) in bindings[to].iter_mut().zip(&outgoing) {
                        let merged = *previous & incoming;
                        changed |= to <= i && merged != *previous;
                        *previous = merged;
                    }
                }
            }
        }
        if !changed {
            break;
        }
    }
    Ok(FlowAnalysis {
        program,
        function,
        ops,
        live,
        reachable,
        bindings,
        work_units: b.work - start_work,
        capacity_bytes: b.bytes - start_bytes,
    })
}

impl<'a> FlowAnalysis<'a> {
    /// Analyze the function once and reuse its facts for each declared site.
    pub fn new(
        program: &'a bc::VerifiedProgram,
        function: FunctionId,
        limits: ResumeLimits,
    ) -> Result<Self, ResumeError> {
        prepare_flow(program, function, &mut Verification::new(limits))
    }

    /// Yield call and await positions in instruction order, reusing the decoded flow.
    pub fn call_sites(&self) -> impl Iterator<Item = Pc> {
        self.ops.iter().filter_map(|op| {
            let opcode = bc::instruction_spec(op.instruction.opcode).unwrap().opcode;
            (opcode.is_call() || opcode == bc::Opcode::Await).then_some(op.pc)
        })
    }

    /// Resolve a call using the shared control-flow boundaries. Returns the target and proof work.
    pub fn target(
        &self,
        call: Pc,
        host_types: &[crate::HostTypeSupport],
        limits: ResumeLimits,
    ) -> Result<(FunctionId, u64), ResumeError> {
        let (target, work) = self.target_candidate(call, host_types, limits);
        Ok((target?, work))
    }

    /// Resolve a candidate and report proof work even when it is not eligible.
    pub fn target_candidate(
        &self,
        call: Pc,
        host_types: &[crate::HostTypeSupport],
        limits: ResumeLimits,
    ) -> (Result<FunctionId, ResumeError>, u64) {
        let mut budget = Verification::new(limits);
        let target = self.target_in(call, host_types, &mut budget);
        (target, budget.work)
    }

    pub(super) fn target_in(
        &self,
        call: Pc,
        host_types: &[crate::HostTypeSupport],
        budget: &mut Verification,
    ) -> Result<FunctionId, ResumeError> {
        budget.work(u64::from(self.ops.len().max(1).ilog2()) + 1)?;
        let index = self
            .ops
            .binary_search_by_key(&call, |op| op.pc)
            .map_err(|_| ResumeError::new("resume PC is not an instruction boundary"))?;
        let op = &self.ops[index];
        if let Known::Function(target) = op.operand {
            return Ok(target);
        }
        super::verify::instruction_target(
            self.program,
            &self.program.package().functions[self.function.index()],
            op.instruction,
            call,
            Some(op.block_entry.index()),
            host_types,
            budget,
        )
        .map_err(|error| error.at(self.function, call))
    }

    /// Check one continuation boundary using the shared function facts.
    pub fn site(
        &self,
        prepare: Option<Pc>,
        call: Pc,
        host_types: &[crate::HostTypeSupport],
        limits: ResumeLimits,
    ) -> Result<SiteLayout, ResumeError> {
        self.site_candidate(prepare, call, host_types, limits).0
    }

    /// Verify a candidate and account for work even when the proof rejects it.
    pub fn site_candidate(
        &self,
        prepare: Option<Pc>,
        call: Pc,
        host_types: &[crate::HostTypeSupport],
        limits: ResumeLimits,
    ) -> (Result<SiteLayout, ResumeError>, u64) {
        let mut budget = Verification::new(limits);
        let site = self.site_in(prepare, call, host_types, &mut budget);
        (site, budget.work)
    }

    pub(crate) fn site_in(
        &self,
        prepare: Option<Pc>,
        call: Pc,
        host_types: &[crate::HostTypeSupport],
        b: &mut Verification,
    ) -> Result<SiteLayout, ResumeError> {
        self.check_site(prepare, call, host_types, b)
            .map_err(|error| error.at(self.function, call))
    }

    fn check_site(
        &self,
        prepare: Option<Pc>,
        call: Pc,
        host_types: &[crate::HostTypeSupport],
        b: &mut Verification,
    ) -> Result<SiteLayout, ResumeError> {
        let start_work = b.work;
        let f = &self.program.package().functions[self.function.index()];
        let ops = &self.ops;
        let count = f.bindings.len();
        let registers = f.register_count as usize;
        let locate = |pc: Pc| {
            ops.binary_search_by_key(&pc, |op| op.pc)
                .map_err(|_| ResumeError::new("resume PC is not an instruction boundary"))
        };
        b.work(2 * u64::from(ops.len().checked_ilog2().unwrap_or(0) + 1))?;
        let call_index = locate(call)?;
        let call_op = ops[call_index].instruction;
        let opcode = bc::instruction_spec(call_op.opcode).unwrap().opcode;
        if !opcode.is_call() && opcode != bc::Opcode::Await {
            return Err(ResumeError::new(
                "resume site must identify a call or await instruction",
            ));
        }
        let entry = prepare.map_or(Ok(call_index + 1), locate)?;
        if entry >= ops.len() || prepare.is_some_and(|p| p > call) {
            return Err(ResumeError::new("resume entry range"));
        }
        let start = ops[entry.min(call_index)].pc;
        let end = ops[entry.max(call_index)].end;
        for region in &f.regions {
            b.work(1)?;
            let overlaps = |range: bc::PcRange| range.start < end && start < range.end;
            if overlaps(region.protected) || region.finally.is_some_and(overlaps) {
                return Err(ResumeError::new(
                    "cannot save at this wait inside an active for loop. Move the checkpoint after the loop",
                ));
            }
        }
        if prepare.is_some() {
            for (offset, op) in ops[entry..call_index].iter().enumerate() {
                b.work(1 + op.successors().len() as u64)?;
                readonly(self.program, f, op, start, host_types, b)?;
                if offset != 0
                    && op
                        .incoming
                        .is_some_and(|(low, high)| low < start || high >= call)
                {
                    return Err(ResumeError::new(
                        "point argument preparation has an interior control-flow entry",
                    ));
                }
                if op
                    .successors()
                    .any(|to| !(entry..=call_index).contains(&to))
                {
                    return Err(ResumeError::new(
                        "point argument preparation leaves its call",
                    ));
                }
            }
        }
        let live = &self.live[entry];
        if !self.reachable[entry] {
            return Err(ResumeError::new("unreachable resume entry"));
        }
        let (init, allocated) = self.bindings[entry].split_at(self.bindings.columns / 2);
        let result = Reg(call_op.operands[0] as u8);
        let mut bindings = Vec::new();
        reserve(&mut bindings, count)?;
        b.work(registers as u64)?;
        for r in 0..registers {
            if !has_bit(live, r) || (prepare.is_none() && r == result.index()) {
                continue;
            }
            b.work(count as u64)?;
            let Some((id, _)) = f
                .bindings
                .iter()
                .enumerate()
                .find(|(_, d)| d.storage.reg().index() == r)
            else {
                return Err(ResumeError::new(
                    "a temporary value survives the resume entry; use a named business binding",
                ));
            };
            if !has_bit(init, id) {
                return Err(ResumeError::new(
                    "a live resume binding is not definitely initialized",
                ));
            }
            bindings.push(BindingId(id as u32));
        }
        let mut allocated_cells = Vec::new();
        reserve(&mut allocated_cells, count)?;
        b.work(count as u64 * 3)?;
        for index in 0..count {
            if has_bit(allocated, index) {
                allocated_cells.push(BindingId(index as u32));
            }
        }
        let dead = f.bindings.iter().enumerate().filter(|(index, binding)| {
            let reg = binding.storage.reg();
            has_bit(init, *index)
                && binding.mutable
                && matches!(binding.storage, bc::BindingStorage::Value(_))
                && !has_bit(live, reg.index())
                && (prepare.is_some() || reg != result)
        });
        let mut initialized_dead = Vec::new();
        reserve(&mut initialized_dead, dead.clone().count())?;
        initialized_dead.extend(dead.map(|(index, _)| BindingId(index as u32)));
        Ok(SiteLayout {
            after_call: ops[call_index].end,
            result,
            live: bindings,
            cells: allocated_cells,
            initialized_dead,
            work_units: b.work - start_work,
            capacity_bytes: 0,
        })
    }
}

fn admit_scratch(
    instructions: usize,
    registers: usize,
    bindings: usize,
    b: &mut Verification,
) -> Result<(), ResumeError> {
    use std::mem::size_of;
    let overflow = || ResumeError::new("resume analysis scratch size overflow");
    let binding_words = bindings.div_ceil(usize::BITS as usize);
    let binding_row_bytes = binding_words * size_of::<usize>();
    let register_words = registers.div_ceil(usize::BITS as usize);
    let rows = (register_words + 2 * register_words.max(binding_words)) * size_of::<usize>();
    let headers = size_of::<Op>() + size_of::<bool>();
    let bytes = rows
        .checked_add(headers)
        .and_then(|n| n.checked_mul(instructions))
        .and_then(|n| {
            bindings
                .checked_mul(3 * size_of::<BindingId>())
                .and_then(|m| n.checked_add(m))
        })
        .and_then(|n| n.checked_add(2 * binding_row_bytes + 3 * size_of::<usize>()))
        .and_then(|n| n.checked_add(registers * size_of::<Known>()))
        .ok_or_else(overflow)?;
    // Include the live and shared rows, outgoing binding row and returned bindings.
    b.bytes(bytes)?;
    let init = registers
        .checked_mul(3)
        .and_then(|n| bindings.checked_mul(2).and_then(|m| n.checked_add(m)))
        .and_then(|n| n.checked_add(1))
        .and_then(|n| n.checked_mul(instructions))
        .ok_or_else(overflow)?;
    b.work(u64::try_from(init).map_err(|_| overflow())?)
}
fn reserve<T>(values: &mut Vec<T>, count: usize) -> Result<(), ResumeError> {
    values
        .try_reserve_exact(count)
        .map_err(|_| ResumeError::new("resume analysis scratch allocation"))
}
fn filled<T: Clone>(count: usize, value: T) -> Result<Vec<T>, ResumeError> {
    let mut values = Vec::new();
    reserve(&mut values, count)?;
    values.resize(count, value);
    Ok(values)
}
struct Matrix {
    columns: usize,
    values: Vec<usize>,
}
impl Matrix {
    fn new(rows: usize, columns: usize) -> Result<Self, ResumeError> {
        Ok(Self {
            columns,
            values: filled(rows * columns, 0)?,
        })
    }
}
impl Index<usize> for Matrix {
    type Output = [usize];
    fn index(&self, row: usize) -> &Self::Output {
        let start = row * self.columns;
        &self.values[start..start + self.columns]
    }
}
impl IndexMut<usize> for Matrix {
    fn index_mut(&mut self, row: usize) -> &mut Self::Output {
        let start = row * self.columns;
        &mut self.values[start..start + self.columns]
    }
}
fn set_bit(row: &mut [usize], bit: usize) {
    let width = usize::BITS as usize;
    row[bit / width] |= 1 << (bit % width);
}

fn clear_bit(row: &mut [usize], bit: usize) {
    let width = usize::BITS as usize;
    row[bit / width] &= !(1 << (bit % width));
}

fn has_bit(row: &[usize], bit: usize) -> bool {
    let width = usize::BITS as usize;
    row[bit / width] & (1 << (bit % width)) != 0
}

fn readonly(
    program: &bc::VerifiedProgram,
    f: &bc::RuntimeFunction,
    op: &Op,
    start: Pc,
    host_types: &[crate::HostTypeSupport],
    b: &mut Verification,
) -> Result<(), ResumeError> {
    let instruction = &op.instruction;
    let spec = bc::instruction_spec(instruction.opcode).unwrap();
    if spec.opcode.is_call() {
        let bc::Descriptor::Call(call) = &f.descriptors[instruction.operands[1] as usize] else {
            unreachable!()
        };
        let target = match op.operand {
            Known::Function(target) => target,
            _ => super::targets::static_target(
                program,
                f,
                call.target,
                op.pc,
                Some(op.block_entry.index()),
                host_types,
                b,
            )?,
        };
        let target = &program.package().functions[target.index()];
        let signature = &program.package().signatures[target.signature.index()];
        if !matches!(target.kind, bc::FunctionKind::Native(_))
            || signature.effects.0 & (bc::Effects::WRITE | bc::Effects::WAIT) != 0
        {
            return Err(ResumeError::new(
                "point arguments require read-only, non-waiting preparation",
            ));
        }
        return Ok(());
    }
    if spec.opcode == bc::Opcode::ArrayPush
        && matches!(op.operand, Known::Array(created) if created >= start)
    {
        return Ok(());
    }
    if matches!(
        spec.opcode,
        bc::Opcode::LoadConst
            | bc::Opcode::LoadInt16
            | bc::Opcode::AddIntImm
            | bc::Opcode::LtIntImm
            | bc::Opcode::Move
            | bc::Opcode::Clear
            | bc::Opcode::Clear2
            | bc::Opcode::Clear3
            | bc::Opcode::BindRead
            | bc::Opcode::GlobalRead
            | bc::Opcode::GetFieldIC
            | bc::Opcode::IndexGet
            | bc::Opcode::PatternField
            | bc::Opcode::CheckType
            | bc::Opcode::Add
            | bc::Opcode::Sub
            | bc::Opcode::Mul
            | bc::Opcode::Div
            | bc::Opcode::Rem
            | bc::Opcode::Eq
            | bc::Opcode::EqNumber
            | bc::Opcode::Ne
            | bc::Opcode::Lt
            | bc::Opcode::Le
            | bc::Opcode::Gt
            | bc::Opcode::Ge
            | bc::Opcode::Not
            | bc::Opcode::Neg
            | bc::Opcode::Pos
            | bc::Opcode::Is
            | bc::Opcode::BitNot
            | bc::Opcode::BitAnd
            | bc::Opcode::BitOr
            | bc::Opcode::BitXor
            | bc::Opcode::Shl
            | bc::Opcode::Shr
            | bc::Opcode::TextNew
            | bc::Opcode::TextPush
            | bc::Opcode::TextFinish
            | bc::Opcode::MakeTuple
            | bc::Opcode::MakeArray
            | bc::Opcode::MakeConstArray
            | bc::Opcode::MakeConstTable
            | bc::Opcode::MakeDict
            | bc::Opcode::Jump
            | bc::Opcode::BranchBool
            | bc::Opcode::BranchNull
    ) {
        Ok(())
    } else {
        Err(ResumeError::new(format!(
            "{} is not supported in point argument preparation",
            spec.mnemonic
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_callee_follows_moves_and_stops_at_writes_or_control_flow_entries() {
        use bc::{Instruction, Opcode};

        for (instruction, expected) in [
            (
                Instruction::new(Opcode::Clear, 2, 0, 0),
                Some(FunctionId(1)),
            ),
            (Instruction::new(Opcode::Clear, 3, 0, 0), None),
            (Instruction::new(Opcode::CheckType, 3, 0, 0), None),
            (Instruction::new(Opcode::Jump, 4, 0, 0), None),
        ] {
            let mut package = bc::fixtures::helper_native();
            let main = &mut package.functions[0];
            main.register_count = 4;
            let bc::Descriptor::Call(call) = &mut main.descriptors[0] else {
                unreachable!();
            };
            call.target = bc::CallTarget::Register(Reg(3));
            main.descriptors.push(bc::Descriptor::Closure {
                function: FunctionId(1),
                captures: Vec::new(),
            });
            main.code = vec![
                Instruction::new(Opcode::MakeClosure, 2, 1, 0),
                Instruction::new(Opcode::Move, 3, 2, 0),
                Instruction::new(Opcode::LoadConst, 0, 1, 0),
                instruction,
                Instruction::new(Opcode::Call, 1, 0, 0),
                Instruction::new(Opcode::Return, 1, 0, 0),
            ];
            let program = bc::verify(package, bc::Limits::default()).unwrap();
            let function = FunctionId(0);
            let limits = ResumeLimits::default();
            let flow = FlowAnalysis::new(&program, function, limits).unwrap();
            let op = &flow.ops[4];
            assert_eq!(op.operand, expected.map_or(Known::Unknown, Known::Function));
            let call = op.pc;
            // An explicit type check requires the host-aware lookup. Here the
            // checked type is Any, so that lookup still resolves the closure.
            let expected = if instruction.opcode == Opcode::CheckType as u16 {
                Some(FunctionId(1))
            } else {
                expected
            };
            assert_eq!(
                flow.target(call, &[], limits)
                    .ok()
                    .map(|(target, _)| target),
                expected
            );
            assert_eq!(
                super::super::static_call_target(&program, function, call, &[]).ok(),
                expected
            );
        }
    }
}
