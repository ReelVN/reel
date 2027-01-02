//! Statically known, straight-line calls can use the caller's registers.
//! The expression still goes through normal lowering, including source spans.
use super::*;

pub(super) type Local = (h::SymbolId, bc::BindingId, LocalType);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LocalType {
    Unknown,
    Int,
    Instance { class: h::NodeId, private: bool },
}

// Limit expansion per call site. Count source nodes, including repeated reads.
const LEAF_NODES: usize = 12;

impl FunctionBuilder<'_, '_> {
    pub(super) fn is_proven_bool(&self, node: h::NodeId) -> bool {
        self.type_satisfies_builtin(
            self.l.m.facts()[node.0 as usize].ty,
            bc::BuiltinType::Bool,
        )
    }

    pub(super) fn type_satisfies(&self, actual: h::TypeId, expected: h::TypeId) -> bool {
        type_satisfies_inner(self.l.m.types(), actual, expected, 0)
    }

    pub(super) fn type_satisfies_builtin(
        &self,
        actual: h::TypeId,
        expected: bc::BuiltinType,
    ) -> bool {
        type_satisfies_builtin_inner(self.l.m.types(), actual, expected, 0)
    }

    pub(super) fn note_local(
        &mut self,
        pattern: h::NodeId,
        ty: LocalType,
    ) -> Result<(), Box<Error>> {
        if self.l.m.hir().node(pattern).kind == H::NamePattern
            && let Some(symbol) = self.l.m.facts()[pattern.0 as usize].symbol
            && !self.l.m.symbols()[symbol.0 as usize].mutable
            && let Some(i) = self.local_index(symbol)?
        {
            self.locals[i].2 = ty;
        }
        Ok(())
    }

    // A nominal annotation permits subclasses. Only an actual construction
    // from an immutable class declaration proves the receiver's exact class.
    pub(super) fn note_constructor(
        &mut self,
        pattern: h::NodeId,
        init: h::NodeId,
    ) -> Result<(), Box<Error>> {
        let m = self.l.m;
        if let Form::Call {
            callee,
            chain: false,
            optional: false,
            ..
        } = m.hir().node(init).form
            && m.hir().node(callee).kind == H::Name
            && let Some(id) = m.facts()[callee.0 as usize].symbol
            && let symbol = &m.symbols()[id.0 as usize]
            && symbol.kind == h::SymbolKind::Class
            && !symbol.mutable
            && symbol.origin == h::BindingOrigin::ModuleGlobal
            && let h::Type::Class(class) = m.types()[symbol.ty.0 as usize]
        {
            let private = self.private_instance(pattern, class)?;
            self.note_local(pattern, LocalType::Instance { class, private })?;
        }
        Ok(())
    }

    // Only a receiver that stays local throughout construction and use can
    // substitute immutable literal fields. A base class can expose self too.
    fn private_instance(
        &mut self,
        pattern: h::NodeId,
        class: h::NodeId,
    ) -> Result<bool, Box<Error>> {
        let m = self.l.m;
        let hir = m.hir();
        let Some(id) = m.facts()[pattern.0 as usize].symbol else {
            return Ok(false);
        };
        if !self.l.member_only[id.0 as usize]
            || !matches!(hir.node(class).form, Form::Class { base: None, .. })
        {
            return Ok(false);
        }
        self.l.b.work(hir.elements(class).len() as u64)?;
        for member in hir.children(class) {
            let member = match hir.node(member).form {
                Form::Modified { declaration, .. } => declaration,
                _ => member,
            };
            if let Some(id) = m.facts()[member.0 as usize].function {
                let f = &m.functions()[id.0 as usize];
                if (f.receiver == h::Receiver::ExplicitSelf
                    || f.role == h::FunctionRole::FieldInitializer)
                    && let Some(param) = f.parameters.first()
                    && !self.l.member_only[param.symbol.0 as usize]
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    pub(super) fn literal_field(
        &mut self,
        node: h::NodeId,
    ) -> Result<Option<bc::Const>, Box<Error>> {
        let m = self.l.m;
        let hir = m.hir();
        let Form::Member { object, key, .. } = hir.node(node).form else {
            return Ok(None);
        };
        if hir.node(object).kind != H::Name {
            return Ok(None);
        }
        let Some(symbol) = m.facts()[object.0 as usize].symbol else {
            return Ok(None);
        };
        let Some(i) = self.local_index(symbol)? else {
            return Ok(None);
        };
        let LocalType::Instance {
            class,
            private: true,
        } = self.locals[i].2
        else {
            return Ok(None);
        };
        self.l.b.work(hir.elements(class).len() as u64)?;
        for member in hir.children(class) {
            if let Form::Binding {
                pattern,
                mutable: false,
                initializer: Some(init),
                ..
            } = hir.node(member).form
                && let Form::Name { name } = hir.node(pattern).form
                && key.name == name.name
                && let Form::Literal { token } = hir.node(init).form
            {
                return Ok(match token.kind {
                    K::Number => match self.number(hir.text(token.span), false)? {
                        bc::Const::Int(n) if i16::try_from(n).is_ok() => Some(bc::Const::Int(n)),
                        bc::Const::FloatBits(bits) => Some(bc::Const::FloatBits(bits)),
                        _ => None,
                    },
                    K::Null => Some(bc::Const::Null),
                    K::True | K::False => Some(bc::Const::Bool(token.kind == K::True)),
                    _ => None,
                });
            }
        }
        Ok(None)
    }

    fn leaf_body(
        &self,
        f: &h::Function,
        receiver: Option<h::NodeId>,
        arguments: h::NodeId,
        aliases: &mut [Local],
    ) -> Option<(h::NodeId, bool)> {
        let m = self.l.m;
        let hir = m.hir();
        if f.kind != h::FunctionKind::Plain
            || !f.captures.is_empty()
            || f.known_wait
            || f.declared_context.no_wait
            || f.parameters.iter().any(|p| p.rest || p.default.is_some())
            || receiver.is_some() != (f.receiver == h::Receiver::ExplicitSelf)
        {
            return None;
        }
        let Form::Arguments(h::ArgumentLayout::Direct {
            count,
            named_tail: None,
        }) = hir.node(arguments).form
        else {
            return None;
        };
        if count as usize + usize::from(receiver.is_some()) != f.parameters.len() {
            return None;
        }
        let Form::Block { tail: Some(tail) } = hir.node(f.body).form else {
            return None;
        };
        if hir.children(f.body).nth(1).is_some() {
            return None;
        }
        let Form::Statement {
            expression,
            terminated: false,
        } = hir.node(tail).form
        else {
            return None;
        };

        // Borrow plain slots only. Effects and implicit arguments keep their call.
        let mut inputs = receiver
            .into_iter()
            .map(Some)
            .chain(hir.children(arguments).map(|n| match hir.node(n).form {
                Form::Argument { name: None, value } => Some(value),
                _ => None,
            }));
        for (i, param) in f.parameters.iter().enumerate() {
            let input = inputs.next()??;
            if hir.node(input).kind != H::Name {
                return None;
            }
            let symbol = m.facts()[input.0 as usize].symbol?;
            let slot = self.find_local(symbol)?;
            let (_, binding, mut ty) = self.locals[slot];
            let def = &self.def.bindings[binding.index()];
            if !matches!(def.storage, bc::BindingStorage::Value(_)) {
                return None;
            }
            if self.l.package.types[def.ty.index()] == bc::TypeDef::Builtin(bc::BuiltinType::Int) {
                ty = LocalType::Int;
            }
            if i == 0
                && receiver.is_some()
                && !matches!(ty, LocalType::Instance {class, ..} if Some(class) == f.lexical_class)
            {
                return None;
            }
            if let Some(ann) = param.annotation {
                match &m.types()[ann.0 as usize] {
                    h::Type::Any => {}
                    h::Type::Int if ty == LocalType::Int => {}
                    _ => return None,
                }
            }
            aliases[i] = (param.symbol, binding, ty);
        }
        let mut remaining = LEAF_NODES;
        let integer = scalar_expression(m, expression, aliases, &mut remaining)?;
        (self.registers.high + (LEAF_NODES - remaining) as u32 <= self.l.b.limits.max_registers)
            .then_some((expression, integer))
    }

    pub(super) fn inline_leaf(
        &mut self,
        call: h::NodeId,
        callee: h::NodeId,
        arguments: h::NodeId,
        direct: Option<h::FunctionId>,
        demand: Demand,
    ) -> Result<Option<bc::Reg>, Box<Error>> {
        let m = self.l.m;
        let (id, receiver) = if let Some(id) = direct {
            (id, None)
        } else if let Form::Member {
            object,
            optional: false,
            chain: false,
            ..
        } = m.hir().node(callee).form
            && let h::Type::BoundMethod(id) = m.types()[m.facts()[callee.0 as usize].ty.0 as usize]
        {
            (id, Some(object))
        } else {
            return Ok(None);
        };
        let f = &m.functions()[id.0 as usize];
        let mut aliases = [(h::SymbolId(0), bc::BindingId(0), LocalType::Unknown); LEAF_NODES];
        let Some(aliases) = aliases.get_mut(..f.parameters.len()) else {
            return Ok(None);
        };
        self.l
            .b
            .work((2 * LEAF_NODES + aliases.len() * usize::BITS as usize) as u64)?;
        let Some((expression, integer)) = self.leaf_body(f, receiver, arguments, aliases) else {
            return Ok(None);
        };
        let Some(output) = self.l.outputs[id.0 as usize] else {
            return Ok(None);
        };
        let signature = self.l.package.functions[output.index()].signature;
        let result = self.l.package.signatures[signature.index()].return_type;
        let bc::TypeDef::Builtin(contract) = self.l.package.types[result.index()] else {
            return Ok(None);
        };
        let expr_ty = m.facts()[expression.0 as usize].ty;
        let check = match contract {
            bc::BuiltinType::Any => None,
            bc::BuiltinType::Int if integer => None,
            _ if self.type_satisfies_builtin(expr_ty, contract) => None,
            _ => Some(result),
        };
        aliases.sort_unstable_by_key(|a| a.0);
        let mut bound = Vec::new();
        self.l.b.reserve(&mut bound, aliases.len())?;
        bound.extend_from_slice(aliases);
        std::mem::swap(&mut self.locals, &mut bound);
        let result = self.expr_use(
            expression,
            0,
            if demand == Demand::Discard {
                Demand::Value
            } else {
                demand
            },
        );
        std::mem::swap(&mut self.locals, &mut bound);
        self.l.b.release(bound);
        let value = result?.expect("scalar leaf value");
        if let Some(ty) = check
            && !(contract == bc::BuiltinType::Int
                && self
                    .current
                    .and_then(|id| self.ir.blocks[id.0 as usize].operations.last())
                    .is_some_and(|op| {
                        op.instruction.opcode == bc::Opcode::LoadInt16 as u16
                            && op.instruction.operands[0] == value.operand()
                    }))
        {
            self.op(bc::Opcode::CheckType, value.operand(), ty.0, 0, call)?;
        }
        Ok(Some(value))
    }
}

// None rejects control flow, writes, calls and other non-leaf expressions.
// A proven integer result needs no extra annotation check.
fn scalar_expression(
    m: &h::AnalyzedModule,
    n: h::NodeId,
    inputs: &[Local],
    left: &mut usize,
) -> Option<bool> {
    *left = left.checked_sub(1)?;
    let node = m.hir().node(n);
    match (node.kind, node.form) {
        (H::Literal, _) => Some(m.types()[m.facts()[n.0 as usize].ty.0 as usize] == h::Type::Int),
        (H::Name, _) => {
            let symbol = m.facts()[n.0 as usize].symbol?;
            Some(inputs.iter().find(|a| a.0 == symbol)?.2 == LocalType::Int)
        }
        (
            H::Member,
            Form::Member {
                object,
                chain: false,
                optional: false,
                ..
            },
        ) if m.hir().node(object).kind == H::Name => {
            scalar_expression(m, object, inputs, left)?;
            Some(false)
        }
        (H::Group, Form::Single { child }) => scalar_expression(m, child, inputs, left),
        (
            H::Binary,
            Form::Binary {
                left: a,
                operator,
                right: b,
            },
        ) => {
            let opcode = binary(operator.kind)?;
            let x = scalar_expression(m, a, inputs, left)?;
            let y = scalar_expression(m, b, inputs, left)?;
            Some(
                x && y
                    && matches!(
                        opcode,
                        bc::Opcode::Add
                            | bc::Opcode::Sub
                            | bc::Opcode::Mul
                            | bc::Opcode::Div
                            | bc::Opcode::Rem
                    ),
            )
        }
        _ => None,
    }
}

const MAX_TYPE_MATCH_DEPTH: usize = 8;

fn type_satisfies_inner(
    types: &[h::Type],
    actual: h::TypeId,
    expected: h::TypeId,
    depth: usize,
) -> bool {
    if depth >= MAX_TYPE_MATCH_DEPTH {
        return false;
    }
    match (&types[actual.0 as usize], &types[expected.0 as usize]) {
        (_, h::Type::Any) => true,
        (h::Type::Int, h::Type::Int)
        | (h::Type::Float, h::Type::Float)
        | (h::Type::Bool, h::Type::Bool)
        | (h::Type::Null, h::Type::Null)
        | (h::Type::String | h::Type::StringLiteral(_), h::Type::String) => true,
        (h::Type::StringLiteral(a), h::Type::StringLiteral(b)) => a == b,
        (h::Type::Union(members), _) if !members.is_empty() => members
            .iter()
            .all(|&member| type_satisfies_inner(types, member, expected, depth + 1)),
        (_, h::Type::Union(members)) => members
            .iter()
            .any(|&member| type_satisfies_inner(types, actual, member, depth + 1)),
        _ => false,
    }
}

fn type_satisfies_builtin_inner(
    types: &[h::Type],
    actual: h::TypeId,
    expected: bc::BuiltinType,
    depth: usize,
) -> bool {
    if depth >= MAX_TYPE_MATCH_DEPTH {
        return false;
    }
    match (&types[actual.0 as usize], expected) {
        (_, bc::BuiltinType::Any) => true,
        (h::Type::Int, bc::BuiltinType::Int)
        | (h::Type::Float, bc::BuiltinType::Float)
        | (h::Type::Bool, bc::BuiltinType::Bool)
        | (h::Type::Null, bc::BuiltinType::Null)
        | (h::Type::String | h::Type::StringLiteral(_), bc::BuiltinType::String) => true,
        (h::Type::Union(members), _) if !members.is_empty() => members
            .iter()
            .all(|&member| type_satisfies_builtin_inner(types, member, expected, depth + 1)),
        _ => false,
    }
}
