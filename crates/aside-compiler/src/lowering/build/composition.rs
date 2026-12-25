//! Lexical children collection and sequential iteration with owned cleanup.
use super::*;

impl FunctionBuilder<'_, '_> {
    pub(super) fn collects(&self, node: h::NodeId) -> bool {
        self.l.m.hir().collects(node)
    }

    pub(super) fn children_value(
        &mut self,
        node: h::NodeId,
        depth: usize,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        let children = self.destination(demand)?;
        let descriptor = self.descriptor(bc::Descriptor::Sequence(
            bc::RegWindow {
                start: children,
                len: 0,
            },
            None,
        ))?;
        self.op(
            bc::Opcode::MakeArray,
            children.operand(),
            descriptor.0,
            0,
            node,
        )?;
        let previous = self.collector.replace(children);
        let no_wait = std::mem::replace(&mut self.no_wait, true);
        for body in self.l.m.hir().children(node) {
            self.discard(body, depth)?;
            if self.current.is_none() {
                break;
            }
        }
        self.collector = previous;
        self.no_wait = no_wait;
        if self.current.is_some() {
            Ok(Some(children))
        } else {
            if !matches!(demand, Demand::Into(_)) {
                self.release(children);
            }
            Ok(None)
        }
    }

    pub(super) fn for_node(
        &mut self,
        node: h::NodeId,
        index: Option<h::NodeId>,
        pattern: h::NodeId,
        source: h::NodeId,
        body: h::NodeId,
        depth: usize,
    ) -> Result<(), Box<Error>> {
        let expr = self.l.m.hir().node(source);
        let (base, range) = if let (
            H::Range,
            Form::Binary {
                left,
                operator,
                right,
            },
        ) = (expr.kind, expr.form)
        {
            let depth = self.expression_depth(source, depth)?;
            let Some(lower) = self.value(left, depth)? else {
                return Ok(());
            };
            let window = self.registers.get(4, &mut self.l.b)?;
            let base = window.start;
            self.op(bc::Opcode::Move, base.operand(), lower.operand(), 0, left)?;
            self.release(lower);
            let Some(upper) = self.value(right, depth)? else {
                self.registers.release(window);
                return Ok(());
            };
            self.op(
                bc::Opcode::ForRangeInit,
                base.operand(),
                upper.operand(),
                u32::from(operator.kind == K::RangeInclusive),
                source,
            )?;
            self.release(upper);
            (base, Some(window))
        } else {
            let Some(input) = self.value(source, depth)? else {
                return Ok(());
            };
            let iterator = self.temp()?;
            self.op(
                bc::Opcode::IterInit,
                iterator.operand(),
                input.operand(),
                0,
                node,
            )?;
            self.release(input);
            (iterator, None)
        };
        let index_registers = match index {
            Some(binding) if self.l.m.hir().node(binding).kind == H::NamePattern => {
                Some((binding, self.constant(bc::Const::Int(-1), binding)?))
            }
            _ => None,
        };
        let head = self.block()?;
        let body_block = self.block()?;
        let end = self.block()?;
        self.terminate(Terminator::Jump(head), node)?;
        let begin = self.ir.layout.len() as u32;
        let protected_depth = self.protected_depth;
        let (value, cleanup) = if range.is_some() {
            (bc::Reg(base.0 + 3), None)
        } else {
            self.start(head)?;
            let region = bc::RegionId(self.ir.regions.len() as u32);
            self.l.b.push(
                &mut self.ir.regions,
                Region {
                    protected: 0..0,
                    catch: None,
                    finally: None,
                },
            )?;
            self.protected_depth += 1;
            let exhausted = self.block()?;
            let done = self.temp()?;
            let value = self.temp()?;
            self.op(
                bc::Opcode::IterAdvance,
                done.operand(),
                base.operand(),
                value.operand(),
                node,
            )?;
            self.terminate(
                Terminator::BranchBool {
                    value: done,
                    yes: exhausted,
                    no: body_block,
                },
                node,
            )?;
            self.release(done);
            (value, Some((region, exhausted)))
        };
        self.start(body_block)?;
        if let Some((binding, index)) = index_registers {
            self.op(
                bc::Opcode::AddIntImm,
                index.operand(),
                index.operand(),
                1,
                binding,
            )?;
            self.bind_value(binding, index, depth, true)?;
        }
        self.bind_value(pattern, value, depth, true)?;
        if range.is_some() {
            self.note_local(pattern, LocalType::Int)?;
        }
        if range.is_none() {
            self.release(value);
        }
        self.l.b.push(
            &mut self.loops,
            LoopTarget {
                node,
                next: head,
                end,
                protected_depth,
                next_protected_depth: self.protected_depth,
                has_break: false,
            },
        )?;
        self.discard(body, depth)?;
        if self.current.is_some() {
            self.close_scope(node, node)?;
            self.terminate(Terminator::Jump(head), node)?;
        }
        self.loops.pop();
        if let Some((region, exhausted)) = cleanup {
            self.start(exhausted)?;
            self.terminate(Terminator::Leave(end), node)?;
            self.protected_depth = protected_depth;
            self.ir.regions[region.index()].protected = begin..self.ir.layout.len() as u32;
            let cleanup = self.block()?;
            let begin = self.ir.layout.len() as u32;
            self.start(cleanup)?;
            self.op(bc::Opcode::IterClose, base.operand(), 0, 0, node)?;
            self.terminate(Terminator::EndFinally(region), node)?;
            self.ir.regions[region.index()].finally = Some(begin..self.ir.layout.len() as u32);
        } else {
            self.start(head)?;
            self.terminate(
                Terminator::ForRangeStep {
                    base,
                    yes: body_block,
                    no: end,
                },
                node,
            )?;
        }
        self.start(end)?;
        if let Some((_, index)) = index_registers {
            self.release(index);
        }
        if let Some(window) = range {
            self.registers.release(window);
        } else {
            self.release(base);
        }
        Ok(())
    }
}
