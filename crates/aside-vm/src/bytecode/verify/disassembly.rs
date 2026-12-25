//! Verified bytecode disassembly.
use super::*;

/// Streaming disassembly to a caller-owned sink; text includes descriptor fields,
/// source byte spans and the exact shared flow/suspension contract.
pub fn disassemble(program: &VerifiedProgram, out: &mut impl Write) -> std::fmt::Result {
    let p = program.package();
    writeln!(
        out,
        "ASIDBC02 format={} language={} abi={} content={} bytes={} capacity={}",
        p.format_version,
        p.language_version,
        p.host_abi_version,
        p.content_version,
        program.stats().encoded_bytes,
        program.stats().owned_capacity_bytes
    )?;
    for (id, module) in p.modules.iter().enumerate() {
        writeln!(
            out,
            "module m{id} {} {module:?}",
            p.symbols[module.path.index()]
        )?;
    }
    for (id, s) in p.signatures.iter().enumerate() {
        writeln!(out, "signature s{id} {s:?}")?;
    }
    for (id, c) in p.constants.iter().enumerate() {
        writeln!(out, "const k{id} {c:?}")?;
    }
    for (id, n) in p.natives.iter().enumerate() {
        writeln!(
            out,
            "native n{id} {}@{} {n:?}",
            p.symbols[n.symbol.index()],
            n.abi_version
        )?;
    }
    for (id, f) in p.functions.iter().enumerate() {
        writeln!(
            out,
            "function f{id} {} {:?} {:?} s{} regs={} captures={:?}",
            p.symbols[f.name.index()],
            f.kind,
            f.context,
            f.signature.0,
            f.register_count,
            f.captures
        )?;
        for (d, desc) in f.descriptors.iter().enumerate() {
            writeln!(out, "  descriptor d{d} {desc:?}")?;
        }
        for (binding, definition) in f.bindings.iter().enumerate() {
            writeln!(
                out,
                "  binding b{binding} {} {definition:?}",
                p.symbols[definition.name.index()]
            )?;
        }
        for (r, region) in f.regions.iter().enumerate() {
            writeln!(out, "  region e{r} {region:?}")?;
        }
        for item in f.code.indexed_iter() {
            let (pc, i) = item.map_err(|_| std::fmt::Error)?;
            let spec = instruction_spec(i.opcode).expect("verified opcode");
            write!(out, "  {pc:04} {:04x} {}", i.opcode, spec.mnemonic)?;
            for (kind, operand) in spec.operands.iter().zip(i.operands) {
                if *kind != OperandKind::Unused {
                    write!(out, " {kind:?}={operand}")?;
                }
            }
            write!(
                out,
                " ; {:?} throw={} suspend={:?}",
                spec.flow, spec.may_throw, spec.suspension
            )?;
            if let Some(span) = program.source_at(FunctionId(id as u32), Pc(pc as u32)) {
                write!(
                    out,
                    " {}:{}..{}",
                    p.symbols[p.sources[span.file.index()].path.index()],
                    span.start,
                    span.end
                )?;
            }
            writeln!(out)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod bounded_index_tests {
    use super::super::*;

    #[test]
    fn symbol_hash_collisions_keep_exact_unique_checks_and_bounded_scratch() {
        let mut p: BytecodePackage = BytecodePackage {
            symbols: (0..10_000).map(|i| format!("s{i:04x}")).collect(),
            ..BytecodePackage::default()
        };
        let limits = Limits::default();
        let (_, owned, _) = super::super::super::codec::measure(&p, limits).unwrap();
        let mut b = Budget::new(limits, owned);
        let allocation = allocation_counter::measure(|| {
            // Force every distinct symbol into one bucket. Equality stays exact,
            // the fallback remains sorted, and no probabilistic assumption is needed.
            validate_symbols_with_hash(&p, &mut b, |_| 0).unwrap();
        });
        assert_eq!(allocation.bytes_current, 0);
        assert_eq!(allocation.bytes_max as usize, b.peak);
        assert_eq!(b.scratch, 0);
        assert_eq!(
            b.peak,
            p.symbols.len() * (std::mem::size_of::<(u64, u32)>() + std::mem::size_of::<&str>())
        );
        assert!(b.work < limits.max_work);

        p.symbols.push(p.symbols[0].clone());
        let mut b = Budget::new(limits, owned);
        assert_eq!(
            validate_symbols_with_hash(&p, &mut b, |_| 0)
                .unwrap_err()
                .kind,
            ErrorKind::Encoding
        );
        let mut b = Budget::new(
            Limits {
                max_work: 100,
                ..limits
            },
            owned,
        );
        assert_eq!(
            validate_symbols_with_hash(&p, &mut b, |_| 0)
                .unwrap_err()
                .kind,
            ErrorKind::Limit
        );
        assert_eq!(
            b.peak, 0,
            "work limit is checked before reserving the index"
        );
    }

    #[test]
    fn collision_fallback_capacity_is_checked_before_its_reservation() {
        let p: BytecodePackage = BytecodePackage {
            symbols: (0..1000).map(|i| format!("s{i:04x}")).collect(),
            ..BytecodePackage::default()
        };
        let limits = Limits::default();
        let (_, owned, _) = super::super::super::codec::measure(&p, limits).unwrap();
        let index_bytes = p.symbols.len() * std::mem::size_of::<(u64, u32)>();
        let group_bytes = p.symbols.len() * std::mem::size_of::<&str>();
        let mut b = Budget::new(
            Limits {
                max_allocation_bytes: owned + index_bytes + group_bytes - 1,
                ..limits
            },
            owned,
        );
        assert_eq!(
            validate_symbols_with_hash(&p, &mut b, |_| 0)
                .unwrap_err()
                .kind,
            ErrorKind::Limit
        );
        assert_eq!(b.peak, index_bytes);
    }
}
