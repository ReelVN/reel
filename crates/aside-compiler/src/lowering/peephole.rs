//! Safe post-lowering IR peephole optimizations.
//!
//! Runs immediately before bytecode emission on each lowered [`Function`],
//! cleaning up redundant register moves, threading empty jump trampolines
//! without crossing exception-region boundaries, and pruning unreachable
//! blocks when no exception regions are present.
use super::{Error, budget::Budget, ir::*};
use aside_vm::bytecode as bc;

const MAX_THREAD_HOPS: usize = 16;

/// Apply semantics-preserving peephole cleanups to a single lowered IR function.
pub(super) fn optimize(f: &mut Function, b: &mut Budget) -> Result<(), Box<Error>> {
    if f.layout.is_empty() {
        return Ok(());
    }
    clean_moves(f, b)?;
    thread_jumps(f, b)?;
    if f.regions.is_empty() {
        prune_unreachable(f, b)?;
    }
    Ok(())
}

/// Remove pure self-moves (`Move r, r`) and fold `Move dst, src; Return/Throw dst`
/// when there are no exception regions that could observe `dst` on unwind/finally.
fn clean_moves(f: &mut Function, b: &mut Budget) -> Result<(), Box<Error>> {
    let no_regions = f.regions.is_empty();
    b.work(f.layout.len() as u64)?;
    for &id in &f.layout {
        let block = &mut f.blocks[id.0 as usize];
        let before = block.operations.len();
        b.work(before as u64)?;
        block.operations.retain(|op| {
            !(op.instruction.opcode == bc::Opcode::Move as u16
                && op.instruction.operands[0] == op.instruction.operands[1])
        });
        let removed = before - block.operations.len();
        b.stats.instructions = b.stats.instructions.saturating_sub(removed);

        if no_regions
            && let Some(last) = block.operations.last()
            && last.instruction.opcode == bc::Opcode::Move as u16
        {
            let dst = last.instruction.operands[0];
            let src = bc::Reg(last.instruction.operands[1] as u8);
            match &mut block.terminator {
                Some((Terminator::Return(ret), _)) if ret.operand() == dst => {
                    *ret = src;
                    block.operations.pop();
                    b.stats.instructions = b.stats.instructions.saturating_sub(1);
                }
                Some((Terminator::Throw(val), _)) if val.operand() == dst => {
                    *val = src;
                    block.operations.pop();
                    b.stats.instructions = b.stats.instructions.saturating_sub(1);
                }
                _ => {}
            }
        }
    }
    Ok(())
}

/// Thread terminator targets through empty `Jump` trampoline blocks that remain
/// within the exact same set of exception regions.
fn thread_jumps(f: &mut Function, b: &mut Budget) -> Result<(), Box<Error>> {
    let block_count = f.blocks.len();
    b.work(block_count as u64)?;
    let mut layout_pos = b.filled(block_count, u32::MAX)?;
    for (pos, &id) in f.layout.iter().enumerate() {
        if let Some(slot) = layout_pos.get_mut(id.0 as usize) {
            *slot = pos as u32;
        }
    }

    let mut trampoline = b.filled(block_count, None)?;
    for &id in &f.layout {
        let block = &f.blocks[id.0 as usize];
        if block.operations.is_empty()
            && let Some((Terminator::Jump(next), _)) = block.terminator
            && next != id
        {
            let a = layout_pos[id.0 as usize];
            let c = layout_pos.get(next.0 as usize).copied().unwrap_or(u32::MAX);
            if a != u32::MAX && c != u32::MAX && same_regions(&f.regions, a, c) {
                trampoline[id.0 as usize] = Some(next);
            }
        }
    }

    for &id in &f.layout {
        b.work(1)?;
        let Some((term, _)) = &mut f.blocks[id.0 as usize].terminator else {
            continue;
        };
        match term {
            Terminator::Jump(target) | Terminator::Leave(target) => {
                *target = resolve(*target, &trampoline);
            }
            Terminator::BranchBool { yes, no, .. }
            | Terminator::BranchLt { yes, no, .. }
            | Terminator::ForRangeStep { yes, no, .. }
            | Terminator::BranchProvided { yes, no, .. } => {
                *yes = resolve(*yes, &trampoline);
                *no = resolve(*no, &trampoline);
            }
            Terminator::BranchNull {
                null, value_block, ..
            } => {
                *null = resolve(*null, &trampoline);
                *value_block = resolve(*value_block, &trampoline);
            }
            Terminator::Return(_)
            | Terminator::Throw(_)
            | Terminator::MatchFail
            | Terminator::Rethrow
            | Terminator::EndFinally(_) => {}
        }
    }

    b.release(trampoline);
    b.release(layout_pos);
    Ok(())
}

fn resolve(mut target: BlockId, trampoline: &[Option<BlockId>]) -> BlockId {
    for _ in 0..MAX_THREAD_HOPS {
        let Some(Some(next)) = trampoline.get(target.0 as usize) else {
            break;
        };
        if *next == target {
            break;
        }
        target = *next;
    }
    target
}

fn same_regions(regions: &[Region], a: u32, b: u32) -> bool {
    regions.iter().all(|r| {
        r.protected.contains(&a) == r.protected.contains(&b)
            && r.catch
                .as_ref()
                .is_some_and(|(range, _)| range.contains(&a))
                == r.catch
                    .as_ref()
                    .is_some_and(|(range, _)| range.contains(&b))
            && r.finally.as_ref().is_some_and(|range| range.contains(&a))
                == r.finally.as_ref().is_some_and(|range| range.contains(&b))
    })
}

/// Remove blocks unreachable from the entry block when there are no exception regions.
fn prune_unreachable(f: &mut Function, b: &mut Budget) -> Result<(), Box<Error>> {
    let block_count = f.blocks.len();
    let mut reachable = b.filled(block_count, false)?;
    let mut stack = Vec::new();
    let entry = f.layout[0];
    if let Some(slot) = reachable.get_mut(entry.0 as usize) {
        *slot = true;
        b.push(&mut stack, entry)?;
    }
    while let Some(id) = stack.pop() {
        b.work(1)?;
        let Some((term, _)) = &f.blocks[id.0 as usize].terminator else {
            continue;
        };
        let mut visit = |target: BlockId, stack: &mut Vec<BlockId>| -> Result<(), Box<Error>> {
            if let Some(slot) = reachable.get_mut(target.0 as usize)
                && !*slot
            {
                *slot = true;
                b.push(stack, target)?;
            }
            Ok(())
        };
        match *term {
            Terminator::Jump(t) | Terminator::Leave(t) => visit(t, &mut stack)?,
            Terminator::BranchBool { yes, no, .. }
            | Terminator::BranchLt { yes, no, .. }
            | Terminator::ForRangeStep { yes, no, .. }
            | Terminator::BranchProvided { yes, no, .. } => {
                visit(yes, &mut stack)?;
                visit(no, &mut stack)?;
            }
            Terminator::BranchNull {
                null, value_block, ..
            } => {
                visit(null, &mut stack)?;
                visit(value_block, &mut stack)?;
            }
            Terminator::Return(_)
            | Terminator::Throw(_)
            | Terminator::MatchFail
            | Terminator::Rethrow
            | Terminator::EndFinally(_) => {}
        }
    }
    b.release(stack);

    for &id in &f.layout {
        if !reachable[id.0 as usize] {
            let ops = std::mem::take(&mut f.blocks[id.0 as usize].operations);
            b.stats.instructions = b.stats.instructions.saturating_sub(ops.len());
            b.release(ops);
        }
    }
    f.layout.retain(|id| reachable[id.0 as usize]);
    b.release(reachable);
    Ok(())
}
