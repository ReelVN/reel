//! Must-initialization and must-discardable facts at block entries.
//! Exceptional entries and cleanup continuations start conservatively.
use super::*;

struct Cfg {
    roots: Vec<bool>,
    edges: Vec<(usize, usize)>,
}

fn build_cfg(
    function: &Function,
    budget: &mut super::super::super::budget::Budget,
) -> Result<Cfg, Box<Error>> {
    let mut roots = budget.filled(function.blocks.len(), false)?;
    let mut edges = Vec::new();
    for region in &function.regions {
        budget.work(1)?;
        for entry in [
            region.catch.as_ref().map(|(range, _)| range.start),
            region.finally.as_ref().map(|range| range.start),
        ]
        .into_iter()
        .flatten()
        {
            roots[function.layout[entry as usize].0 as usize] = true;
        }
    }
    for (id, block) in function.blocks.iter().enumerate() {
        budget.work(1)?;
        let mut edge = |target: BlockId| budget.push(&mut edges, (id, target.0 as usize));
        match block.terminator.as_ref().map(|(term, _)| term) {
            Some(Terminator::Jump(target)) => edge(*target)?,
            Some(
                Terminator::BranchBool { yes, no, .. }
                | Terminator::ForRangeStep { yes, no, .. }
                | Terminator::BranchProvided { yes, no, .. },
            ) => {
                edge(*yes)?;
                edge(*no)?;
            }
            Some(Terminator::BranchNull {
                null, value_block, ..
            }) => {
                edge(*null)?;
                edge(*value_block)?;
            }
            Some(Terminator::Leave(target)) => {
                // Leave may execute finally before reaching its target. That
                // target cannot inherit facts from before the cleanup body.
                roots[target.0 as usize] = true;
            }
            _ => {}
        }
    }
    Ok(Cfg { roots, edges })
}

fn intersect_forward(
    entries: &mut [bool],
    generated: &[bool],
    preserved: &[bool],
    edges: &[(usize, usize)],
    width: usize,
    budget: &mut super::super::super::budget::Budget,
) -> Result<(), Box<Error>> {
    // Start at the lattice top so facts remain known around loop backedges.
    // Each update removes facts, and every edge visit is budgeted.
    let mut changed = true;
    while changed {
        changed = false;
        budget.work(1)?;
        for &(from, to) in edges {
            budget.work(width as u64)?;
            for slot in 0..width {
                let source = from * width + slot;
                let destination = to * width + slot;
                let holds = generated[source] || (preserved[source] && entries[source]);
                if entries[destination] && !holds {
                    entries[destination] = false;
                    changed = true;
                }
            }
        }
    }
    Ok(())
}

pub(super) struct Analysis {
    pub(super) initialized: Vec<bool>,
    pub(super) discardable: Vec<bool>,
    pub(super) scalar: Vec<bool>,
}

pub(super) fn analyze(
    function: &Function,
    definition: &bc::FunctionDef,
    constants: &[bc::Const],
    bindings: &[Option<usize>],
    budget: &mut super::super::super::budget::Budget,
) -> Result<Analysis, Box<Error>> {
    let cfg = build_cfg(function, budget)?;
    let initialized = initialized_entries(function, definition, bindings, &cfg, budget)?;
    let scalar = scalar_entries(function, definition, constants, bindings, &cfg, budget)?;
    let discardable = discardable_entries(
        function, definition, constants, bindings, &scalar, &cfg, budget,
    )?;
    budget.release(cfg.roots);
    budget.release(cfg.edges);
    Ok(Analysis {
        initialized,
        discardable,
        scalar,
    })
}

fn initialized_entries(
    function: &Function,
    definition: &bc::FunctionDef,
    bindings: &[Option<usize>],
    cfg: &Cfg,
    budget: &mut super::super::super::budget::Budget,
) -> Result<Vec<bool>, Box<Error>> {
    let width = definition.bindings.len();
    let len = function
        .blocks
        .len()
        .checked_mul(width)
        .ok_or_else(|| budget.error(ErrorKind::Limit, "binding flow capacity overflow"))?;
    let mut entries = budget.filled(len, true)?;
    let mut generated = budget.filled(len, false)?;
    let mut preserved = budget.filled(len, true)?;
    for (id, block) in function.blocks.iter().enumerate() {
        budget.work(1)?;
        let base = id * width;
        for operation in &block.operations {
            budget.span = operation.span;
            writes(
                definition,
                &operation.instruction,
                bindings,
                budget,
                |_, binding| {
                    if let Some(binding) = binding {
                        generated[base + binding] = false;
                        preserved[base + binding] = false;
                    }
                },
            )?;
            if let Some(binding) = initialized_by(operation.instruction) {
                generated[base + binding] = true;
            }
        }
    }
    let entry = function.layout.first().copied().map(|id| id.0 as usize);
    for (id, root) in cfg.roots.iter().copied().enumerate() {
        if root || entry == Some(id) {
            budget.work(width as u64)?;
            for (binding, definition) in definition.bindings.iter().enumerate() {
                entries[id * width + binding] = matches!(
                    definition.initialization,
                    bc::BindingInitialization::Parameter(_)
                );
            }
        }
    }
    intersect_forward(
        &mut entries,
        &generated,
        &preserved,
        &cfg.edges,
        width,
        budget,
    )?;
    budget.release(generated);
    budget.release(preserved);
    Ok(entries)
}

fn scalar_entries(
    function: &Function,
    definition: &bc::FunctionDef,
    constants: &[bc::Const],
    bindings: &[Option<usize>],
    cfg: &Cfg,
    budget: &mut super::super::super::budget::Budget,
) -> Result<Vec<bool>, Box<Error>> {
    let blocks = function.blocks.len();
    let width = definition.register_count as usize;
    let len = blocks
        .checked_mul(width)
        .ok_or_else(|| budget.error(ErrorKind::Limit, "scalar flow capacity overflow"))?;
    let mut entries = budget.filled(len, true)?;
    let mut dirty = budget.filled(blocks, true)?;
    let mut current = budget.filled(width, false)?;
    for (id, root) in cfg.roots.iter().copied().enumerate() {
        if root {
            budget.work(width as u64)?;
            entries[id * width..(id + 1) * width].fill(false);
        }
    }
    if let Some(entry) = function.layout.first().copied().map(|id| id.0 as usize) {
        budget.work(width as u64)?;
        if definition.kind != bc::FunctionKind::Plain || cfg.roots[entry] {
            entries[entry * width..(entry + 1) * width].fill(false);
        } else {
            entries[entry * width..(entry + 1) * width].fill(true);
            for binding in &definition.bindings {
                entries[entry * width + binding.storage.reg().index()] = false;
            }
        }
    }
    let mut changed = true;
    while changed {
        changed = false;
        budget.work(1)?;
        for id in 0..blocks {
            if !dirty[id] {
                continue;
            }
            dirty[id] = false;
            current.copy_from_slice(&entries[id * width..(id + 1) * width]);
            let block = &function.blocks[id];
            for operation in &block.operations {
                budget.span = operation.span;
                step_scalar_values(
                    operation.instruction,
                    definition,
                    constants,
                    bindings,
                    &mut current,
                    budget,
                )?;
            }
            let terminator = block.terminator.as_ref().map(|(term, _)| term);
            if let Some(Terminator::BranchBool { value, .. }) = terminator {
                let is_cell = bindings[value.index()].is_some_and(|index| {
                    matches!(
                        definition.bindings[index].storage,
                        bc::BindingStorage::Cell(_)
                    )
                });
                if !is_cell {
                    current[value.index()] = true;
                }
            }
            let mut intersect = |target: BlockId| -> Result<(), Box<Error>> {
                budget.work(width as u64)?;
                let dst = &mut entries[target.0 as usize * width..(target.0 as usize + 1) * width];
                for (slot, &holds) in dst.iter_mut().zip(current.iter()) {
                    if *slot && !holds {
                        *slot = false;
                        dirty[target.0 as usize] = true;
                        changed = true;
                    }
                }
                Ok(())
            };
            match terminator {
                Some(Terminator::Jump(target)) => intersect(*target)?,
                Some(
                    Terminator::BranchBool { yes, no, .. }
                    | Terminator::ForRangeStep { yes, no, .. }
                    | Terminator::BranchProvided { yes, no, .. },
                ) => {
                    intersect(*yes)?;
                    intersect(*no)?;
                }
                Some(Terminator::BranchNull {
                    null, value_block, ..
                }) => {
                    intersect(*null)?;
                    intersect(*value_block)?;
                }
                _ => {}
            }
        }
    }
    budget.release(dirty);
    budget.release(current);
    Ok(entries)
}

fn step_scalar_values(
    instruction: bc::Instruction,
    definition: &bc::FunctionDef,
    constants: &[bc::Const],
    bindings: &[Option<usize>],
    scalar: &mut [bool],
    budget: &mut super::super::super::budget::Budget,
) -> Result<(), Box<Error>> {
    let opcode = bc::instruction_spec(instruction.opcode)
        .expect("lowered opcode")
        .opcode;
    let [a, b, _] = instruction.operands;
    match opcode {
        bc::Opcode::BindInit | bc::Opcode::BindWrite => {
            let binding = &definition.bindings[a as usize];
            match binding.storage {
                bc::BindingStorage::Value(dst) => scalar[dst.index()] = scalar[b as usize],
                bc::BindingStorage::Cell(dst) => scalar[dst.index()] = false,
            }
        }
        bc::Opcode::BindRead => {
            let binding = &definition.bindings[b as usize];
            scalar[a as usize] = match binding.storage {
                bc::BindingStorage::Value(src) => scalar[src.index()],
                bc::BindingStorage::Cell(_) => false,
            };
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
                    scalar[reg.index()] = if is_cell {
                        false
                    } else {
                        is_clear || scalar_write(instruction, reg, constants, Some(scalar))
                    };
                },
            )?;
            for (reg, was_written) in proven.into_iter().zip(written) {
                if let Some(reg) = reg
                    && !was_written
                {
                    let index = reg.index();
                    let is_cell = bindings[index].is_some_and(|binding| {
                        matches!(
                            definition.bindings[binding].storage,
                            bc::BindingStorage::Cell(_)
                        )
                    });
                    if !is_cell {
                        scalar[index] = true;
                    }
                }
            }
        }
    }
    Ok(())
}

fn discardable_entries(
    function: &Function,
    definition: &bc::FunctionDef,
    constants: &[bc::Const],
    bindings: &[Option<usize>],
    scalar_entries: &[bool],
    cfg: &Cfg,
    budget: &mut super::super::super::budget::Budget,
) -> Result<Vec<bool>, Box<Error>> {
    let width = definition.register_count as usize;
    let len = function
        .blocks
        .len()
        .checked_mul(width)
        .ok_or_else(|| budget.error(ErrorKind::Limit, "register flow capacity overflow"))?;
    let mut entries = budget.filled(len, true)?;
    let mut generated = budget.filled(len, false)?;
    let mut preserved = budget.filled(len, true)?;
    let mut local_scalar = budget.filled(width, false)?;
    for (id, block) in function.blocks.iter().enumerate() {
        budget.work(width as u64)?;
        let base = id * width;
        local_scalar.copy_from_slice(&scalar_entries[base..base + width]);
        for operation in &block.operations {
            budget.span = operation.span;
            let instruction = operation.instruction;
            let opcode = bc::instruction_spec(instruction.opcode)
                .expect("lowered opcode")
                .opcode;
            let [a, b, _] = instruction.operands;
            match opcode {
                bc::Opcode::BindInit | bc::Opcode::BindWrite => {
                    let binding = &definition.bindings[a as usize];
                    let dst = binding.storage.reg().index();
                    generated[base + dst] = false;
                    preserved[base + dst] = false;
                    local_scalar[dst] = match binding.storage {
                        bc::BindingStorage::Value(_) => local_scalar[b as usize],
                        bc::BindingStorage::Cell(_) => false,
                    };
                }
                bc::Opcode::BindRead => {
                    let binding = &definition.bindings[b as usize];
                    let is_scalar = match binding.storage {
                        bc::BindingStorage::Value(src) => local_scalar[src.index()],
                        bc::BindingStorage::Cell(_) => false,
                    };
                    let discardable = bindings[a as usize].is_none() && is_scalar;
                    generated[base + a as usize] = discardable;
                    preserved[base + a as usize] = false;
                    local_scalar[a as usize] = is_scalar;
                }
                _ => {
                    let is_clear = opcode == bc::Opcode::Clear;
                    let proven = proven_scalar_reads(instruction, &local_scalar);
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
                            let is_scalar = is_clear
                                || scalar_write(instruction, reg, constants, Some(&local_scalar));
                            let discardable = is_clear || (binding.is_none() && is_scalar);
                            generated[base + reg.index()] = discardable;
                            preserved[base + reg.index()] = false;
                            local_scalar[reg.index()] = if is_cell { false } else { is_scalar };
                        },
                    )?;
                    for (reg, was_written) in proven.into_iter().zip(written) {
                        if let Some(reg) = reg
                            && !was_written
                        {
                            let index = reg.index();
                            match bindings[index] {
                                None => {
                                    generated[base + index] = true;
                                    preserved[base + index] = false;
                                    local_scalar[index] = true;
                                }
                                Some(binding)
                                    if matches!(
                                        definition.bindings[binding].storage,
                                        bc::BindingStorage::Value(_)
                                    ) =>
                                {
                                    local_scalar[index] = true;
                                }
                                Some(_) => {}
                            }
                        }
                    }
                }
            }
        }
        if let Some((Terminator::BranchBool { value, .. }, _)) = block.terminator.as_ref()
            && bindings[value.index()].is_none()
        {
            generated[base + value.index()] = true;
            preserved[base + value.index()] = false;
        }
    }
    for (id, root) in cfg.roots.iter().copied().enumerate() {
        if root {
            budget.work(width as u64)?;
            entries[id * width..(id + 1) * width].fill(false);
        }
    }
    if let Some(entry) = function.layout.first().copied().map(|id| id.0 as usize) {
        budget.work(width as u64)?;
        if definition.kind != bc::FunctionKind::Plain || cfg.roots[entry] {
            entries[entry * width..(entry + 1) * width].fill(false);
        } else {
            entries[entry * width..(entry + 1) * width].fill(true);
            for binding in &definition.bindings {
                if matches!(
                    binding.initialization,
                    bc::BindingInitialization::Parameter(_)
                ) || matches!(binding.storage, bc::BindingStorage::Cell(_))
                {
                    entries[entry * width + binding.storage.reg().index()] = false;
                }
            }
        }
    }
    intersect_forward(
        &mut entries,
        &generated,
        &preserved,
        &cfg.edges,
        width,
        budget,
    )?;
    budget.release(generated);
    budget.release(preserved);
    budget.release(local_scalar);
    Ok(entries)
}
