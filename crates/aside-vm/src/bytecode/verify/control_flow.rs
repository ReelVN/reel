//! Instruction edges and exception region verification.
use super::*;

pub(super) fn ranges(r: &ExceptionRegion) -> impl Iterator<Item = PcRange> + '_ {
    std::iter::once(r.protected)
        .chain(r.catch.as_ref().map(|c| c.range))
        .chain(r.finally)
}
pub(super) fn validate_regions(
    f: &FunctionDef<impl InstructionSequence, impl SourceMapSequence, impl DescriptorSequence>,
    b: &mut Budget,
) -> Result<(), Error> {
    for (index, r) in f.regions.iter().enumerate() {
        check(
            r.catch.is_some() || r.finally.is_some(),
            ErrorKind::Region,
            "empty exception region",
        )?;
        for range in ranges(r) {
            check(
                range.start < range.end
                    && range.end.index() <= f.code.end_pc()
                    && f.code.is_boundary(range.start.index())
                    && f.code.is_boundary(range.end.index()),
                ErrorKind::Region,
                "exception range bounds",
            )?;
        }
        if let Some(c) = &r.catch {
            reg(f, c.exception)?;
        }
        check(
            !r.catch.as_ref().is_some_and(|c| c.range.contains(Pc(0)))
                && !r.finally.is_some_and(|range| range.contains(Pc(0))),
            ErrorKind::Region,
            "function entry inside handler",
        )?;
        let own: [Option<PcRange>; 3] = [
            Some(r.protected),
            r.catch.as_ref().map(|c| c.range),
            r.finally,
        ];
        for i in 0..3 {
            for j in i + 1..3 {
                if let (Some(a), Some(c)) = (own[i], own[j]) {
                    check(
                        a.end <= c.start || c.end <= a.start,
                        ErrorKind::Region,
                        "protected/catch/finally overlap",
                    )?;
                }
            }
        }
        if let Some(cleanup) = r.finally {
            let end = f
                .code
                .instruction(
                    f.code
                        .previous_pc(cleanup.end.index())
                        .expect("cleanup boundary"),
                )?
                .expect("verified PC");
            check(
                end.opcode == Opcode::EndFinally as u16 && end.operands[0] as usize == index,
                ErrorKind::Region,
                "finally must end with matching EndFinally",
            )?;
        }
        for other in &f.regions[..index] {
            for a in ranges(r) {
                for c in ranges(other) {
                    b.work(1)?;
                    check(
                        a != c,
                        ErrorKind::Region,
                        "ambiguous shared exception block",
                    )?;
                    check(
                        a.end <= c.start
                            || c.end <= a.start
                            || (a.start <= c.start && c.end <= a.end)
                            || (c.start <= a.start && a.end <= c.end),
                        ErrorKind::Region,
                        "partially overlapping exception blocks",
                    )?;
                }
            }
            for (inner, outer) in [(r, other), (other, r)] {
                for block in ranges(outer) {
                    b.work(3)?;
                    if ranges(inner).any(|part| block.start <= part.start && part.end <= block.end)
                    {
                        for part in ranges(inner) {
                            b.work(1)?;
                            check(
                                block.start <= part.start && part.end <= block.end,
                                ErrorKind::Region,
                                "region protected/catch/finally must share one lexical parent block",
                            )?;
                        }
                    }
                }
            }
            check(
                r.protected != other.protected,
                ErrorKind::Region,
                "duplicate protected range",
            )?;
        }
    }
    Ok(())
}
pub(super) fn validate_instruction(
    p: &BytecodePackage<impl InstructionSequence, impl SourceMapSequence, impl DescriptorSequence>,
    f: &FunctionDef<impl InstructionSequence, impl SourceMapSequence, impl DescriptorSequence>,
    range: std::ops::Range<usize>,
    i: &Instruction,
    b: &mut Budget,
    mode: &mut ParameterMode,
    prefix: u32,
) -> Result<(), Error> {
    let pc = range.start;
    let spec = instruction_spec(i.opcode)
        .ok_or_else(|| Error::new(ErrorKind::Opcode, "unknown opcode"))?;
    // Charge the instruction, operand slots and direct register accesses once.
    let mut work = 1 + spec.operands.len() as u64;
    let mut writes = |reg: Reg| {
        if *mode == ParameterMode::Share && reg.operand() < prefix {
            *mode = ParameterMode::Copy;
        }
    };
    for (kind, value) in spec.operands.iter().zip(i.operands) {
        use OperandKind::*;
        match kind {
            Unused => check(
                value == 0,
                ErrorKind::Encoding,
                "unused operand must be zero",
            )?,
            ReadReg | WriteReg | ReadWriteReg => {
                let reg =
                    Reg(u8::try_from(value)
                        .map_err(|_| Error::new(ErrorKind::Index, "register"))?);
                super::reg(f, reg)?;
                if !matches!(kind, ReadReg) {
                    writes(reg);
                }
                work += 1;
            }
            Imm8 => check(
                value <= u8::MAX as u32,
                ErrorKind::Encoding,
                "8-bit immediate",
            )?,
            Imm16 => check(
                value <= u16::MAX as u32,
                ErrorKind::Encoding,
                "16-bit immediate",
            )?,
            Const => {
                let constant = get(&p.constants, value, "instruction constant")?;
                if spec.opcode == Opcode::EqNumber {
                    check(
                        constant.numeric_value().is_some(),
                        ErrorKind::Encoding,
                        "EqNumber requires a numeric constant",
                    )?;
                }
            }
            Symbol => {
                symbol(p, SymbolId(value))?;
            }
            Type => ty(p, TypeId(value))?,
            Binding | BindingRead | BindingWrite | BindingInit => {
                let binding = get(&f.bindings, value, "instruction binding")?;
                if !matches!(kind, BindingRead) {
                    writes(binding.storage.reg());
                }
                work += 1;
            }
            Capture => {
                get(&f.captures, value, "instruction capture")?;
            }
            Pc => check(
                (value as usize) < f.code.end_pc() && f.code.is_boundary(value as usize),
                ErrorKind::Index,
                "jump PC",
            )?,
            Region => {
                get(&f.regions, value, "instruction region")?;
            }
            Descriptor(kind) => {
                let descriptor = f
                    .descriptors
                    .get(value as usize)
                    .ok_or_else(|| Error::new(ErrorKind::Index, "instruction descriptor"))?;
                check(
                    descriptor.kind() == *kind,
                    ErrorKind::Index,
                    "descriptor kind mismatch",
                )?;
                if spec.opcode == Opcode::MakeTuple
                    && matches!(descriptor, super::super::Descriptor::Sequence(_, Some(_)))
                {
                    return Err(Error::new(
                        ErrorKind::Index,
                        "tuple cannot specify an array type",
                    ));
                }
                if let super::super::Descriptor::Call(call) = descriptor {
                    let window = matches!(call.arguments, Arguments::Window(_));
                    let positional = window && call.names.is_empty();
                    let valid = match spec.opcode {
                        Opcode::CallFast => positional && call.contract.is_none(),
                        Opcode::CallNamed => window && !call.names.is_empty(),
                        Opcode::CallMethodIC => {
                            positional && matches!(call.target, CallTarget::Register(_))
                        }
                        _ => true,
                    };
                    check(valid, ErrorKind::Signature, "incompatible call descriptor")?;
                }
                // Pattern outputs are the only conditional writes in descriptors.
                if matches!(descriptor, super::super::Descriptor::Pattern(_)) {
                    writes(Reg(0));
                }
                descriptor.charge_registers(f, |units| b.work(units))?;
            }
        }
    }
    if matches!(spec.opcode, Opcode::ForRangeInit | Opcode::ForRangeStep) {
        // A is already a write. All implicit writes lie above it, so none
        // can touch a shared parameter prefix unless A already does.
        check(
            i.operands[0] + 4 <= f.register_count,
            ErrorKind::Index,
            "range register window",
        )?;
        check(
            i.operands[2] <= 1,
            ErrorKind::Encoding,
            "range inclusive flag",
        )?;
        work += 3;
    }
    b.work(work)?;
    let region_count = f.regions.len();
    if spec.may_throw && region_count != 0 {
        b.work(region_count as u64)?;
        if let Some(target) = exception_target(f, Pc(pc as u32), None) {
            let r = &f.regions[target.region.index()];
            let range = match target.kind {
                HandlerKind::Catch => r.catch.as_ref().expect("catch target").range,
                HandlerKind::Finally => r.finally.expect("finally target"),
            };
            check(
                !range.contains(Pc(pc as u32)) && range.start == target.pc,
                ErrorKind::ControlFlow,
                "exception edge re-enters its own handler",
            )?;
        }
    }
    let in_finally = |b: &mut Budget| -> Result<bool, Error> {
        b.work(region_count as u64)?;
        Ok(f.regions
            .iter()
            .any(|r| r.finally.is_some_and(|range| range.contains(Pc(pc as u32)))))
    };
    let inline = |slot: u32| {
        p.signatures[f.signature.index()]
            .parameters
            .get(slot as usize)
            .is_some_and(|param| param.default == Some(ParameterDefault::Inline))
    };
    match spec.opcode {
        Opcode::BranchProvided => check(
            inline(i.operands[0]),
            ErrorKind::Signature,
            "presence test requires a default parameter",
        )?,
        Opcode::CellNew => {
            let binding = &f.bindings[i.operands[0] as usize];
            check(
                matches!(binding.storage, BindingStorage::Cell(_))
                    && match binding.initialization {
                        BindingInitialization::Explicit => true,
                        BindingInitialization::Parameter(slot) => inline(slot),
                    },
                ErrorKind::Capture,
                "CellNew requires an explicit or defaulted cell binding",
            )?;
        }
        Opcode::Await => {
            let [_, input, top] = i.operands;
            check(
                top == 0 || (top >= prefix && top > input && top <= f.register_count),
                ErrorKind::ControlFlow,
                "Await top overlaps a live register or exceeds the frame",
            )?;
            check(
                f.context == Context::Ordinary
                    && f.kind != FunctionKind::Generator
                    && p.signatures[f.signature.index()].effects.0 & Effects::WAIT != 0
                    && !in_finally(b)?,
                ErrorKind::ControlFlow,
                "Await in restricted context/effect",
            )?;
        }
        Opcode::Yield => check(
            f.kind == FunctionKind::Generator
                && matches!(f.context, Context::Ordinary | Context::NoWait)
                && !in_finally(b)?,
            ErrorKind::ControlFlow,
            "Yield outside generator or in restricted context",
        )?,
        Opcode::ThreadSuspend => check(
            f.kind == FunctionKind::Plain && f.context == Context::Ordinary && !in_finally(b)?,
            ErrorKind::ControlFlow,
            "ThreadSuspend in restricted context",
        )?,
        Opcode::Return => check(
            !in_finally(b)?,
            ErrorKind::ControlFlow,
            "Return from finally",
        )?,
        Opcode::Rethrow => {
            b.work(region_count as u64)?;
            check(
                f.regions.iter().any(|r| {
                    r.catch
                        .as_ref()
                        .is_some_and(|c| c.range.contains(Pc(pc as u32)))
                }),
                ErrorKind::ControlFlow,
                "Rethrow outside catch",
            )?;
        }
        Opcode::EndFinally => {
            let r = &f.regions[i.operands[0] as usize];
            check(
                r.finally
                    .is_some_and(|cleanup| cleanup.end.index() == range.end),
                ErrorKind::Region,
                "EndFinally outside matching cleanup terminator",
            )?;
        }
        _ => {}
    }
    match spec.flow {
        Flow::Next | Flow::Branch => {
            check(
                range.end < f.code.end_pc(),
                ErrorKind::ControlFlow,
                "fallthrough past code",
            )?;
            if region_count != 0 {
                edge(f, pc, range.end, false, b)?;
                if spec.flow == Flow::Branch {
                    edge(f, pc, i.operands[1] as usize, false, b)?;
                }
            }
        }
        Flow::Jump if region_count != 0 => edge(f, pc, i.operands[0] as usize, false, b)?,
        Flow::Leave => {
            edge(f, pc, i.operands[0] as usize, true, b)?;
        }
        Flow::Jump | Flow::Return | Flow::Throw | Flow::EndFinally => {}
    }
    Ok(())
}
pub(super) fn edge(
    f: &FunctionDef<impl InstructionSequence, impl SourceMapSequence, impl DescriptorSequence>,
    from: usize,
    to: usize,
    leave: bool,
    b: &mut Budget,
) -> Result<(), Error> {
    let from = Pc(from as u32);
    let to = Pc(to as u32);
    let mut exits = false;
    for r in &f.regions {
        b.work(1)?;
        for handler in r
            .catch
            .as_ref()
            .map(|c| c.range)
            .into_iter()
            .chain(r.finally)
        {
            if handler.contains(to) {
                check(
                    handler.contains(from),
                    ErrorKind::ControlFlow,
                    "jump into exception handler",
                )?;
            }
            if handler.contains(from) && !handler.contains(to) {
                check(
                    !r.finally.is_some_and(|range| range == handler) && leave,
                    ErrorKind::ControlFlow,
                    "handler escape requires Leave",
                )?;
                exits = true;
            }
        }
        if r.protected.contains(from) && !r.protected.contains(to) {
            check(
                leave,
                ErrorKind::ControlFlow,
                "protected exit requires Leave",
            )?;
            exits = true;
        }
        if !r.protected.contains(from) && r.protected.contains(to) {
            check(
                to == r.protected.start,
                ErrorKind::ControlFlow,
                "jump into protected interior",
            )?;
        }
    }
    if leave {
        check(
            exits,
            ErrorKind::ControlFlow,
            "Leave must exit a protected/catch region",
        )?;
    }
    Ok(())
}
pub(super) fn exception_target(
    f: &FunctionDef<impl InstructionSequence, impl SourceMapSequence, impl DescriptorSequence>,
    pc: Pc,
    skip: Option<RegionId>,
) -> Option<HandlerTarget> {
    unwind_target(f, pc, skip, None)
}
pub(super) fn strict_region_ancestor(
    f: &FunctionDef<impl InstructionSequence, impl SourceMapSequence, impl DescriptorSequence>,
    parent: RegionId,
    child: RegionId,
) -> bool {
    parent != child
        && ranges(&f.regions[parent.index()]).any(|block| {
            ranges(&f.regions[child.index()])
                .all(|part| block.start <= part.start && part.end <= block.end)
        })
}
pub(super) fn protected_or_catch_block(r: &ExceptionRegion, pc: Pc) -> Option<PcRange> {
    if r.protected.contains(pc) {
        Some(r.protected)
    } else {
        r.catch
            .as_ref()
            .filter(|c| c.range.contains(pc))
            .map(|c| c.range)
    }
}
pub(super) fn unwind_target(
    f: &FunctionDef<impl InstructionSequence, impl SourceMapSequence, impl DescriptorSequence>,
    pc: Pc,
    skip: Option<RegionId>,
    destination: Option<CleanupDestination>,
) -> Option<HandlerTarget> {
    let mut best: Option<(u32, HandlerTarget)> = None;
    for (id, r) in f.regions.iter().enumerate() {
        let region = RegionId(id as u32);
        if let Some(consumed) = skip
            && !strict_region_ancestor(f, region, consumed)
        {
            continue;
        }
        // A finally range is intentionally not a candidate for its own region.
        let Some(range) = protected_or_catch_block(r, pc) else {
            continue;
        };
        if let Some(CleanupDestination::Leave(target)) = destination
            && range.contains(target)
        {
            continue;
        }
        let catch = (destination.is_none() && range == r.protected)
            .then_some(r.catch.as_ref())
            .flatten();
        let target = if let Some(c) = catch {
            Some(HandlerTarget {
                region,
                kind: HandlerKind::Catch,
                pc: c.range.start,
                exception: Some(c.exception),
            })
        } else {
            r.finally.map(|range| HandlerTarget {
                region,
                kind: HandlerKind::Finally,
                pc: range.start,
                exception: None,
            })
        };
        if let Some(target) = target {
            let width = range.end.0 - range.start.0;
            if best.is_none_or(|(old, _)| width < old) {
                best = Some((width, target));
            }
        }
    }
    best.map(|(_, target)| target)
}
