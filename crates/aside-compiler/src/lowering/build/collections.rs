//! Spreads capture at source position. Dynamic dictionary keys are checked
//! only after all expressions have been evaluated.
use super::*;

impl FunctionBuilder<'_, '_> {
    fn literal(&mut self, mut n: h::NodeId, key_depth: Option<usize>) -> Result<bool, Box<Error>> {
        let hir = self.l.m.hir();
        while let Form::Single { child } = hir.node(n).form
            && hir.node(n).kind == H::Group
        {
            self.l.b.work(1)?;
            n = child;
        }
        if let Some(depth) = key_depth
            && hir.node(n).kind == H::Tuple
        {
            let depth = self.expression_depth(n, depth)?;
            for child in hir.children(n) {
                if !self.literal(child, Some(depth))? {
                    return Ok(false);
                }
            }
            return Ok(true);
        }
        Ok(match hir.node(n).form {
            Form::Literal { token } => {
                matches!(token.kind, K::Number | K::Null | K::False | K::True)
            }
            Form::Unary { operator, value } => {
                matches!(operator.kind, K::Plus | K::Minus)
                    && matches!(hir.node(value).form, Form::Literal { token } if token.kind == K::Number)
            }
            _ => hir.node(n).kind == H::String && hir.children(n).next().is_none(),
        })
    }

    fn literal_template(
        &mut self,
        n: h::NodeId,
        dict: bool,
        item: Option<bc::TypeId>,
    ) -> Result<Option<bc::DescriptorId>, Box<Error>> {
        let hir = self.l.m.hir();
        let mut count = 0;
        for field in hir.children(n) {
            let value = if dict {
                let Form::Field { key, value } = hir.node(field).form else {
                    return Ok(None);
                };
                if let h::FieldKey::Expression(key) = key {
                    let ty = self.l.m.facts()[key.0 as usize].ty;
                    if !self.literal(key, None)?
                        || !matches!(
                            self.l.m.types()[ty.0 as usize],
                            h::Type::Int | h::Type::String | h::Type::StringLiteral(_)
                        )
                    {
                        return Ok(None);
                    }
                }
                value
            } else {
                field
            };
            if !self.literal(value, None)? {
                return Ok(None);
            }
            count += 1;
        }
        if count == 0 {
            return Ok(None);
        }
        let mut keys = Vec::new();
        let mut values = Vec::new();
        if dict {
            self.l.b.reserve(&mut keys, count)?;
        }
        self.l.b.reserve(&mut values, count)?;
        for field in hir.children(n) {
            let value = if let Form::Field { key, value } = hir.node(field).form {
                let key = match key {
                    h::FieldKey::Name(t) => {
                        bc::Const::Utf8(self.l.b.string(hir.name(t.name.unwrap()))?.into())
                    }
                    h::FieldKey::Expression(k) => self.l.literal_constant(k)?.unwrap(),
                };
                keys.push(self.constant_id(key)?);
                value
            } else {
                field
            };
            let value = self.l.literal_constant(value)?.unwrap();
            values.push(self.constant_id(value)?);
        }
        self.descriptor(bc::Descriptor::Literal { keys, values, item })
            .map(Some)
    }

    pub(super) fn sequence(
        &mut self,
        n: h::NodeId,
        depth: usize,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        self.l.b.work(self.l.m.hir().elements(n).len() as u64)?;
        if self.l.m.hir().node(n).kind != H::Tuple {
            return self.build_array(n, depth, demand);
        }
        let count = self.l.m.hir().children(n).count();
        self.l.b.work(count as u64)?;
        self.l.b.span = self.span(n);
        let window = self.registers.get(
            u32::try_from(count).map_err(|_| {
                self.l
                    .b
                    .error(ErrorKind::Limit, "collection length overflow")
            })?,
            &mut self.l.b,
        )?;
        self.l.b.work(count as u64)?;
        for (offset, child) in self.l.m.hir().children(n).enumerate() {
            if !self.value_into(child, depth, bc::Reg(window.start.0 + offset as u8))? {
                self.registers.release(window);
                return Ok(None);
            }
        }
        self.l.b.span = self.span(n);
        let out = self.destination(demand)?;
        let descriptor = self.descriptor(bc::Descriptor::Sequence(window, None))?;
        self.op(bc::Opcode::MakeTuple, out.operand(), descriptor.0, 0, n)?;
        self.registers.release(window);
        Ok(Some(out))
    }

    pub(super) fn dict(
        &mut self,
        n: h::NodeId,
        depth: usize,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        self.l.b.work(self.l.m.hir().elements(n).len() as u64)?;
        if let Some(id) = self.literal_template(n, true, None)? {
            let dest = self.destination(demand)?;
            self.op(bc::Opcode::MakeConstTable, dest.operand(), id.0, 0, n)?;
            return Ok(Some(dest));
        }
        let count = self.l.m.hir().children(n).count();
        self.l.b.work(count as u64)?;
        let hir = self.l.m.hir();
        let mut spread = false;
        let mut stream = count > 16;
        for field in hir.children(n) {
            match hir.node(field).form {
                Form::Spread { .. } => spread = true,
                Form::Field {
                    key: h::FieldKey::Expression(k),
                    ..
                } if stream => {
                    stream = self.literal(k, Some(depth))?;
                }
                _ => {}
            }
        }
        self.l.b.span = self.span(n);
        // A fresh temporary keeps the destination readable by later expressions.
        let builder = if stream {
            let out = self.temp()?;
            let empty = self.descriptor(bc::Descriptor::Dict(Vec::new()))?;
            self.op(bc::Opcode::MakeDict, out.operand(), empty.0, 0, n)?;
            Some(out)
        } else {
            None
        };
        let len = (if stream { 1 } else { count })
            .checked_mul(2)
            .and_then(|n| u32::try_from(n).ok())
            .ok_or_else(|| {
                self.l
                    .b
                    .error(ErrorKind::Limit, "dict window length overflow")
            })?;
        let window = self.registers.get(len, &mut self.l.b)?;
        let mut pairs = Vec::new();
        let mut sources = Vec::new();
        if !stream {
            if spread {
                self.l.b.reserve(&mut sources, count)?;
            } else {
                self.l.b.reserve(&mut pairs, count)?;
            }
        }
        self.l.b.work(count as u64)?;
        for (offset, field) in self.l.m.hir().children(n).enumerate() {
            let key_slot = if stream {
                window.start
            } else {
                bc::Reg(window.start.0 + offset as u8 * 2)
            };
            let value_slot = bc::Reg(key_slot.0 + 1);
            if let Form::Spread { value } = self.l.m.hir().node(field).form {
                if !self.value_into(value, depth, value_slot)? {
                    self.l.b.release(sources);
                    self.registers.release(window);
                    if let Some(out) = builder {
                        self.release(out);
                    }
                    return Ok(None);
                }
                if !stream {
                    let empty = self.descriptor(bc::Descriptor::Dict(Vec::new()))?;
                    self.op(bc::Opcode::MakeDict, key_slot.operand(), empty.0, 0, field)?;
                    self.l
                        .b
                        .push(&mut sources, bc::DictSource::Spread(key_slot))?;
                }
                self.op(
                    bc::Opcode::DictSpread,
                    builder.unwrap_or(key_slot).operand(),
                    value_slot.operand(),
                    0,
                    field,
                )?;
                continue;
            }
            let Form::Field { key, value } = self.l.m.hir().node(field).form else {
                unreachable!("dict entry");
            };
            self.l.b.span = self.span(field);
            let key = match key {
                h::FieldKey::Name(token) => {
                    let text = self
                        .l
                        .b
                        .string(self.l.m.hir().name(token.name.expect("field name")))?;
                    self.constant_to(bc::Const::Utf8(text.into()), field, Demand::Into(key_slot))?;
                    true
                }
                h::FieldKey::Expression(key) => self.value_into(key, depth, key_slot)?,
            };
            if !key || !self.value_into(value, depth, value_slot)? {
                self.l.b.release(sources);
                self.l.b.release(pairs);
                self.registers.release(window);
                if let Some(out) = builder {
                    self.release(out);
                }
                return Ok(None);
            };
            if let Some(out) = builder {
                self.op(
                    bc::Opcode::IndexSet,
                    out.operand(),
                    key_slot.operand(),
                    value_slot.operand(),
                    field,
                )?;
            } else if spread {
                self.l
                    .b
                    .push(&mut sources, bc::DictSource::Pair([key_slot, value_slot]))?;
            } else {
                self.l.b.push(&mut pairs, [key_slot, value_slot])?;
            }
        }
        if let Some(out) = builder {
            self.registers.release(window);
            return Ok(Some(out));
        }
        self.l.b.span = self.span(n);
        let descriptor = if spread {
            self.descriptor(bc::Descriptor::DictSources(sources))?
        } else {
            self.descriptor(bc::Descriptor::Dict(pairs))?
        };
        let out = self.destination(demand)?;
        self.op(bc::Opcode::MakeDict, out.operand(), descriptor.0, 0, n)?;
        self.registers.release(window);
        Ok(Some(out))
    }

    fn build_array(
        &mut self,
        n: h::NodeId,
        depth: usize,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        let out = self.destination(demand)?;
        let ty = self.l.m.facts()[n.0 as usize].ty;
        let item = match self.l.m.types()[ty.0 as usize] {
            h::Type::TypedArray(item) => Some(self.l.ty(item, 0)?),
            _ => None,
        };
        if let Some(id) = self.literal_template(n, false, item)? {
            self.op(bc::Opcode::MakeConstArray, out.operand(), id.0, 0, n)?;
            return Ok(Some(out));
        }
        let empty = bc::RegWindow {
            start: bc::Reg(0),
            len: 0,
        };
        let descriptor = self.descriptor(bc::Descriptor::Sequence(empty, item))?;
        self.op(bc::Opcode::MakeArray, out.operand(), descriptor.0, 0, n)?;
        for child in self.l.m.hir().children(n) {
            let (input, opcode) = match self.l.m.hir().node(child).form {
                Form::Spread { value } => (value, bc::Opcode::ArraySpread),
                _ => (child, bc::Opcode::ArrayPush),
            };
            let Some(value) = self.value(input, depth)? else {
                if !matches!(demand, Demand::Into(_)) {
                    self.release(out);
                }
                return Ok(None);
            };
            self.op(opcode, out.operand(), value.operand(), 0, child)?;
            self.release(value);
        }
        Ok(Some(out))
    }
}
