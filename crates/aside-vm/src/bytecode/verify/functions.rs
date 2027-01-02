//! Function, call, descriptor and pattern verification.
use super::*;

pub(super) fn validate_header(
    p: &BytecodePackage<impl InstructionSequence, impl SourceMapSequence>,
    f: &FunctionDef<impl InstructionSequence, impl SourceMapSequence>,
    b: &mut Budget,
) -> Result<ParameterMode, Error> {
    get(&p.modules, f.module.0, "function module")?;
    symbol(p, f.name)?;
    let s = get(&p.signatures, f.signature.0, "function signature")?;
    if let FunctionKind::Native(id) = f.kind {
        let native = get(&p.natives, id.0, "callable native registration")?;
        check(
            f.signature == native.signature
                && f.context == Context::Ordinary
                && f.captures.is_empty()
                && f.bindings.is_empty()
                && f.classes.is_empty()
                && f.descriptors.is_empty()
                && f.code.is_empty()
                && f.regions.is_empty()
                && f.register_count == 0,
            ErrorKind::Signature,
            "native callable uses the registration's preparation contract",
        )?;
        return validate_source_map(p, f, true).map(|()| ParameterMode::Bind);
    }
    let fixed = s.parameters.len();
    let count = fixed + usize::from(s.rest.is_some());
    check(
        f.register_count <= b.limits.max_registers.min(MAX_REGISTERS)
            && f.register_count as usize >= count,
        ErrorKind::Signature,
        "parameter register slots",
    )?;
    b.work((count + f.bindings.len()) as u64)?;
    check(
        !s.parameters
            .iter()
            .any(|p| matches!(p.default, Some(ParameterDefault::Constant(_)))),
        ErrorKind::Signature,
        "script defaults must be inline",
    )?;
    let mut bind = f.kind == FunctionKind::Generator
        || s.rest.is_some()
        || s.parameters
            .iter()
            .any(|param| !matches!(p.types[param.ty.index()], TypeDef::Builtin(_)));
    for (slot, binding) in f.bindings.iter().enumerate() {
        symbol(p, binding.name)?;
        ty(p, binding.ty)?;
        reg(f, binding.storage.reg())?;
        match binding.initialization {
            BindingInitialization::Parameter(i) => {
                let param = s
                    .parameters
                    .get(i as usize)
                    .or_else(|| s.rest.as_ref().filter(|_| i as usize == fixed))
                    .ok_or_else(|| Error::new(ErrorKind::Signature, "parameter binding index"))?;
                check(
                    slot == i as usize
                        && binding.storage.reg().operand() == i
                        && binding.name == param.name
                        && binding.ty == param.ty
                        && binding.mutable == param.mutable,
                    ErrorKind::Signature,
                    "parameter binding must match its slot and declaration",
                )?;
                bind |= matches!(binding.storage, BindingStorage::Cell(_));
            }
            BindingInitialization::Explicit => check(
                binding.storage.reg().operand() as usize >= count,
                ErrorKind::Signature,
                "local overlaps a parameter",
            )?,
        }
    }
    Ok(if bind {
        ParameterMode::Bind
    } else if f.regions.is_empty() {
        ParameterMode::Share
    } else {
        ParameterMode::Copy
    })
}

pub(super) fn validate_function(
    p: &BytecodePackage<impl InstructionSequence, impl SourceMapSequence>,
    fi: usize,
    f: &FunctionDef<impl InstructionSequence, impl SourceMapSequence>,
    uses: &mut InstructionUses,
    b: &mut Budget,
) -> Result<ParameterMode, Error> {
    let mode = validate_header(p, f, b)?;
    if matches!(f.kind, FunctionKind::Native(_)) {
        return Ok(mode);
    }
    validate_body(p, fi, f, uses, b, mode)
}
pub(super) fn validate_body(
    p: &BytecodePackage<impl InstructionSequence, impl SourceMapSequence>,
    fi: usize,
    f: &FunctionDef<impl InstructionSequence, impl SourceMapSequence>,
    uses: &mut InstructionUses,
    b: &mut Budget,
    mut mode: ParameterMode,
) -> Result<ParameterMode, Error> {
    let prefix = p.signatures[f.signature.index()].parameters.len() as u32;
    check(!f.code.is_empty(), ErrorKind::ControlFlow, "empty function")?;
    for descriptor in f.descriptors.iter() {
        validate_descriptor(p, f, descriptor, b)?;
    }
    // The Aside linker emits one synthetic initializer with its call targets in
    // descriptor order. Hosts can inspect that order before admitting this body.
    let module = &p.modules[f.module.index()];
    if module.initializer == Some(FunctionId(fi as u32))
        && p.symbols[module.path.index()] == "aside::project"
    {
        let mut instructions = f.code.ranged_iter().map(|(_, i)| i);
        for (index, descriptor) in f.descriptors.iter().enumerate() {
            check(
                instructions.next() == Some(Instruction::new(Opcode::Call, 0, index as u32, 0))
                    && matches!(descriptor, Descriptor::Call(CallDesc {
                    contract: None, target: CallTarget::Function(_),
                    arguments: Arguments::Window(RegWindow {start: Reg(0), len: 0}), names
                }) if names.is_empty()),
                ErrorKind::ControlFlow,
                "project initializer order",
            )?;
        }
        check(
            instructions.next().is_some_and(|i| {
                i == Instruction::new(Opcode::LoadConst, 0, i.operands[1], 0)
                    && p.constants.get(i.operands[1] as usize) == Some(&Const::Null)
            }) && instructions.next() == Some(Instruction::new(Opcode::Return, 0, 0, 0))
                && instructions.next().is_none(),
            ErrorKind::ControlFlow,
            "project initializer terminal",
        )?;
    }
    validate_source_map(p, f, false)?;
    validate_regions(f, b)?;
    let mut generator_ready = 0;
    for (range, i) in f.code.ranged_iter() {
        let pc = range.start;
        validate_instruction(p, f, range, &i, b, &mut mode, prefix)
            .map_err(|e| located(p, fi, pc, e))?;
        if i.opcode == Opcode::GeneratorReady as u16 {
            generator_ready += 1;
        }
        if matches!(i.opcode, op if op == Opcode::GetFieldIC as u16 || op == Opcode::SetFieldIC as u16)
        {
            let symbol = i.operands[2] as usize;
            uses.members[symbol / 32] |= 1 << (symbol % 32);
        }
        if matches!(i.opcode, op if op == Opcode::GlobalInit as u16 || op == Opcode::GlobalWrite as u16)
        {
            let Descriptor::Global { module, global } = f.descriptors[i.operands[1] as usize]
            else {
                unreachable!("verified global descriptor");
            };
            uses.writes_linked_globals |= p.modules[module.index()]
                .globals
                .get(global.index())
                .is_some_and(|definition| definition.linked_function.is_some());
        }
        if !uses.seen[i.opcode as usize] {
            uses.seen[i.opcode as usize] = true;
            uses.opcodes.push(OpcodeUse {
                opcode: i.opcode,
                function: FunctionId(fi as u32),
                pc: Pc(pc as u32),
            });
        }
    }
    check(
        generator_ready == usize::from(f.kind == FunctionKind::Generator),
        ErrorKind::ControlFlow,
        "generator entry must suspend once before the body",
    )?;
    Ok(mode)
}
pub(super) fn validate_source_map(
    p: &BytecodePackage<impl InstructionSequence, impl SourceMapSequence>,
    f: &FunctionDef<impl InstructionSequence, impl SourceMapSequence>,
    native: bool,
) -> Result<(), Error> {
    let mut prev = None;
    for m in f.source_map.entries() {
        check(
            (if native {
                m.pc.0 == 0
            } else {
                m.pc.index() < f.code.end_pc() && f.code.is_boundary(m.pc.index())
            }) && prev.is_none_or(|p| p < m.pc),
            ErrorKind::Source,
            "source PC order/range",
        )?;
        let file = get(&p.sources, m.span.file.0, "source file")?;
        check(
            m.span.start <= m.span.end
                && m.span.end as usize <= file.text.len()
                && file.text.is_char_boundary(m.span.start as usize)
                && file.text.is_char_boundary(m.span.end as usize),
            ErrorKind::Source,
            "UTF-8 source byte span",
        )?;
        prev = Some(m.pc);
    }
    Ok(())
}
pub(super) fn validate_call(
    p: &BytecodePackage<impl InstructionSequence, impl SourceMapSequence>,
    f: &FunctionDef<impl InstructionSequence, impl SourceMapSequence>,
    c: &CallDesc,
    b: &mut Budget,
) -> Result<(), Error> {
    if let Some(contract) = c.contract {
        check(
            matches!(
                get(&p.types, contract.0, "call contract")?,
                TypeDef::Function { .. }
            ),
            ErrorKind::Signature,
            "call contract must be a function type",
        )?;
    }
    let sig = match c.target {
        CallTarget::Register(r) => {
            reg(f, r)?;
            None
        }
        CallTarget::Function(id) => {
            let target = get(&p.functions, id.0, "call function")?;
            check(
                target.captures.is_empty(),
                ErrorKind::Capture,
                "direct function call requires empty captures",
            )?;
            Some(get(&p.signatures, target.signature.0, "callee signature")?)
        }
        CallTarget::Native(id) => {
            let n = get(&p.natives, id.0, "call native")?;
            Some(get(&p.signatures, n.signature.0, "native signature")?)
        }
        CallTarget::Member { receiver, name } => {
            reg(f, receiver)?;
            get(&p.symbols, name.0, "call member")?;
            None
        }
    };
    match c.arguments {
        Arguments::Packed(r) => {
            reg(f, r)?;
            check(
                c.names.is_empty(),
                ErrorKind::Signature,
                "packed builder owns argument names",
            )?;
        }
        Arguments::Window(w) => {
            window(f, w)?;
            check(
                c.names.len() <= w.len as usize,
                ErrorKind::Signature,
                "named argument count",
            )?;
            let positional = w.len as usize - c.names.len();
            unique_slice(&c.names, |n| n.name.0, b, "duplicate named argument")?;
            for (i, n) in c.names.iter().enumerate() {
                symbol(p, n.name)?;
                check(
                    n.offset as usize == positional + i,
                    ErrorKind::Signature,
                    "named arguments occupy ordered window tail",
                )?;
            }
            if let Some(s) = sig {
                check(
                    positional <= s.parameters.len() || s.rest.is_some(),
                    ErrorKind::Signature,
                    "extra positional arguments",
                )?;
                for name in &c.names {
                    b.work(1)?;
                    check(
                        s.rest.as_ref().is_none_or(|rest| rest.name != name.name),
                        ErrorKind::Signature,
                        "named argument cannot supply rest",
                    )?;
                    b.work(s.parameters.len() as u64)?;
                    if let Some(index) = s.parameters.iter().position(|p| p.name == name.name) {
                        check(
                            index >= positional,
                            ErrorKind::Signature,
                            "positional/named duplicate",
                        )?;
                    } else {
                        check(
                            s.property_bag_tail.is_some(),
                            ErrorKind::Signature,
                            "unknown named argument",
                        )?;
                    }
                }
                b.work(s.parameters.len() as u64)?;
                for (i, param) in s.parameters.iter().enumerate() {
                    b.work(c.names.len() as u64)?;
                    check(
                        i < positional
                            || param.default.is_some()
                            || c.names.iter().any(|n| n.name == param.name),
                        ErrorKind::Signature,
                        "missing required argument",
                    )?;
                }
            }
        }
    }
    Ok(())
}
pub(super) fn validate_descriptor(
    p: &BytecodePackage<impl InstructionSequence, impl SourceMapSequence>,
    f: &FunctionDef<impl InstructionSequence, impl SourceMapSequence>,
    d: &Descriptor,
    b: &mut Budget,
) -> Result<(), Error> {
    match d {
        Descriptor::Global { module, global } => {
            let m = get(&p.modules, module.0, "global module")?;
            check(
                global.index() < m.globals.len() + m.imports.len(),
                ErrorKind::Index,
                "global binding",
            )?;
        }
        Descriptor::Closure { function, captures } => {
            validate_captures(p, f, *function, captures, b)?
        }
        Descriptor::Call(c) => validate_call(p, f, c, b)?,
        Descriptor::Sequence(w, item) => {
            window(f, *w)?;
            if let Some(ty) = item {
                get(&p.types, ty.0, "array element type")?;
            }
        }
        Descriptor::Literal { keys, values, item } => {
            if !keys.is_empty() {
                check(
                    keys.len() == values.len() && item.is_none(),
                    ErrorKind::Encoding,
                    "dictionary template lengths or type",
                )?;
                b.work(keys.len() as u64)?;
                for key in keys {
                    check(
                        matches!(
                            get(&p.constants, key.0, "literal key")?,
                            Const::Int(_) | Const::Utf8(_) | Const::Text { .. }
                        ),
                        ErrorKind::Encoding,
                        "dictionary template requires string or integer keys",
                    )?;
                }
            }
            if let Some(id) = item {
                ty(p, *id)?;
            }
            b.work(values.len() as u64)?;
            for id in values {
                let value = get(&p.constants, id.0, "literal constant")?;
                check(
                    !matches!(value, Const::Tuple(_)),
                    ErrorKind::Encoding,
                    "collection template expects scalar entries",
                )?;
            }
        }
        Descriptor::Dict(pairs) => {
            for pair in pairs {
                b.work(1)?;
                reg(f, pair[0])?;
                reg(f, pair[1])?;
            }
        }
        Descriptor::DictSources(sources) => {
            for source in sources {
                b.work(1)?;
                match source {
                    DictSource::Pair(pair) => {
                        reg(f, pair[0])?;
                        reg(f, pair[1])?;
                    }
                    DictSource::Spread(source) => reg(f, *source)?,
                }
            }
        }
        Descriptor::Class(id) => {
            let c = get(&f.classes, id.0, "class definition")?;
            if let Some(id) = c.nominal {
                ty(p, id)?;
                check(
                    matches!(p.types[id.index()], TypeDef::Named { module, .. } if module == f.module),
                    ErrorKind::Signature,
                    "class nominal type module",
                )?;
            }
            if let Some(base) = c.base {
                reg(f, base)?;
            }
            unique_slice(
                &c.fields,
                |field| (field.name.0, field.is_static),
                b,
                "duplicate class field",
            )?;
            unique_slice(
                &c.methods,
                |method| (method.name.0, method.is_static),
                b,
                "duplicate class method",
            )?;
            for field in &c.fields {
                symbol(p, field.name)?;
                ty(p, field.ty)?;
                if let Some(id) = field.initializer {
                    let init = get(&p.functions, id.0, "field initializer")?;
                    check(
                        init.kind == FunctionKind::Plain && init.context == Context::NoWait,
                        ErrorKind::Signature,
                        "field initializer context",
                    )?;
                    validate_captures(p, f, id, &field.captures, b)?;
                } else {
                    check(
                        field.captures.is_empty(),
                        ErrorKind::Capture,
                        "captures without field initializer",
                    )?;
                }
            }
            for method in &c.methods {
                symbol(p, method.name)?;
                let mf = get(&p.functions, method.function.0, "class method")?;
                let ms = get(&p.signatures, mf.signature.0, "method signature")?;
                validate_captures(p, f, method.function, &method.captures, b)?;
                if !method.is_static {
                    b.work(10)?; // Four-byte receiver and initializer names.
                    check(
                        !ms.parameters.is_empty() && symbol(p, ms.parameters[0].name)? == "self",
                        ErrorKind::Signature,
                        "instance method explicit self",
                    )?;
                    check(
                        symbol(p, method.name)? != "init" || mf.kind != FunctionKind::Generator,
                        ErrorKind::Signature,
                        "generator initializer",
                    )?;
                }
                b.work(c.fields.len() as u64)?;
                check(
                    !c.fields.iter().any(|field| {
                        field.name == method.name && field.is_static == method.is_static
                    }),
                    ErrorKind::Signature,
                    "field/method conflict",
                )?;
            }
        }
        Descriptor::Super { base, member } => {
            reg(f, *base)?;
            symbol(p, *member)?;
        }
        Descriptor::Property { key, .. } => reg(f, *key)?,
        Descriptor::NumericProperty { key, scale, offset } => {
            for operand in [key, scale, offset] {
                reg(f, *operand)?;
            }
        }
        Descriptor::Pattern(pattern) => validate_pattern(p, f, pattern, b)?,
        Descriptor::Spawn { call, owner } => {
            reg(f, *owner)?;
            validate_call(p, f, call, b)?;
        }
    }
    Ok(())
}
pub(super) fn validate_captures(
    p: &BytecodePackage<impl InstructionSequence, impl SourceMapSequence>,
    f: &FunctionDef<impl InstructionSequence, impl SourceMapSequence>,
    function: FunctionId,
    captures: &[CaptureSource],
    b: &mut Budget,
) -> Result<(), Error> {
    let target = get(&p.functions, function.0, "closure function")?;
    check(
        target.captures.len() == captures.len(),
        ErrorKind::Capture,
        "capture layout count",
    )?;
    for (source, expected) in captures.iter().zip(&target.captures) {
        b.work(1)?;
        let actual = match source {
            CaptureSource::Binding(id) => {
                let binding = get(&f.bindings, id.0, "capture source binding")?;
                match binding.storage {
                    BindingStorage::Value(_) => {
                        check(
                            !binding.mutable,
                            ErrorKind::Capture,
                            "mutable capture needs a shared cell",
                        )?;
                        CaptureKind::Value
                    }
                    BindingStorage::Cell(_) => CaptureKind::Cell,
                }
            }
            CaptureSource::Capture(id) => *get(&f.captures, id.0, "forwarded capture")?,
        };
        check(
            actual == *expected,
            ErrorKind::Capture,
            "capture kind mismatch",
        )?;
    }
    Ok(())
}
pub(super) fn validate_pattern(
    p: &BytecodePackage<impl InstructionSequence, impl SourceMapSequence>,
    f: &FunctionDef<impl InstructionSequence, impl SourceMapSequence>,
    pattern: &PatternDesc,
    b: &mut Budget,
) -> Result<(), Error> {
    check(
        (pattern.root as usize) < pattern.nodes.len(),
        ErrorKind::Index,
        "pattern root",
    )?;
    // Bindings per subtree are compared without cloning complete subtree sets.
    for (i, node) in pattern.nodes.iter().enumerate() {
        let child = |x: u32| {
            check(
                (x as usize) < i,
                ErrorKind::Index,
                "pattern child must refer backwards",
            )
        };
        match node {
            PatternNode::Wildcard => {}
            PatternNode::Bind { name, output } => {
                symbol(p, *name)?;
                reg(f, *output)?;
            }
            PatternNode::Literal(c) => {
                get(&p.constants, c.0, "pattern literal")?;
            }
            PatternNode::Tuple { items, rest } | PatternNode::Array { items, rest } => {
                for x in items {
                    b.work(1)?;
                    child(*x)?;
                }
                if let Some(r) = rest {
                    child(*r)?;
                }
            }
            PatternNode::Object { fields, rest } => {
                unique_slice(fields, |field| field.name.0, b, "duplicate pattern field")?;
                for field in fields {
                    symbol(p, field.name)?;
                    child(field.node)?;
                    if let Some(id) = field.default {
                        let default = get(&p.functions, id.0, "pattern default")?;
                        check(
                            default.kind == FunctionKind::Plain
                                && default.context == Context::NoWait,
                            ErrorKind::Signature,
                            "pattern default context",
                        )?;
                        validate_captures(p, f, id, &field.captures, b)?;
                    } else {
                        check(
                            field.captures.is_empty(),
                            ErrorKind::Capture,
                            "pattern captures without default",
                        )?;
                    }
                }
                if let Some(r) = rest {
                    child(*r)?;
                }
            }
            PatternNode::Is { node, ty: kind } => {
                child(*node)?;
                ty(p, *kind)?;
            }
            PatternNode::Or { left, right } => {
                child(*left)?;
                child(*right)?;
            }
        }
    }
    for (i, node) in pattern.nodes.iter().enumerate() {
        let left = pattern_bindings(pattern, i as u32, b)?;
        // OR collection uses the left branch after validating both branches.
        unique_slice(&left, |x| x.0.0, b, "duplicate pattern binding")?;
        unique_slice(&left, |x| x.1.0, b, "duplicate pattern output register")?;
        if let PatternNode::Or {
            left: lhs,
            right: rhs,
        } = node
        {
            let l = pattern_bindings(pattern, *lhs, b)?;
            let r = pattern_bindings(pattern, *rhs, b)?;
            check(
                l.len() == r.len(),
                ErrorKind::Signature,
                "OR binding set count",
            )?;
            for pair in &l {
                b.work(r.len() as u64)?;
                check(
                    r.contains(pair),
                    ErrorKind::Signature,
                    "OR names/output registers must agree",
                )?;
            }
            b.release(l);
            b.release(r);
        }
        b.release(left);
    }
    Ok(())
}
pub(super) fn pattern_bindings(
    pattern: &PatternDesc,
    root: u32,
    b: &mut Budget,
) -> Result<Vec<(SymbolId, Reg)>, Error> {
    // A DAG can expand exponentially. Bound both the explicit walk and its output.
    let limit = pattern.nodes.len();
    let mut stack = b.vec::<u32>(limit)?;
    stack.push(root);
    let mut out = b.vec::<(SymbolId, Reg)>(limit)?;
    while let Some(id) = stack.pop() {
        b.work(1)?;
        match &pattern.nodes[id as usize] {
            PatternNode::Bind { name, output } => {
                check(
                    out.len() < limit,
                    ErrorKind::Limit,
                    "pattern binding expansion",
                )?;
                out.push((*name, *output));
            }
            PatternNode::Tuple { items, rest } | PatternNode::Array { items, rest } => {
                b.work(items.len() as u64 + u64::from(rest.is_some()))?;
                check(
                    stack.len() + items.len() + usize::from(rest.is_some()) <= limit,
                    ErrorKind::Limit,
                    "pattern work stack",
                )?;
                stack.extend(items);
                if let Some(r) = rest {
                    stack.push(*r);
                }
            }
            PatternNode::Object { fields, rest } => {
                b.work(fields.len() as u64 + u64::from(rest.is_some()))?;
                check(
                    stack.len() + fields.len() + usize::from(rest.is_some()) <= limit,
                    ErrorKind::Limit,
                    "pattern work stack",
                )?;
                stack.extend(fields.iter().map(|f| f.node));
                if let Some(r) = rest {
                    stack.push(*r);
                }
            }
            PatternNode::Is { node, .. } => {
                check(stack.len() < limit, ErrorKind::Limit, "pattern work stack")?;
                stack.push(*node);
            }
            PatternNode::Or { left, .. } => {
                check(stack.len() < limit, ErrorKind::Limit, "pattern work stack")?;
                stack.push(*left);
            }
            _ => {}
        }
    }
    b.release(stack);
    Ok(out)
}
