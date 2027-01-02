use super::*;

impl FunctionBuilder<'_, '_> {
    pub(super) fn value(
        &mut self,
        n: h::NodeId,
        depth: usize,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        let collector = self.collector.take();
        let value = self.expr(n, depth)?;
        self.collector = collector;
        if value.is_none() && self.current.is_some() {
            return Err(self.l.b.error(
                ErrorKind::Unsupported,
                "expression does not produce a value",
            ));
        }
        Ok(value)
    }
    pub(super) fn expr(
        &mut self,
        n: h::NodeId,
        depth: usize,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        self.expr_use(n, depth, Demand::Value)
    }
    pub(super) fn expr_use(
        &mut self,
        n: h::NodeId,
        depth: usize,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        let value = self.expression(n, depth, demand)?;
        match (demand, value) {
            (Demand::Discard, Some(value)) => {
                self.release(value);
                Ok(None)
            }
            (Demand::Into(dest), Some(value)) if dest != value => {
                self.op(bc::Opcode::Move, dest.operand(), value.operand(), 0, n)?;
                self.release(value);
                Ok(Some(dest))
            }
            _ => Ok(value),
        }
    }
    pub(super) fn discard(&mut self, n: h::NodeId, depth: usize) -> Result<(), Box<Error>> {
        self.expr_use(n, depth, Demand::Discard).map(|_| ())
    }
    pub(super) fn expression_depth(
        &mut self,
        n: h::NodeId,
        depth: usize,
    ) -> Result<usize, Box<Error>> {
        self.l.b.span = self.span(n);
        self.l.b.work(1)?;
        if depth >= self.l.b.limits.max_depth {
            return Err(self
                .l
                .b
                .error(ErrorKind::Limit, "source lowering depth exceeded"));
        }
        Ok(depth + 1)
    }
    fn expression(
        &mut self,
        n: h::NodeId,
        depth: usize,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        let depth = self.expression_depth(n, depth)?;
        let kind = self.l.m.hir().node(n).kind;
        let form = self.l.m.hir().node(n).form;
        if let Form::Call {
            callee, arguments, ..
        } = form
            && self.l.m.facts()[n.0 as usize].intrinsic
                == Some(crate::semantic::Intrinsic::EnumCase)
        {
            return self.enum_value(n, callee, arguments, depth);
        }
        if matches!(kind, H::Name | H::Member)
            && let Some(value) = self.l.external_constant(n)?
        {
            return self.constant_to(value, n, demand).map(Some);
        }
        if matches!(kind, H::Name | H::Member)
            && let Some(native) = self.l.native(n)?
        {
            return self.native_reference(native, n, demand).map(Some);
        }
        if matches!(kind, H::Name | H::Member)
            && let Some(global) = self.l.global(n)?
        {
            return self.global_reference(global, n, demand).map(Some);
        }
        match (kind, form) {
            (H::Enum | H::TypeAlias, _) => Ok(None),
            (
                H::Member | H::Index | H::Call,
                Form::Member { chain: true, .. }
                | Form::Index { chain: true, .. }
                | Form::Call { chain: true, .. },
            ) => self.optional_chain(n, depth - 1, demand),
            (H::Module | H::Block, _) => self.block_value(n, kind, form, depth, demand),
            (
                H::ExpressionStatement,
                Form::Statement {
                    expression,
                    terminated,
                },
            ) => self.statement_value(expression, terminated, depth, demand),
            (H::Group, Form::Single { child })
            | (
                H::ModifiedDeclaration,
                Form::Modified {
                    declaration: child, ..
                },
            ) => self.expr_use(child, depth, demand),
            (
                H::Let,
                Form::Binding {
                    pattern,
                    initializer,
                    ..
                },
            ) => self.binding_value(n, pattern, initializer, depth),
            (H::Function, _) | (H::Import, _) => Ok(None),
            (H::Class, Form::Class { base, .. }) => self.class_value(n, base, depth),
            (H::Name, _) => {
                let symbol = self.l.m.facts()[n.0 as usize].symbol.ok_or_else(|| {
                    self.l
                        .b
                        .error(ErrorKind::MissingLink, "name lacks analyzed binding")
                })?;
                Ok(Some(self.read(symbol, n, demand)?))
            }
            (H::Closure, _) => {
                let function = self.l.m.facts()[n.0 as usize].function.ok_or_else(|| {
                    self.l
                        .b
                        .error(ErrorKind::InvalidIr, "closure lacks analyzed identity")
                })?;
                Ok(Some(self.closure(function, n, demand)?))
            }
            (H::Literal, Form::Literal { token }) => self.literal_value(n, token, demand),
            (H::String, _) => self.string_value(n, depth, demand),
            (H::Tuple | H::Array, Form::Sequence) => self.sequence(n, depth, demand),
            (H::Object, Form::Sequence) => self.dict(n, depth, demand),
            (H::Index | H::Member, _) => self.flat_chain(n, depth, demand),
            (H::Prefix, Form::Unary { operator, value }) => {
                self.prefix_value(n, operator, value, depth, demand)
            }
            (
                H::Binary,
                Form::Binary {
                    left,
                    operator,
                    right,
                },
            ) if demand == Demand::Discard
                && matches!(operator.kind, K::AndAnd | K::OrOr | K::QuestionQuestion) =>
            {
                if operator.kind == K::QuestionQuestion {
                    self.discard_coalesce(n, left, right, depth)?;
                } else {
                    self.discard_logical(n, depth)?;
                }
                Ok(None)
            }
            (H::Binary, _) => {
                if !self.preserve_expressions
                    && self.l.b.limits.max_registers >= 2
                    && let Some(constant) = self.l.constant_value(n)?
                {
                    return if demand == Demand::Discard {
                        if let bc::Const::Utf8(text) = constant {
                            self.l.b.release_bytes(text.len());
                        }
                        Ok(None)
                    } else {
                        Ok(Some(self.constant_to(constant, n, demand)?))
                    };
                }
                self.flat_chain(n, depth, demand)
            }
            (
                H::Range,
                Form::Binary {
                    left,
                    operator,
                    right,
                },
            ) => {
                let Some(left) = self.value(left, depth)? else {
                    return Ok(None);
                };
                let Some(right) = self.value(right, depth)? else {
                    self.release(left);
                    return Ok(None);
                };
                let out = self.destination(demand)?;
                self.op(
                    if operator.kind == K::RangeInclusive {
                        bc::Opcode::MakeRangeInclusive
                    } else {
                        bc::Opcode::MakeRange
                    },
                    out.operand(),
                    left.operand(),
                    right.operand(),
                    n,
                )?;
                self.release(left);
                self.release(right);
                Ok(Some(out))
            }
            (H::Assignment, _) => {
                self.assignment(n, depth)?;
                Ok(None)
            }
            (
                H::If,
                Form::Condition {
                    pattern,
                    condition,
                    body,
                    otherwise,
                },
            ) => self.condition(n, (pattern, condition), body, otherwise, depth, demand),
            (H::Match, Form::Match { value }) => self.match_value(n, value, depth, demand),
            (H::Call, Form::Call { chain: false, .. }) => self.flat_chain(n, depth, demand),
            (H::Return, Form::Transfer { value, .. }) => self.return_value(n, value, depth),
            (H::Yield, Form::Transfer { value, .. }) => {
                let input = if let Some(value) = value {
                    let Some(value) = self.value(value, depth)? else {
                        return Ok(None);
                    };
                    value
                } else {
                    self.constant(bc::Const::Null, n)?
                };
                let result = self.destination(demand)?;
                self.op(bc::Opcode::Yield, result.operand(), input.operand(), 0, n)?;
                self.release(input);
                Ok(Some(result))
            }
            (H::Throw, Form::Transfer { value, .. }) => self.throw_value(n, value, depth),
            (
                H::Try,
                Form::Try {
                    body,
                    catch,
                    finally,
                },
            ) => {
                self.try_node(n, body, catch, finally, depth)?;
                Ok(None)
            }
            (
                H::While,
                Form::Condition {
                    pattern,
                    condition,
                    body,
                    otherwise: None,
                },
            ) => {
                self.loop_node(n, pattern, Some(condition), body, depth)?;
                Ok(None)
            }
            (H::Loop, Form::Single { child }) => {
                self.loop_node(n, None, None, child, depth)?;
                Ok(None)
            }
            (
                H::For,
                Form::For {
                    index,
                    pattern,
                    source,
                    body,
                    asynchronous: false,
                },
            ) => {
                self.for_node(n, index, pattern, source, body, depth)?;
                Ok(None)
            }
            (H::Label, Form::Label { body, .. }) => self.expr_use(body, depth, demand),
            (H::Break | H::Continue, _) => self.loop_transfer(n, kind),
            _ => {
                let message = match (kind, form) {
                    (
                        H::For,
                        Form::For {
                            asynchronous: true, ..
                        },
                    ) => "'for await' loops are not supported",
                    _ => "this expression form is not supported",
                };
                Err(self.l.b.error(ErrorKind::Unsupported, message))
            }
        }
    }
    fn block_value(
        &mut self,
        n: h::NodeId,
        kind: H,
        form: Form,
        depth: usize,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        self.enter_scope(n)?;
        let tail = match form {
            Form::Block { tail } => tail,
            _ if kind == H::Module
                && self.l.m.entry_context() != crate::semantic::AnalysisContext::Module =>
            {
                self.l.b.work(self.l.m.hir().elements(n).len() as u64)?;
                self.l.m.hir().expression_tail(n)
            }
            _ => None,
        };
        let mut result = None;
        self.l.b.work(self.l.m.hir().elements(n).len() as u64)?;
        for child in self.l.m.hir().children(n) {
            if self.current.is_none() {
                break;
            }
            if let Some(old) = result.take() {
                self.release(old);
            }
            let value = self.expr_use(
                child,
                depth,
                if tail == Some(child) {
                    demand
                } else {
                    Demand::Discard
                },
            )?;
            if tail == Some(child) {
                result = value;
            } else if let Some(value) = value {
                self.release(value);
            }
        }
        if demand != Demand::Discard
            && self.current.is_some()
            && result.is_none()
            && kind == H::Block
        {
            result = Some(self.constant_to(bc::Const::Null, n, demand)?);
        }
        self.close_scope(n, n)?;
        Ok(result)
    }
    fn statement_value(
        &mut self,
        expression: h::NodeId,
        terminated: bool,
        depth: usize,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        if let Form::Spread { value } = self.l.m.hir().node(expression).form {
            let collector = self
                .collector
                .expect("bound children spread has a collector");
            if let Some(value) = self.value(value, depth)? {
                self.op(
                    bc::Opcode::ChildrenSpread,
                    collector.operand(),
                    value.operand(),
                    0,
                    expression,
                )?;
                self.release(value);
            }
            return Ok(None);
        }
        let collects = self.collector.is_some() && self.collects(expression);
        let value = self.expr_use(
            expression,
            depth,
            if collects {
                Demand::Value
            } else if terminated {
                Demand::Discard
            } else {
                demand
            },
        )?;
        if let (Some(collector), Some(value)) = (self.collector, value)
            && collects
        {
            self.op(
                bc::Opcode::ChildrenPush,
                collector.operand(),
                value.operand(),
                0,
                expression,
            )?;
        }
        if terminated || demand == Demand::Discard {
            if let Some(value) = value {
                self.release(value);
            }
            Ok(None)
        } else {
            Ok(value)
        }
    }
    fn binding_value(
        &mut self,
        _n: h::NodeId,
        pattern: h::NodeId,
        initializer: Option<h::NodeId>,
        depth: usize,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        if let Some(initializer) = initializer {
            let value = if self.l.m.hir().node(pattern).kind == H::NamePattern {
                self.operand(initializer, depth)?
            } else {
                self.value(initializer, depth)?
            };
            let Some(value) = value else {
                return Ok(None);
            };
            self.bind_value(pattern, value, depth, false)?;
            if !self.preserve_expressions {
                self.note_constructor(pattern, initializer)?;
            }
            self.release(value);
        }
        Ok(None)
    }
    fn literal_value(
        &mut self,
        n: h::NodeId,
        token: h::HirToken,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        let constant = match token.kind {
            K::Null => bc::Const::Null,
            K::True => bc::Const::Bool(true),
            K::False => bc::Const::Bool(false),
            K::Number => self.number(self.l.m.hir().text(token.span), false)?,
            _ => {
                return Err(self
                    .l
                    .b
                    .error(ErrorKind::Unsupported, "unsupported scalar literal"));
            }
        };
        Ok(Some(self.constant_to(constant, n, demand)?))
    }
    fn prefix_value(
        &mut self,
        n: h::NodeId,
        operator: h::HirToken,
        value: h::NodeId,
        depth: usize,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        // Treat the negative int64 minimum as a single source constant.
        if operator.kind == K::Minus
            && let Form::Literal { token } = self.l.m.hir().node(value).form
            && token.kind == K::Number
        {
            let constant = self.number(self.l.m.hir().text(token.span), true)?;
            return Ok(Some(self.constant_to(constant, n, demand)?));
        }
        if !self.preserve_expressions
            && matches!(operator.kind, K::Minus | K::Plus | K::Bang | K::Tilde)
            && let Some(constant) = self.l.constant_value(n)?
        {
            return if demand == Demand::Discard {
                if let bc::Const::Utf8(text) = constant {
                    self.l.b.release_bytes(text.len());
                }
                Ok(None)
            } else {
                Ok(Some(self.constant_to(constant, n, demand)?))
            };
        }
        let opcode = match operator.kind {
            K::Minus => bc::Opcode::Neg,
            K::Plus => bc::Opcode::Pos,
            K::Bang => bc::Opcode::Not,
            K::Tilde => bc::Opcode::BitNot,
            K::Await => bc::Opcode::Await,
            _ => {
                return Err(self
                    .l
                    .b
                    .error(ErrorKind::Unsupported, "'yield' is only supported inside a generator function"));
            }
        };
        let Some(input) = self.operand(value, depth)? else {
            return Ok(None);
        };
        let top = if opcode == bc::Opcode::Await {
            self.prepare_await(n)?;
            self.registers.high
        } else {
            0
        };
        let out = self.destination(demand)?;
        self.op(opcode, out.operand(), input.operand(), top, n)?;
        self.release(input);
        Ok(Some(out))
    }
    fn prepare_await(&mut self, n: h::NodeId) -> Result<(), Box<Error>> {
        // Free temporaries and lexical scopes suffice. A later iteration may
        // also have used registers above the current high-water mark.
        let mut dead = self.registers.dead_slots();
        let mut live_local = [false; bc::MAX_REGISTERS as usize];
        let span = self.span(n);
        // Disjoint scopes can share slots, so local count is no longer
        // bounded by the register high-water mark.
        self.l
            .b
            .work(self.registers.high as u64 + self.locals.len() as u64)?;
        for &(symbol, id, _) in &self.locals {
            let symbol = &self.l.m.symbols()[symbol.0 as usize];
            let scope = self.l.m.scopes()[symbol.scope.0 as usize].span;
            let reg = self.def.bindings[id.index()].storage.reg().0 as usize;
            if scope.end() <= span.start()
                || (scope.start() >= span.end()
                    && self
                        .loops
                        .iter()
                        .any(|l| self.span(l.node).contains_range(scope)))
            {
                dead[reg] = true;
            } else if scope.contains_range(span) {
                live_local[reg] = true;
            }
        }
        for (d, live) in dead.iter_mut().zip(live_local) {
            if live {
                *d = false;
            }
        }
        let mut null = None;
        for (i, _) in dead
            .iter()
            .enumerate()
            .take(self.registers.high as usize)
            .filter(|(_, d)| **d)
        {
            // Clearing a future argument must leave its slot reserved.
            let id = match null {
                Some(id) => id,
                None => *null.insert(self.constant_id(bc::Const::Null)?),
            };
            self.emit_op(
                bc::Instruction::new(bc::Opcode::LoadConst, i as u32, id.0, 0),
                n,
            )?;
        }
        Ok(())
    }

    pub(super) fn binary_value(
        &mut self,
        n: h::NodeId,
        left: bc::Reg,
        operator: h::HirToken,
        right: h::NodeId,
        depth: usize,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        if operator.kind == K::Is {
            let ty = self.l.ty(self.l.m.facts()[right.0 as usize].ty, 0)?;
            let out = self.destination(demand)?;
            self.op(bc::Opcode::Is, out.operand(), left.operand(), ty.0, n)?;
            self.release(left);
            return Ok(Some(out));
        }
        if matches!(operator.kind, K::AndAnd | K::OrOr | K::QuestionQuestion) {
            return self.short_circuit(n, left, operator.kind, right, depth, demand);
        }
        let opcode = binary(operator.kind).ok_or_else(|| {
            self.l.b.error(
                ErrorKind::Unsupported,
                "this binary operator is not supported",
            )
        })?;
        if !self.preserve_expressions {
            if opcode == bc::Opcode::Eq
                && let Some(constant) = self.l.constant_value(right)?
            {
                if matches!(constant, bc::Const::Int(_) | bc::Const::FloatBits(_)) {
                    let id = self.constant_id(constant)?;
                    let out = self.destination(demand)?;
                    self.op(bc::Opcode::EqNumber, out.operand(), left.operand(), id.0, n)?;
                    self.release(left);
                    return Ok(Some(out));
                }
                if let bc::Const::Utf8(text) = constant {
                    self.l.b.release_bytes(text.len());
                }
            } else if let Some(imm_op) = int_imm_opcode(opcode)
                && let Some(constant) = self.l.constant_value(right)?
            {
                if let bc::Const::Int(v) = constant
                    && let Ok(imm) = i8::try_from(v)
                {
                    let out = self.destination(demand)?;
                    self.op(imm_op, out.operand(), left.operand(), imm as u8 as u32, n)?;
                    self.release(left);
                    return Ok(Some(out));
                }
                if let bc::Const::Utf8(text) = constant {
                    self.l.b.release_bytes(text.len());
                }
            }
        }
        let Some(right) = self.operand(right, depth)? else {
            self.release(left);
            return Ok(None);
        };
        self.binary_op(opcode, left, right, n, demand).map(Some)
    }

    pub(super) fn binary_op(
        &mut self,
        opcode: bc::Opcode,
        left: bc::Reg,
        right: bc::Reg,
        n: h::NodeId,
        demand: Demand,
    ) -> Result<bc::Reg, Box<Error>> {
        let span = self.span(n);
        // Fold two adjacent small integer loads only when the same B01
        // immediate represents the result. Errors stay at the operator.
        if !self.preserve_expressions
            && self.registers.is_temp(left)
            && self.registers.is_temp(right)
            && let Some(block) = self.current
            && let ops = &mut self.ir.blocks[block.0 as usize].operations
            && let [.., lhs, rhs] = ops.as_mut_slice()
            && lhs.instruction.opcode == bc::Opcode::LoadInt16 as u16
            && lhs.instruction.operands[0] == left.operand()
            && rhs.instruction.opcode == bc::Opcode::LoadInt16 as u16
            && rhs.instruction.operands[0] == right.operand()
        {
            let a = lhs.instruction.operands[1] as i16;
            let b = rhs.instruction.operands[1] as i16;
            let value = match opcode {
                bc::Opcode::Add => a.checked_add(b),
                bc::Opcode::Sub => a.checked_sub(b),
                bc::Opcode::Mul => a.checked_mul(b),
                _ => None,
            };
            if let Some(value) = value {
                let out = if let Demand::Into(dest) = demand {
                    dest
                } else {
                    left
                };
                lhs.instruction = bc::Instruction::new(
                    bc::Opcode::LoadInt16,
                    out.operand(),
                    value as u16 as u32,
                    0,
                );
                lhs.span = span;
                self.registers
                    .written(bc::Opcode::LoadInt16, out.operand(), 0);
                ops.pop();
                self.l.b.stats.instructions -= 1;
                if out != left {
                    self.release(left);
                }
                if out != right {
                    self.release(right);
                }
                return Ok(out);
            }
        }
        if let Some(op) = int_imm_opcode(opcode)
            && self.registers.is_temp(right)
            && let Some(block) = self.current
            && let Some(last) = self.ir.blocks[block.0 as usize].operations.last_mut()
            && last.instruction.opcode == bc::Opcode::LoadInt16 as u16
            && last.instruction.operands[0] == right.operand()
            && let Ok(imm) = i8::try_from(last.instruction.operands[1] as i16)
        {
            let out = if let Demand::Into(dest) = demand {
                dest
            } else {
                right
            };
            last.instruction =
                bc::Instruction::new(op, out.operand(), left.operand(), imm as u8 as u32);
            last.span = span;
            self.registers.written(op, out.operand(), 0);
            self.release(left);
            if out != right {
                self.release(right);
            }
            return Ok(out);
        }
        if matches!(opcode, bc::Opcode::Add | bc::Opcode::Mul)
            && self.registers.is_temp(left)
            && let Some(block) = self.current
            && let Some(last) = self.ir.blocks[block.0 as usize].operations.last_mut()
            && last.instruction.opcode == bc::Opcode::LoadInt16 as u16
            && last.instruction.operands[0] == left.operand()
            && let Ok(imm) = i8::try_from(last.instruction.operands[1] as i16)
        {
            let op = int_imm_opcode(opcode).expect("commutative int imm");
            let out = if let Demand::Into(dest) = demand {
                dest
            } else {
                left
            };
            last.instruction =
                bc::Instruction::new(op, out.operand(), right.operand(), imm as u8 as u32);
            last.span = span;
            self.registers.written(op, out.operand(), 0);
            self.release(right);
            if out != left {
                self.release(left);
            }
            return Ok(out);
        }
        if !self.preserve_expressions
            && opcode == bc::Opcode::Eq
            && self.registers.is_temp(left)
            && let Some(block) = self.current
            && let Some(last_op) = self.ir.blocks[block.0 as usize].operations.last()
            && last_op.instruction.operands[0] == left.operand()
        {
            let numeric_const = if last_op.instruction.opcode == bc::Opcode::LoadInt16 as u16 {
                let value = last_op.instruction.operands[1] as i16 as i64;
                Some(self.constant_id(bc::Const::Int(value))?)
            } else if last_op.instruction.opcode == bc::Opcode::LoadConst as u16 {
                let id = bc::ConstId(last_op.instruction.operands[1]);
                matches!(
                    self.l.package.constants[id.index()],
                    bc::Const::Int(_) | bc::Const::FloatBits(_)
                )
                .then_some(id)
            } else {
                None
            };
            if let Some(id) = numeric_const {
                let out = if let Demand::Into(dest) = demand {
                    dest
                } else {
                    left
                };
                let last = self.ir.blocks[block.0 as usize]
                    .operations
                    .last_mut()
                    .expect("last load");
                last.instruction = bc::Instruction::new(
                    bc::Opcode::EqNumber,
                    out.operand(),
                    right.operand(),
                    id.0,
                );
                last.span = span;
                self.registers
                    .written(bc::Opcode::EqNumber, out.operand(), 0);
                self.release(right);
                if out != left {
                    self.release(left);
                }
                return Ok(out);
            }
        }
        let out = self.destination(demand)?;
        self.op(opcode, out.operand(), left.operand(), right.operand(), n)?;
        self.release(left);
        self.release(right);
        Ok(out)
    }
    fn return_value(
        &mut self,
        n: h::NodeId,
        value: Option<h::NodeId>,
        depth: usize,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        let value = match value {
            Some(value) => {
                let Some(value) = self.operand(value, depth)? else {
                    return Ok(None);
                };
                value
            }
            None => self.constant(bc::Const::Null, n)?,
        };
        self.terminate(Terminator::Return(value), n)?;
        self.release(value);
        Ok(None)
    }
    fn throw_value(
        &mut self,
        n: h::NodeId,
        value: Option<h::NodeId>,
        depth: usize,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        if let Some(value) = value {
            let Some(value) = self.value(value, depth)? else {
                return Ok(None);
            };
            self.terminate(Terminator::Throw(value), n)?;
            self.release(value);
        } else {
            self.terminate(Terminator::Rethrow, n)?;
        }
        Ok(None)
    }
    fn loop_transfer(&mut self, n: h::NodeId, kind: H) -> Result<Option<bc::Reg>, Box<Error>> {
        let target = self.l.m.facts()[n.0 as usize]
            .control
            .as_ref()
            .and_then(|c| c.target)
            .ok_or_else(|| {
                self.l
                    .b
                    .error(ErrorKind::InvalidIr, "loop transfer lacks analyzed target")
            })?;
        self.l.b.work(self.loops.len() as u64)?;
        let target = self
            .loops
            .iter_mut()
            .rev()
            .find(|entry| entry.node == target)
            .ok_or_else(|| {
                self.l
                    .b
                    .error(ErrorKind::InvalidIr, "analyzed loop target not active")
            })?;
        let loop_depth = if kind == H::Break {
            target.protected_depth
        } else {
            target.next_protected_depth
        };
        let loop_node = target.node;
        let target = if kind == H::Break {
            target.has_break = true;
            target.end
        } else {
            target.next
        };
        self.close_scope(loop_node, n)?;
        self.terminate(
            if self.protected_depth > loop_depth {
                Terminator::Leave(target)
            } else {
                Terminator::Jump(target)
            },
            n,
        )?;
        Ok(None)
    }
    fn short_circuit(
        &mut self,
        n: h::NodeId,
        left: bc::Reg,
        operator: K,
        right: h::NodeId,
        depth: usize,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        let out = if let Demand::Into(dest) = demand {
            self.op(bc::Opcode::Move, dest.operand(), left.operand(), 0, n)?;
            dest
        } else {
            left
        };
        let rhs = self.block()?;
        let join = self.block()?;
        let term = match operator {
            K::AndAnd => Terminator::BranchBool {
                value: left,
                yes: rhs,
                no: join,
            },
            K::OrOr => Terminator::BranchBool {
                value: left,
                yes: join,
                no: rhs,
            },
            _ => Terminator::BranchNull {
                value: left,
                null: rhs,
                value_block: join,
            },
        };
        self.terminate(term, n)?;
        if out != left {
            self.release(left);
        }
        self.start(rhs)?;
        if !self.value_into(right, depth, out)? {
            self.start(join)?;
            return Ok(Some(out));
        }
        self.terminate(
            if operator == K::QuestionQuestion || self.is_proven_bool(right) {
                Terminator::Jump(join)
            } else {
                Terminator::BranchBool {
                    value: out,
                    yes: join,
                    no: join,
                }
            },
            n,
        )?;
        self.start(join)?;
        Ok(Some(out))
    }
    fn condition(
        &mut self,
        n: h::NodeId,
        (pattern, condition): (Option<h::NodeId>, h::NodeId),
        yes: h::NodeId,
        no: Option<h::NodeId>,
        depth: usize,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        if pattern.is_none()
            && let Some(selected) = self.l.constant_condition(condition)?
        {
            return match if selected { Some(yes) } else { no } {
                Some(branch) => self.expr_use(branch, depth, demand),
                None if demand != Demand::Discard => {
                    self.constant_to(bc::Const::Null, n, demand).map(Some)
                }
                None => Ok(None),
            };
        }
        let yes_block = self.block()?;
        let no_block = self.block()?;
        let join = self.block()?;
        if let Some(pattern) = pattern {
            let Some(value) = self.value(condition, depth)? else {
                return Ok(None);
            };
            self.bind_match_pattern(pattern, pattern, value, no_block, depth, false)?;
            self.release(value);
            self.terminate(Terminator::Jump(yes_block), n)?;
        } else if !self.branch_to(condition, n, yes_block, no_block, depth)? {
            return Ok(None);
        }
        let out = if demand == Demand::Discard {
            None
        } else {
            Some(self.destination(demand)?)
        };
        let mut falls = false;
        for (block, branch) in [(yes_block, Some(yes)), (no_block, no)] {
            self.start(block)?;
            if let Some(branch) = branch {
                self.expr_use(branch, depth, out.map_or(Demand::Discard, Demand::Into))?;
            } else if let Some(out) = out {
                self.constant_to(bc::Const::Null, n, Demand::Into(out))?;
            }
            if self.current.is_some() {
                self.terminate(Terminator::Jump(join), n)?;
                falls = true;
            }
        }
        if falls {
            self.start(join)?;
            Ok(out)
        } else {
            if let (Demand::Value, Some(out)) = (demand, out) {
                self.release(out);
            }
            Ok(None)
        }
    }
    fn loop_node(
        &mut self,
        n: h::NodeId,
        pattern: Option<h::NodeId>,
        mut condition: Option<h::NodeId>,
        body: h::NodeId,
        depth: usize,
    ) -> Result<(), Box<Error>> {
        if pattern.is_none()
            && !self.preserve_expressions
            && let Some(cond) = condition
            && let Some(constant) = self.l.constant_condition(cond)?
        {
            if !constant {
                return Ok(());
            }
            condition = None;
        }
        let head = self.block()?;
        let body_block = self.block()?;
        let end = self.block()?;
        self.terminate(Terminator::Jump(head), n)?;
        let first = self.ir.layout.len();
        self.start(head)?;
        self.l.b.push(
            &mut self.loops,
            LoopTarget {
                node: n,
                next: head,
                end,
                protected_depth: self.protected_depth,
                next_protected_depth: self.protected_depth,
                has_break: false,
            },
        )?;
        if let Some(condition) = condition {
            if let Some(pattern) = pattern {
                let Some(value) = self.value(condition, depth)? else {
                    let target = self.loops.pop().expect("installed loop target");
                    if target.has_break {
                        self.start(end)?;
                    }
                    return Ok(());
                };
                self.bind_match_pattern(pattern, pattern, value, end, depth, false)?;
                self.release(value);
                self.terminate(Terminator::Jump(body_block), n)?;
            } else if !self.branch_to(condition, n, body_block, end, depth)? {
                let target = self.loops.pop().expect("installed loop target");
                if target.has_break {
                    self.start(end)?;
                }
                return Ok(());
            }
        } else {
            self.terminate(Terminator::Jump(body_block), n)?;
        }
        // A single-block test can be the loop latch. Initial entry still
        // jumps to the test, while the body falls straight into it.
        let tail = self.ir.layout.len() == first + 1 && condition.is_some() && pattern.is_none();
        if tail {
            self.ir.layout.pop();
        }
        self.start(body_block)?;
        self.discard(body, depth)?;
        if self.current.is_some() {
            if let Some(pattern) = pattern {
                self.close_scope(pattern, n)?;
            }
            self.terminate(Terminator::Jump(head), n)?;
        }
        if tail {
            self.l.b.push(&mut self.ir.layout, head)?;
        }
        let target = self.loops.pop().expect("installed loop target");
        if condition.is_some() || target.has_break {
            self.start(end)?;
        }
        Ok(())
    }
    fn try_node(
        &mut self,
        n: h::NodeId,
        body: h::NodeId,
        catch: Option<h::NodeId>,
        finally: Option<h::NodeId>,
        depth: usize,
    ) -> Result<(), Box<Error>> {
        let region = bc::RegionId(self.ir.regions.len() as u32);
        self.l.b.push(
            &mut self.ir.regions,
            Region {
                protected: 0..0,
                catch: None,
                finally: None,
            },
        )?;
        let body_block = self.block()?;
        let after = self.block()?;
        self.terminate(Terminator::Jump(body_block), n)?;
        let begin = self.ir.layout.len() as u32;
        self.start(body_block)?;
        self.protected_depth += 1;
        let mut falls = false;
        self.discard(body, depth)?;
        if self.current.is_some() {
            self.terminate(Terminator::Leave(after), n)?;
            falls = true;
        }
        self.protected_depth -= 1;
        self.ir.regions[region.index()].protected = begin..self.ir.layout.len() as u32;
        if let Some(catch) = catch {
            let Form::Catch { body: handler, .. } = self.l.m.hir().node(catch).form else {
                return Err(self.l.b.error(ErrorKind::InvalidIr, "catch form"));
            };
            let sym = self.l.m.facts()[catch.0 as usize].symbol.ok_or_else(|| {
                self.l
                    .b
                    .error(ErrorKind::InvalidIr, "catch binding identity")
            })?;
            let exception = self.temp()?;
            let block = self.block()?;
            let begin = self.ir.layout.len() as u32;
            self.start(block)?;
            self.close_scope(body, catch)?;
            if let Some(binding) = self.local(sym)? {
                match self.def.bindings[binding.index()].storage {
                    bc::BindingStorage::Cell(_) => {
                        self.op(bc::Opcode::CellNew, binding.0, 0, 0, catch)?;
                    }
                    bc::BindingStorage::Value(reg)
                        if !self.loops.is_empty() || self.reused_regs[reg.index()] =>
                    {
                        self.op(bc::Opcode::LoadUninit, reg.operand(), 0, 0, catch)?;
                    }
                    _ => {}
                }
            }
            self.write(sym, exception, true, catch)?;
            self.release(exception);
            self.protected_depth += 1;
            self.discard(handler, depth)?;
            if self.current.is_some() {
                self.close_scope(catch, catch)?;
                self.terminate(Terminator::Leave(after), catch)?;
                falls = true;
            }
            self.protected_depth -= 1;
            self.ir.regions[region.index()].catch =
                Some((begin..self.ir.layout.len() as u32, exception));
        }
        if let Some(finally) = finally {
            let Form::Single { child } = self.l.m.hir().node(finally).form else {
                return Err(self.l.b.error(ErrorKind::InvalidIr, "finally form"));
            };
            let block = self.block()?;
            let begin = self.ir.layout.len() as u32;
            self.start(block)?;
            self.discard(child, depth)?;
            if self.current.is_none() {
                let end = self.block()?;
                self.start(end)?;
            }
            self.terminate(Terminator::EndFinally(region), finally)?;
            self.ir.regions[region.index()].finally = Some(begin..self.ir.layout.len() as u32);
        }
        if falls {
            self.start(after)?;
        }
        Ok(())
    }
    pub(super) fn number(&mut self, text: &str, negative: bool) -> Result<bc::Const, Box<Error>> {
        self.l.number(text, negative)
    }
    fn string_value(
        &mut self,
        n: h::NodeId,
        depth: usize,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        use crate::strings::{StringLiteral, StringPart};
        let literal = StringLiteral::new(self.l.m.hir(), n).expect("analyzed string");
        let interpolated = self.l.m.hir().children(n).next().is_some();
        if !interpolated {
            let value = self.l.literal_constant(n)?.expect("static string");
            return Ok(Some(self.constant_to(value, n, demand)?));
        }
        let out = self.destination(demand)?;
        self.op(bc::Opcode::TextNew, out.operand(), 0, 0, n)?;
        for part in literal.parts() {
            let value = match part {
                StringPart::Text(text) => {
                    let text = self.string_piece(text)?;
                    Some(self.constant(bc::Const::Utf8(text.into()), n)?)
                }
                StringPart::Expression { node, .. } => self.value(node, depth)?,
            };
            let Some(value) = value else {
                if !matches!(demand, Demand::Into(_)) {
                    self.release(out);
                }
                return Ok(None);
            };
            self.op(bc::Opcode::TextPush, out.operand(), value.operand(), 0, n)?;
            self.release(value);
        }
        self.op(bc::Opcode::TextFinish, out.operand(), out.operand(), 0, n)?;
        Ok(Some(out))
    }
    fn string_piece(&mut self, text: crate::strings::StringText<'_>) -> Result<String, Box<Error>> {
        self.l.string_piece(text)
    }
}

fn int_imm_opcode(opcode: bc::Opcode) -> Option<bc::Opcode> {
    match opcode {
        bc::Opcode::Add => Some(bc::Opcode::AddIntImm),
        bc::Opcode::Lt => Some(bc::Opcode::LtIntImm),
        bc::Opcode::Mul => Some(bc::Opcode::MulIntImm),
        bc::Opcode::Rem => Some(bc::Opcode::RemIntImm),
        bc::Opcode::Sub => Some(bc::Opcode::SubIntImm),
        _ => None,
    }
}
