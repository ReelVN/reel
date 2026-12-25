//! Ordered collection construction. Spreads capture before later expressions;
//! dictionary key validation waits until every expression has been evaluated.
use super::*;

impl FunctionBuilder<'_, '_> {
    fn literal_template(
        &mut self,
        n: h::NodeId,
        table: bool,
        item: Option<bc::TypeId>,
    ) -> Result<Option<bc::DescriptorId>, Box<Error>> {
        let hir = self.l.m.hir();
        let mut entries = Vec::new();
        for (index, entry) in hir.children(n).enumerate() {
            let (key, value) = if table {
                let Form::Field {
                    key: h::FieldKey::Name(token),
                    value,
                } = hir.node(entry).form
                else {
                    self.l.b.release(entries);
                    return Ok(None);
                };
                (self.l.name(hir.name(token.name.unwrap()))?, value)
            } else {
                (bc::SymbolId(0), entry)
            };
            let mut scalar = value;
            while let Form::Single { child } = hir.node(scalar).form
                && hir.node(scalar).kind == H::Group
            {
                self.l.b.work(1)?;
                scalar = child;
            }
            let literal = match hir.node(scalar).form {
                Form::Literal { token } => {
                    matches!(token.kind, K::Number | K::Null | K::False | K::True)
                }
                Form::Unary { operator, value } => {
                    matches!(operator.kind, K::Plus | K::Minus)
                        && matches!(hir.node(value).form, Form::Literal {token} if token.kind == K::Number)
                }
                _ => hir.node(scalar).kind == H::String && hir.children(scalar).next().is_none(),
            };
            if !literal {
                self.l.b.release(entries);
                return Ok(None);
            }
            self.l.b.push(&mut entries, (key, index, scalar))?;
        }
        if entries.is_empty() {
            return Ok(None);
        }
        let mut keys = Vec::new();
        if table {
            // Keep the first insertion position and last value for repeated keys.
            self.l
                .b
                .work(2 * entries.len() as u64 * (1 + entries.len().ilog2() as u64))?;
            entries.sort_unstable_by_key(|&(key, position, _)| (key, position));
            entries.dedup_by(|next, first| {
                if first.0 != next.0 {
                    return false;
                }
                first.2 = next.2;
                true
            });
            entries.sort_unstable_by_key(|entry| entry.1);
            self.l.b.reserve(&mut keys, entries.len())?;
            keys.extend(entries.iter().map(|entry| entry.0));
        }
        let mut values = Vec::new();
        self.l.b.reserve(&mut values, entries.len())?;
        for &(_, _, node) in &entries {
            let value = self.l.literal_constant(node)?.expect("scalar literal");
            values.push(self.constant_id(value)?);
        }
        self.l.b.release(entries);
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
                self.release_window(window, n)?;
                return Ok(None);
            }
        }
        self.l.b.span = self.span(n);
        let out = self.destination(demand)?;
        let descriptor = self.descriptor(bc::Descriptor::Sequence(window, None))?;
        self.op(bc::Opcode::MakeTuple, out.operand(), descriptor.0, 0, n)?;
        self.release_window(window, n)?;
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
        let spread = self
            .l
            .m
            .hir()
            .children(n)
            .any(|field| self.l.m.hir().node(field).kind == H::Spread);
        self.l.b.span = self.span(n);
        let len = count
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
        if spread {
            self.l.b.reserve(&mut sources, count)?;
        } else {
            self.l.b.reserve(&mut pairs, count)?;
        }
        self.l.b.work(count as u64)?;
        for (offset, field) in self.l.m.hir().children(n).enumerate() {
            let key_slot = bc::Reg(window.start.0 + offset as u8 * 2);
            let value_slot = bc::Reg(key_slot.0 + 1);
            if let Form::Spread { value } = self.l.m.hir().node(field).form {
                let Some(source) = self.value(value, depth)? else {
                    self.l.b.release(sources);
                    self.l.b.release(pairs);
                    self.release_window(window, n)?;
                    return Ok(None);
                };
                let empty = self.descriptor(bc::Descriptor::Dict(Vec::new()))?;
                self.op(bc::Opcode::MakeDict, key_slot.operand(), empty.0, 0, field)?;
                self.op(
                    bc::Opcode::DictSpread,
                    key_slot.operand(),
                    source.operand(),
                    0,
                    field,
                )?;
                self.release(source)?;
                self.l
                    .b
                    .push(&mut sources, bc::DictSource::Spread(key_slot))?;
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
                    self.constant_to(bc::Const::Utf8(text), field, Demand::Into(key_slot))?;
                    true
                }
                h::FieldKey::Expression(key) => self.value_into(key, depth, key_slot)?,
            };
            if !key || !self.value_into(value, depth, value_slot)? {
                self.l.b.release(sources);
                self.l.b.release(pairs);
                self.release_window(window, n)?;
                return Ok(None);
            };
            if spread {
                self.l
                    .b
                    .push(&mut sources, bc::DictSource::Pair([key_slot, value_slot]))?;
            } else {
                self.l.b.push(&mut pairs, [key_slot, value_slot])?;
            }
        }
        // No key validation/IndexSet is emitted here. Construction (including
        // hash errors) starts only after every key and value has been evaluated.
        self.l.b.span = self.span(n);
        let descriptor = if spread {
            self.descriptor(bc::Descriptor::DictSources(sources))?
        } else {
            self.descriptor(bc::Descriptor::Dict(pairs))?
        };
        let out = self.destination(demand)?;
        self.op(bc::Opcode::MakeDict, out.operand(), descriptor.0, 0, n)?;
        self.release_window(window, n)?;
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
                    self.release(out)?;
                }
                return Ok(None);
            };
            self.op(opcode, out.operand(), value.operand(), 0, child)?;
            self.release(value)?;
        }
        Ok(Some(out))
    }
}
