//! Borrow initialized frame-local values instead of rooting short-lived copies.
use super::*;
mod initialization;

pub(super) fn eliminate(
    function: &mut Function,
    definition: &bc::FunctionDef,
    constants: &[bc::Const],
    budget: &mut super::super::budget::Budget,
) -> Result<(), Box<Error>> {
    // A clear can be skipped for an empty slot or a private scalar temporary.
    // Bindings also use Clear to reset their observable initialization state.
    let mut discardable = budget.filled(definition.register_count as usize, false)?;
    let mut scalar = budget.filled(definition.register_count as usize, false)?;
    let mut initialized = budget.filled(definition.bindings.len(), false)?;
    let mut bindings = budget.filled(definition.register_count as usize, None)?;
    for (index, binding) in definition.bindings.iter().enumerate() {
        budget.work(1)?;
        bindings[binding.storage.reg().index()] = Some(index);
    }
    let analysis = initialization::analyze(function, definition, constants, &bindings, budget)?;
    let regs = definition.register_count as usize;
    for (id, block) in function.blocks.iter_mut().enumerate() {
        budget.work((discardable.len() + scalar.len() + initialized.len()) as u64)?;
        discardable.copy_from_slice(&analysis.discardable[id * regs..(id + 1) * regs]);
        scalar.copy_from_slice(&analysis.scalar[id * regs..(id + 1) * regs]);
        initialized.copy_from_slice(
            &analysis.initialized
                [id * definition.bindings.len()..(id + 1) * definition.bindings.len()],
        );
        for (index, binding) in definition.bindings.iter().enumerate() {
            if initialized[index] || matches!(binding.storage, bc::BindingStorage::Cell(_)) {
                discardable[binding.storage.reg().index()] = false;
            }
            if matches!(binding.storage, bc::BindingStorage::Cell(_)) {
                scalar[binding.storage.reg().index()] = false;
            }
        }
        let mut removed = budget.filled(block.operations.len(), false)?;
        let (mut read, mut write) = (0, 0);
        while read < block.operations.len() {
            budget.work(1)?;
            budget.span = block.operations[read].span;
            if removed[read] {
                read += 1;
                continue;
            }
            let instruction = block.operations[read].instruction;
            if instruction.opcode == bc::Opcode::Clear as u16
                && discardable[instruction.operands[0] as usize]
            {
                read += 1;
                continue;
            }
            if let Some(replacement) = replacement(
                &block.operations[read..],
                definition,
                &bindings,
                &initialized,
                budget,
            )? {
                let Replacement {
                    temporary,
                    consumer,
                    clear,
                    instruction: consumer_instruction,
                } = replacement;
                block.operations[read + consumer].instruction = consumer_instruction;
                removed[read + clear] = true;
                if !discardable[temporary.index()] {
                    // The old BindRead overwrote this root before its consumer.
                    // Retain that release point even when its contents are unknown.
                    let clear = bc::Instruction::new(bc::Opcode::Clear, temporary.operand(), 0, 0);
                    block.operations[write] = Operation {
                        instruction: clear,
                        span: block.operations[read].span,
                    };
                    state(
                        clear,
                        definition,
                        constants,
                        &bindings,
                        &mut discardable,
                        &mut scalar,
                        &mut initialized,
                        budget,
                    )?;
                    write += 1;
                }
                read += 1;
            } else {
                let operation = &block.operations[read];
                state(
                    operation.instruction,
                    definition,
                    constants,
                    &bindings,
                    &mut discardable,
                    &mut scalar,
                    &mut initialized,
                    budget,
                )?;
                block.operations[write] = Operation {
                    instruction: operation.instruction,
                    span: operation.span,
                };
                write += 1;
                read += 1;
            }
        }
        block.operations.truncate(write);
        budget.release(removed);
    }
    budget.release(discardable);
    budget.release(scalar);
    budget.release(initialized);
    budget.release(bindings);
    budget.release(analysis.initialized);
    budget.release(analysis.discardable);
    budget.release(analysis.scalar);
    Ok(())
}

struct Replacement {
    temporary: bc::Reg,
    consumer: usize,
    clear: usize,
    instruction: bc::Instruction,
}

fn replacement(
    operations: &[Operation],
    definition: &bc::FunctionDef,
    bindings: &[Option<usize>],
    initialized: &[bool],
    budget: &mut super::super::budget::Budget,
) -> Result<Option<Replacement>, Box<Error>> {
    let read = operations[0].instruction;
    if read.opcode != bc::Opcode::BindRead as u16 {
        return Ok(None);
    }
    let temporary = bc::Reg(read.operands[0] as u8);
    let binding = &definition.bindings[read.operands[1] as usize];
    let bc::BindingStorage::Value(source) = binding.storage else {
        return Ok(None);
    };
    if !initialized[read.operands[1] as usize] || bindings[temporary.index()].is_some() {
        return Ok(None);
    }
    let mut consumer = None;
    for (index, operation) in operations.iter().enumerate().skip(1) {
        budget.work(1)?;
        let instruction = operation.instruction;
        if instruction.opcode == bc::Opcode::Clear as u16
            && instruction.operands[0] == temporary.operand()
        {
            return Ok(consumer.map(|(consumer, instruction)| Replacement {
                temporary,
                consumer,
                clear: index,
                instruction,
            }));
        }
        let spec = bc::instruction_spec(instruction.opcode).expect("lowered opcode");
        let direct_reads = instruction
            .operands
            .iter()
            .zip(spec.operands)
            .filter(|(operand, kind)| {
                *kind == bc::OperandKind::ReadReg && **operand == temporary.operand()
            })
            .count();
        let (mut reads, mut writes) = (0, false);
        visit(definition, &instruction, budget, |reg, access| {
            if access == bc::Access::Read && reg == temporary {
                reads += 1;
            }
            if access != bc::Access::Read && (reg == temporary || reg == source) {
                writes = true;
            }
        })?;
        // A mutable Value slot belongs to this activation, unlike a shared
        // Cell. Its value can be borrowed until an instruction writes the slot.
        // Descriptor windows keep their original argument capture and roots.
        if reads != direct_reads || writes || (reads != 0 && consumer.is_some()) {
            return Ok(None);
        }
        if direct_reads != 0 {
            let mut replacement = instruction;
            for (operand, kind) in replacement.operands.iter_mut().zip(spec.operands) {
                if kind == bc::OperandKind::ReadReg && *operand == temporary.operand() {
                    *operand = source.operand();
                }
            }
            consumer = Some((index, replacement));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests;

#[allow(clippy::too_many_arguments)]
fn state(
    instruction: bc::Instruction,
    definition: &bc::FunctionDef,
    constants: &[bc::Const],
    bindings: &[Option<usize>],
    discardable: &mut [bool],
    scalar: &mut [bool],
    initialized: &mut [bool],
    budget: &mut super::super::budget::Budget,
) -> Result<(), Box<Error>> {
    let opcode = bc::instruction_spec(instruction.opcode)
        .expect("lowered opcode")
        .opcode;
    let [a, b, _] = instruction.operands;
    match opcode {
        bc::Opcode::BindInit | bc::Opcode::BindWrite => {
            let binding = &definition.bindings[a as usize];
            let dst = binding.storage.reg().index();
            discardable[dst] = false;
            scalar[dst] = match binding.storage {
                bc::BindingStorage::Value(_) => scalar[b as usize],
                bc::BindingStorage::Cell(_) => false,
            };
            initialized[a as usize] = true;
        }
        bc::Opcode::BindRead => {
            let binding = &definition.bindings[b as usize];
            let is_scalar = match binding.storage {
                bc::BindingStorage::Value(src) => scalar[src.index()],
                bc::BindingStorage::Cell(_) => false,
            };
            scalar[a as usize] = is_scalar;
            discardable[a as usize] = bindings[a as usize].is_none() && is_scalar;
            if let Some(target) = bindings[a as usize] {
                initialized[target] = false;
            }
            initialized[b as usize] = true;
        }
        _ => {
            let is_clear = opcode == bc::Opcode::Clear;
            let proven = proven_scalar_reads(instruction, scalar);
            let mut written = [false; 2];
            writes(
                definition,
                &instruction,
                bindings,
                budget,
                |reg, binding| {
                    for (slot, candidate) in proven.iter().enumerate() {
                        if *candidate == Some(reg) {
                            written[slot] = true;
                        }
                    }
                    let is_cell = binding.is_some_and(|index| {
                        matches!(
                            definition.bindings[index].storage,
                            bc::BindingStorage::Cell(_)
                        )
                    });
                    let is_scalar =
                        is_clear || scalar_write(instruction, reg, constants, Some(scalar));
                    discardable[reg.index()] = is_clear || (binding.is_none() && is_scalar);
                    scalar[reg.index()] = if is_cell { false } else { is_scalar };
                    if let Some(binding) = binding {
                        initialized[binding] = false;
                    }
                },
            )?;
            for (reg, was_written) in proven.into_iter().zip(written) {
                if let Some(reg) = reg
                    && !was_written
                {
                    let index = reg.index();
                    match bindings[index] {
                        None => {
                            scalar[index] = true;
                            discardable[index] = true;
                        }
                        Some(binding)
                            if matches!(
                                definition.bindings[binding].storage,
                                bc::BindingStorage::Value(_)
                            ) =>
                        {
                            scalar[index] = true;
                        }
                        Some(_) => {}
                    }
                }
            }
            if let Some(binding) = initialized_by(instruction) {
                initialized[binding] = true;
            }
        }
    }
    Ok(())
}

// A successful fallthrough of these instructions proves their read operands
// are non-object scalars. Equality instructions accept objects and are excluded.
pub(super) fn proven_scalar_reads(
    instruction: bc::Instruction,
    scalar: &[bool],
) -> [Option<bc::Reg>; 2] {
    use bc::Opcode::*;
    let [_, b, c] = instruction.operands;
    match bc::instruction_spec(instruction.opcode)
        .expect("lowered opcode")
        .opcode
    {
        Neg | Pos | Not | BitNot | AddIntImm | LtIntImm => [Some(bc::Reg(b as u8)), None],
        Sub | Mul | Div | Rem | BitAnd | BitOr | BitXor | Shl | Shr | Lt | Le | Gt | Ge => {
            [Some(bc::Reg(b as u8)), Some(bc::Reg(c as u8))]
        }
        // Only two strings can concatenate; one scalar operand proves the other.
        Add => [
            scalar[c as usize].then_some(bc::Reg(b as u8)),
            scalar[b as usize].then_some(bc::Reg(c as u8)),
        ],
        _ => [None, None],
    }
}

// These instructions have one scalar result on successful fallthrough.
// An empty source would fault, so a successful read of a discardable slot
// yields a scalar. All other writes, including conditional outputs, kill the fact.
pub(super) fn scalar_write(
    instruction: bc::Instruction,
    register: bc::Reg,
    constants: &[bc::Const],
    discardable: Option<&[bool]>,
) -> bool {
    use bc::Opcode::*;
    let [first, left, right] = instruction.operands;
    match bc::instruction_spec(instruction.opcode)
        .expect("lowered opcode")
        .opcode
    {
        LoadConst => matches!(
            constants[left as usize],
            bc::Const::Null | bc::Const::Bool(_) | bc::Const::Int(_) | bc::Const::FloatBits(_)
        ),
        Move => discardable.is_some_and(|flags| flags[left as usize]),
        // Only two strings can take Add's heap-allocating concatenation path.
        Add => discardable.is_some_and(|flags| flags[left as usize] || flags[right as usize]),
        // IterAdvance always writes a bool to operand 0; operand 2 may hold an object.
        IterAdvance => register.operand() == first,
        Sub | Mul | Div | Rem | BitAnd | BitOr | BitXor | Shl | Shr | Eq | Ne | Lt | Le | Gt
        | Ge | Neg | Pos | Not | BitNot | Is | EqNumber | AddIntImm | LtIntImm | LoadInt16 => true,
        _ => false,
    }
}

fn initialized_by(instruction: bc::Instruction) -> Option<usize> {
    match instruction.opcode {
        opcode
            if opcode == bc::Opcode::BindInit as u16 || opcode == bc::Opcode::BindWrite as u16 =>
        {
            Some(instruction.operands[0] as usize)
        }
        opcode if opcode == bc::Opcode::BindRead as u16 => Some(instruction.operands[1] as usize),
        _ => None,
    }
}

fn writes(
    definition: &bc::FunctionDef,
    instruction: &bc::Instruction,
    bindings: &[Option<usize>],
    budget: &mut super::super::budget::Budget,
    mut writer: impl FnMut(bc::Reg, Option<usize>),
) -> Result<(), Box<Error>> {
    visit(definition, instruction, budget, |reg, access| {
        if access != bc::Access::Read {
            writer(reg, bindings[reg.index()]);
        }
    })
}

fn visit(
    definition: &bc::FunctionDef,
    instruction: &bc::Instruction,
    budget: &mut super::super::budget::Budget,
    visitor: impl FnMut(bc::Reg, bc::Access),
) -> Result<(), Box<Error>> {
    bc::instruction_spec(instruction.opcode)
        .expect("lowered opcode")
        .visit_registers_budgeted(
            definition,
            instruction,
            |units| {
                budget
                    .work(units)
                    .map_err(|error| bc::Error::new(bc::ErrorKind::Limit, error.detail))
            },
            visitor,
        )
        .map_err(|error| {
            budget.error(
                if error.kind == bc::ErrorKind::Limit {
                    ErrorKind::Limit
                } else {
                    ErrorKind::InvalidIr
                },
                error.to_string(),
            )
        })
}
