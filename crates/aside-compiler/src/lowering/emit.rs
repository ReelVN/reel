use super::{Compilation, Error, ErrorKind, ir::*};
use aside_vm::bytecode as bc;
use std::mem::size_of;

fn source_run(
    output: &mut bc::FunctionDef,
    span: bc::SourceSpan,
    b: &mut super::budget::Budget,
) -> Result<(), Box<Error>> {
    if output
        .source_map
        .last()
        .is_none_or(|entry| entry.span != span)
    {
        b.reserve(&mut output.source_map, 1)?;
        output.source_map.push(bc::SourceMapEntry {
            pc: bc::Pc(output.code.len() as u32),
            span,
        });
    }
    Ok(())
}
// Only one successor is encoded. Place a jump on the fallthrough edge
// when layout cannot put that block immediately after the condition.
fn bridge(term: &Terminator, next: Option<&BlockId>) -> Option<BlockId> {
    let target = match term {
        Terminator::BranchBool { no, .. } | Terminator::BranchLt { no, .. } if Some(no) == next => {
            return None;
        }
        Terminator::BranchBool { yes, .. } | Terminator::BranchLt { yes, .. } => yes,
        Terminator::BranchProvided { no, .. } | Terminator::ForRangeStep { no, .. } => no,
        Terminator::BranchNull { value_block, .. } => value_block,
        _ => return None,
    };
    (Some(target) != next).then_some(*target)
}

pub(super) fn write(ir: &mut IrModule) -> Result<(), Box<Error>> {
    let b = &mut ir.budget;
    for mut f in ir.functions.drain(..) {
        b.span = f.span;
        let mut pcs = b.filled(f.blocks.len(), None)?;
        let mut boundaries = Vec::new();
        b.reserve(&mut boundaries, f.layout.len() + 1)?;
        let mut count = 0u32;
        b.work(f.layout.len() as u64)?;
        for (position, &block) in f.layout.iter().enumerate() {
            let entry = pcs
                .get_mut(block.0 as usize)
                .filter(|pc| pc.is_none())
                .ok_or_else(|| b.error(ErrorKind::InvalidIr, "invalid/duplicate block layout"))?;
            *entry = Some(count);
            boundaries.push(count);
            let block = &mut f.blocks[block.0 as usize];
            let Some((term, span)) = &block.terminator else {
                return Err(b.error(ErrorKind::InvalidIr, "unterminated block"));
            };
            let next = f.layout.get(position + 1);
            // A nonempty block already owns a PC and an exception boundary.
            // Its straight-line successor needs no explicit jump.
            if matches!(term, Terminator::Jump(id) if Some(id) == next)
                && !block.operations.is_empty()
            {
                count += block.operations.len() as u32;
                block.terminator = None;
                continue;
            }
            let extra = bridge(term, next).is_some();
            if extra || matches!(term, Terminator::Jump(_)) {
                b.span = *span;
                if b.stats.instructions >= b.limits.max_instructions {
                    return Err(b.error(ErrorKind::Limit, "instruction limit"));
                }
                b.stats.instructions += 1;
            }
            count = count
                .checked_add(block.operations.len() as u32 + 1 + u32::from(extra))
                .ok_or_else(|| b.error(ErrorKind::Limit, "PC overflow"))?;
        }
        boundaries.push(count);
        let output = &mut ir.package.functions[f.output.index()];
        b.reserve(&mut output.code, count as usize)?;
        // Iterate layout by reference, then reclaim operations as each block is consumed.
        let mut blocks = f.blocks;
        for (position, &id) in f.layout.iter().enumerate() {
            let block = &mut blocks[id.0 as usize];
            for op in block.operations.drain(..) {
                b.span = op.span;
                b.work(1)?;
                source_run(output, source(ir.source, op.span), b)?;
                output.code.push(op.instruction);
            }
            b.release(std::mem::take(&mut block.operations));
            let Some((term, span)) = block.terminator.take() else {
                continue;
            };
            let next = f.layout.get(position + 1);
            let fallback = bridge(&term, next);
            let instruction = match term {
                Terminator::Jump(id) => {
                    bc::Instruction::new(bc::Opcode::Jump, target(&pcs, id, b)?, 0, 0)
                }
                Terminator::Leave(id) => {
                    bc::Instruction::new(bc::Opcode::Leave, target(&pcs, id, b)?, 0, 0)
                }
                Terminator::BranchLt {
                    left,
                    right,
                    yes,
                    no,
                } => {
                    let (op, branch) = if Some(&no) == next {
                        (bc::Opcode::BranchLt, yes)
                    } else {
                        (bc::Opcode::BranchNotLt, no)
                    };
                    bc::Instruction::new(
                        op,
                        left.operand(),
                        target(&pcs, branch, b)?,
                        right.operand(),
                    )
                }
                Terminator::BranchBool { value, yes, no } if Some(&no) == next => {
                    bc::Instruction::new(
                        bc::Opcode::BranchTrue,
                        value.operand(),
                        target(&pcs, yes, b)?,
                        0,
                    )
                }
                Terminator::BranchBool { value, no, .. } => bc::Instruction::new(
                    bc::Opcode::BranchBool,
                    value.operand(),
                    target(&pcs, no, b)?,
                    0,
                ),
                Terminator::ForRangeStep { base, yes, .. } => bc::Instruction::new(
                    bc::Opcode::ForRangeStep,
                    base.operand(),
                    target(&pcs, yes, b)?,
                    0,
                ),
                Terminator::BranchProvided { value, yes, .. } => bc::Instruction::new(
                    bc::Opcode::BranchProvided,
                    value.operand(),
                    target(&pcs, yes, b)?,
                    0,
                ),
                Terminator::BranchNull { value, null, .. } => bc::Instruction::new(
                    bc::Opcode::BranchNull,
                    value.operand(),
                    target(&pcs, null, b)?,
                    0,
                ),
                Terminator::Return(value) => {
                    bc::Instruction::new(bc::Opcode::Return, value.operand(), 0, 0)
                }
                Terminator::Throw(value) => {
                    bc::Instruction::new(bc::Opcode::Throw, value.operand(), 0, 0)
                }
                Terminator::MatchFail => bc::Instruction::new(bc::Opcode::MatchFail, 0, 0, 0),
                Terminator::Rethrow => bc::Instruction::new(bc::Opcode::Rethrow, 0, 0, 0),
                Terminator::EndFinally(region) => {
                    bc::Instruction::new(bc::Opcode::EndFinally, region.0, 0, 0)
                }
            };
            b.span = span;
            b.work(1)?;
            source_run(output, source(ir.source, span), b)?;
            output.code.push(instruction);
            if let Some(next) = fallback {
                b.work(1)?;
                output.code.push(bc::Instruction::new(
                    bc::Opcode::Jump,
                    target(&pcs, next, b)?,
                    0,
                    0,
                ));
            }
        }
        let regions_capacity = f.regions.capacity() * size_of::<Region>();
        for region in f.regions {
            let region = bc::ExceptionRegion {
                protected: range(&boundaries, region.protected, b)?,
                catch: region
                    .catch
                    .map(|(r, exception)| {
                        range(&boundaries, r, b).map(|range| bc::CatchRegion { range, exception })
                    })
                    .transpose()?,
                finally: region
                    .finally
                    .map(|r| range(&boundaries, r, b))
                    .transpose()?,
            };
            b.push(&mut output.regions, region)?;
        }
        b.release(pcs);
        b.release(boundaries);
        b.release(blocks);
        b.release(f.layout);
        b.release_bytes(regions_capacity);
    }
    b.release(std::mem::take(&mut ir.functions));
    Ok(())
}

pub(super) fn emit(
    mut ir: IrModule,
    host_types: &[bc::HostTypeSupport],
) -> Result<Compilation, Box<Error>> {
    write(&mut ir)?;
    super::constants::intern(&mut ir.package, &mut ir.budget)?;
    super::signatures::intern(&mut ir.package, &mut ir.budget)?;
    super::descriptors::intern(&mut ir.package, &mut ir.budget)?;
    let b = &mut ir.budget;
    b.span = ir.metadata.source_span;
    let program = b.verify(
        ir.package,
        ir.options.bytecode_limits,
        ir.metadata.capacity_bytes,
    )?;
    let resume = super::resume::build(&program, &[&ir.metadata], host_types, b)?;
    let stats = b.verified_stats(&program, ir.metadata.capacity_bytes)?;
    Ok(Compilation {
        program,
        resume,
        stats,
        metadata: ir.metadata,
        entry: ir.entry,
    })
}
fn source(file: bc::SourceId, span: crate::TextRange) -> bc::SourceSpan {
    bc::SourceSpan {
        file,
        start: span.start().into(),
        end: span.end().into(),
    }
}

fn target(pcs: &[Option<u32>], id: BlockId, b: &super::budget::Budget) -> Result<u32, Box<Error>> {
    pcs.get(id.0 as usize)
        .copied()
        .flatten()
        .ok_or_else(|| b.error(ErrorKind::InvalidIr, "edge to an unlaid block"))
}
fn range(
    boundaries: &[u32],
    r: std::ops::Range<u32>,
    b: &super::budget::Budget,
) -> Result<bc::PcRange, Box<Error>> {
    match (
        boundaries.get(r.start as usize).copied(),
        boundaries.get(r.end as usize).copied(),
    ) {
        (Some(start), Some(end)) if start < end => Ok(bc::PcRange {
            start: bc::Pc(start),
            end: bc::Pc(end),
        }),
        _ => Err(b.error(ErrorKind::InvalidIr, "empty/invalid region layout range")),
    }
}
