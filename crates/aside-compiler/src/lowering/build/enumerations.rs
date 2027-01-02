//! Known enum constructors use ordinary record and tuple storage.
use super::*;
use crate::semantic::CompileConstant;

impl FunctionBuilder<'_, '_> {
    pub(super) fn enum_value(
        &mut self,
        node: h::NodeId,
        callee: h::NodeId,
        arguments: Option<h::NodeId>,
        depth: usize,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        let binding = linking::external(self.l.m, ExternalTarget::Node(callee), &mut self.l.b)?
            .expect("known enum case");
        let Some(CompileConstant::Utf8(tag)) = binding.descriptor.constant.as_deref() else {
            unreachable!("enum tag");
        };
        let signature = binding
            .descriptor
            .signature
            .as_ref()
            .expect("enum payload signature");
        let ty = self.l.m.facts()[node.0 as usize].ty;
        let h::Type::Enum(_, cases) = &self.l.m.types()[ty.0 as usize] else {
            unreachable!("enum constructor type");
        };
        let record = cases.iter().find_map(|case| {
            if let h::Type::Tuple(parts) = &self.l.m.types()[case.0 as usize]
                && matches!(&self.l.m.types()[parts[0].0 as usize], h::Type::StringLiteral(text) if text == tag)
                && let h::Type::Record(fields) = &self.l.m.types()[parts[1].0 as usize]
            {
                return Some(fields);
            }
            None
        }).expect("enum payload contract");

        let mut fields = Vec::new();
        self.l.b.reserve(&mut fields, record.len())?;
        fields.extend(
            record
                .iter()
                .map(|&(name, ty)| (self.l.m.hir().name(name), ty, false)),
        );
        fields.sort_unstable_by_key(|&(name, _, _)| name);
        let width = u32::try_from(fields.len())
            .ok()
            .and_then(|value| value.checked_mul(2))
            .ok_or_else(|| {
                self.l
                    .b
                    .error(ErrorKind::Limit, "enum payload window length overflow")
            })?;
        let window = self.registers.get(width, &mut self.l.b)?;
        let mut positional = 0;
        for argument in arguments
            .into_iter()
            .flat_map(|arguments| self.l.m.hir().children(arguments))
        {
            let Form::Argument { name, value } = self.l.m.hir().node(argument).form else {
                unreachable!("enum payload argument");
            };
            let name = if let Some(name) = name {
                self.l.m.hir().text(name.span)
            } else {
                let name = &signature.parameters[positional].name;
                positional += 1;
                name
            };
            let index = fields
                .binary_search_by_key(&name, |&(name, _, _)| name)
                .expect("validated enum argument name");
            if self.type_satisfies(self.l.m.facts()[value.0 as usize].ty, fields[index].1) {
                fields[index].2 = true;
            }
            let slot = bc::Reg(window.start.0 + index as u8 * 2 + 1);
            if !self.value_into(value, depth, slot)? {
                self.registers.release(window);
                self.l.b.release(fields);
                return Ok(None);
            }
        }
        let mut pairs = Vec::new();
        self.l.b.reserve(&mut pairs, fields.len())?;
        for (index, &(name, ty, checked)) in fields.iter().enumerate() {
            let key = bc::Reg(window.start.0 + index as u8 * 2);
            let value = bc::Reg(key.0 + 1);
            if !checked && self.l.m.types()[ty.0 as usize] != h::Type::Any {
                let ty = self.l.ty(ty, 0)?;
                self.op(bc::Opcode::CheckType, value.operand(), ty.0, 0, node)?;
            }
            let name = self.l.b.string(name)?;
            let name = self.constant_id(bc::Const::Utf8(name.into()))?;
            self.op(bc::Opcode::LoadConst, key.operand(), name.0, 0, node)?;
            self.l.b.push(&mut pairs, [key, value])?;
        }
        self.l.b.release(fields);
        let tuple = self.registers.get(2, &mut self.l.b)?;
        let payload = self.descriptor(bc::Descriptor::Dict(pairs))?;
        self.op(
            bc::Opcode::MakeDict,
            tuple.start.operand() + 1,
            payload.0,
            0,
            node,
        )?;
        self.registers.release(window);
        let tag = self.l.b.string(tag)?;
        let tag = self.constant_id(bc::Const::Utf8(tag.into()))?;
        self.op(bc::Opcode::LoadConst, tuple.start.operand(), tag.0, 0, node)?;
        let descriptor = self.descriptor(bc::Descriptor::Sequence(tuple, None))?;
        let output = self.temp()?;
        self.op(
            bc::Opcode::MakeTuple,
            output.operand(),
            descriptor.0,
            0,
            node,
        )?;
        self.registers.release(tuple);
        Ok(Some(output))
    }
}
