use super::{Error, ErrorKind, Instruction, InstructionSpec, OperandKind, Pc, instruction_spec};

/// PCs address entries in editable vectors and words in runtime code.
/// Verified code is resident. Reading it never allocates or performs I/O.
pub trait InstructionSequence {
    fn len(&self) -> usize;
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    fn end_pc(&self) -> usize {
        self.len()
    }
    fn is_boundary(&self, pc: usize) -> bool {
        pc <= self.end_pc()
    }
    fn instruction(&self, pc: usize) -> Option<Instruction>;
    fn next_pc(&self, pc: usize) -> Option<usize> {
        (pc < self.end_pc()).then_some(pc + 1)
    }
    fn iter(&self) -> impl ExactSizeIterator<Item = Instruction>;
    fn indexed_iter(&self) -> impl ExactSizeIterator<Item = (usize, Instruction)> {
        self.iter().enumerate()
    }
    fn ranged_iter(&self) -> impl ExactSizeIterator<Item = (std::ops::Range<usize>, Instruction)> {
        self.iter().enumerate().map(|(pc, i)| (pc..pc + 1, i))
    }
    fn previous_pc(&self, pc: usize) -> Option<usize> {
        (pc > 0 && pc <= self.end_pc()).then(|| pc - 1)
    }
    fn editable(&self) -> Option<&[Instruction]> {
        None
    }
    fn runtime_words(&self) -> Option<&[u32]> {
        None
    }
    /// Retained allocation capacity, excluding the inline storage handle.
    fn capacity_bytes(&self) -> usize;
}
impl InstructionSequence for Vec<Instruction> {
    fn len(&self) -> usize {
        Vec::len(self)
    }
    fn instruction(&self, pc: usize) -> Option<Instruction> {
        self.get(pc).copied()
    }
    fn iter(&self) -> impl ExactSizeIterator<Item = Instruction> {
        self.as_slice().iter().copied()
    }
    fn editable(&self) -> Option<&[Instruction]> {
        Some(self)
    }
    fn capacity_bytes(&self) -> usize {
        self.capacity() * size_of::<Instruction>()
    }
}
pub(super) fn encode_pc(pcs: &[u32], target: Pc, unverified: bool) -> Result<Pc, Error> {
    if let Some(&pc) = pcs.get(target.index()) {
        return Ok(Pc(pc));
    }
    #[cfg(test)]
    if unverified {
        return Ok(Pc(pcs
            .last()
            .copied()
            .unwrap_or(0)
            .saturating_add(target.0)));
    }
    let _ = unverified;
    Err(Error::new(ErrorKind::Index, "encoding PC"))
}

// The same word layout serves assembly, admission and execution. Logical
// instructions use absolute labels. Only the packed stream uses displacements.
const EXTENDED: u32 = 0x80;
const EXTRA_ARG: u32 = 0xff;

#[derive(Clone, Copy)]
enum Form {
    Abc,
    // The logical PC remains operand 1. ABC stores the displacement last.
    AbcBranch,
    Abx,
    // These operations name the binding or region before the register.
    AbxReversed,
    Asbx,
    Sax,
}
const FORMS: [Form; 128] = {
    use OperandKind::*;
    let mut table = [Form::Abc; 128];
    let mut n = 0;
    while n < super::INSTRUCTION_SPECS.len() {
        let spec = &super::INSTRUCTION_SPECS[n];
        let op = spec.opcode as usize;
        assert!(op < 127);
        table[op] = match spec.operands {
            [Pc, _, _] => Form::Sax,
            [ReadReg, Pc, ReadReg] => Form::AbcBranch,
            [_, Pc, _] => Form::Asbx,
            [Binding | BindingInit | BindingWrite | Region, _, _] => Form::AbxReversed,
            [
                _,
                Const | Descriptor(_) | Capture | Type | Symbol | Imm16,
                Unused,
            ] => Form::Abx,
            _ => Form::Abc,
        };
        n += 1;
    }
    table
};

#[inline]
pub(super) fn word_len(head: u32) -> usize {
    1 + ((head >> 7) & 1) as usize
}

// Two words per intervening instruction is the upper bound. This keeps
// label placement independent of the order in which jumps are resolved.
pub(super) fn ordinal_len(pc: usize, i: &Instruction) -> Result<usize, Error> {
    let spec = instruction_spec(i.opcode).ok_or_else(|| Error::new(ErrorKind::Opcode, "opcode"))?;
    let [a, b, c] = i.operands;
    let wide = match FORMS[spec.opcode as usize] {
        Form::Abc => c > 255,
        Form::AbcBranch => i8::try_from(2 * (i64::from(b) - pc as i64)).is_err(),
        Form::Abx => b > 65535,
        Form::AbxReversed => a > 65535,
        Form::Asbx => i16::try_from(2 * (i64::from(b) - pc as i64)).is_err(),
        Form::Sax => !(-0x40_0000..0x40_0000).contains(&(i64::from(a) - pc as i64)),
    };
    Ok(1 + usize::from(wide))
}

pub(super) fn pack(i: Instruction, pc: u32, wide: bool) -> (u32, Option<u32>) {
    let [a, b, c] = i.operands;
    let (first, high) = match FORMS[i.opcode as usize] {
        Form::Abc => (a | b << 8 | c << 16, c >> 8),
        Form::AbcBranch => {
            let delta = b.wrapping_sub(pc);
            (a | c << 8 | delta << 16, delta >> 8)
        }
        Form::Abx => (a | b << 8, b >> 16),
        Form::AbxReversed => (b | a << 8, a >> 16),
        Form::Asbx => {
            let offset = b.wrapping_sub(pc);
            (a | offset << 8, offset >> 16)
        }
        Form::Sax => {
            let offset = a.wrapping_sub(pc);
            (offset, offset >> 24)
        }
    };
    (
        u32::from(i.opcode) | first << 8 | if wide { EXTENDED } else { 0 },
        wide.then_some(EXTRA_ARG | high << 8),
    )
}

/// A head and the next physical word. Only the extension flag makes the
/// second word part of this instruction. Dispatch reads fields on demand.
#[derive(Clone, Copy)]
pub(crate) struct Word(u32, u32);

impl Word {
    #[inline(always)]
    pub(crate) fn opcode(self) -> u8 {
        self.0 as u8 & 127
    }

    #[inline(always)]
    pub(crate) fn end(self, pc: u32) -> u32 {
        pc + word_len(self.0) as u32
    }

    #[inline(always)]
    pub(crate) fn registers(self) -> [u32; 3] {
        [(self.0 >> 8) & 255, (self.0 >> 16) & 255, self.0 >> 24]
    }

    #[inline(always)]
    fn high(self) -> u32 {
        if self.0 & EXTENDED == 0 {
            0
        } else {
            self.1 >> 8
        }
    }

    #[inline(always)]
    pub(crate) fn index_c(self) -> u32 {
        (self.0 >> 24) | self.high() << 8
    }

    #[inline(always)]
    pub(crate) fn bx(self) -> u32 {
        (self.0 >> 16) | self.high() << 16
    }

    #[inline(always)]
    pub(crate) fn compare_branch(self, pc: u32) -> u32 {
        let delta = if self.0 & EXTENDED == 0 {
            (self.0 as i32 >> 24) as u32
        } else {
            self.index_c()
        };
        pc.wrapping_add(delta)
    }

    #[inline(always)]
    pub(crate) fn branch(self, pc: u32) -> u32 {
        let offset = if self.0 & EXTENDED == 0 {
            (self.0 as i32 >> 16) as u32
        } else {
            self.bx()
        };
        pc.wrapping_add(offset)
    }

    #[inline(always)]
    pub(crate) fn jump(self, pc: u32) -> u32 {
        let offset = if self.0 & EXTENDED == 0 {
            (self.0 as i32 >> 8) as u32
        } else {
            self.0 >> 8 | self.high() << 24
        };
        pc.wrapping_add(offset)
    }

    #[inline]
    pub(crate) fn instruction(self, pc: u32) -> Instruction {
        let opcode = self.opcode() as u16;
        let [a, b, _] = self.registers();
        let operands = match FORMS[opcode as usize] {
            Form::Abc => [a, b, self.index_c()],
            Form::AbcBranch => [a, self.compare_branch(pc), b],
            Form::Abx => [a, self.bx(), 0],
            Form::AbxReversed => [self.bx(), a, 0],
            Form::Asbx => [a, self.branch(pc), 0],
            Form::Sax => [self.jump(pc), 0, 0],
        };
        Instruction { opcode, operands }
    }
}

/// Verified little-endian wire words, held in native order at runtime.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CompactCode {
    words: std::sync::Arc<[u32]>,
    count: u32,
}

impl CompactCode {
    pub(super) const HEADER_BYTES: usize = 2 * size_of::<usize>();
    pub(super) fn allocation(bytes: usize) -> usize {
        Self::HEADER_BYTES + bytes.next_multiple_of(align_of::<usize>())
    }
    pub(super) fn admitted(words: std::sync::Arc<[u32]>, count: u32) -> Self {
        Self { words, count }
    }
    pub(super) fn ordinal_pcs(code: &[Instruction], pcs: &mut Vec<u32>) -> Result<(), Error> {
        pcs.clear();
        pcs.try_reserve_exact(code.len() + 1)
            .map_err(|_| Error::new(ErrorKind::Allocation, "PC mapping"))?;
        let mut words = 0u32;
        for (ordinal, instruction) in code.iter().enumerate() {
            pcs.push(words);
            words = words
                .checked_add(ordinal_len(ordinal, instruction)? as u32)
                .ok_or_else(|| Error::new(ErrorKind::Limit, "word PC"))?;
        }
        pcs.push(words);
        Ok(())
    }

    pub(super) fn emit_words(
        code: &[Instruction],
        pcs: &[u32],
        unverified: bool,
        mut emit: impl FnMut(u32) -> Result<(), Error>,
    ) -> Result<(), Error> {
        for (ordinal, mut i) in code.iter().copied().enumerate() {
            let spec = instruction_spec(i.opcode).expect("mapped opcode");
            for (kind, value) in spec.operands.iter().zip(&mut i.operands) {
                if *kind == OperandKind::Pc {
                    *value = encode_pc(pcs, Pc(*value), unverified)?.0;
                }
            }
            let pc = pcs[ordinal];
            let (head, extra) = pack(i, pc, pcs[ordinal + 1] - pc == 2);
            emit(head)?;
            if let Some(word) = extra {
                emit(word)?;
            }
        }
        Ok(())
    }

    pub(super) fn from_ordinal(code: &[Instruction]) -> Result<(Self, Vec<u32>), Error> {
        let mut pcs = Vec::new();
        Self::ordinal_pcs(code, &mut pcs)?;
        let mut words = Vec::new();
        words
            .try_reserve_exact(pcs[code.len()] as usize)
            .map_err(|_| Error::new(ErrorKind::Allocation, "function words"))?;
        Self::emit_words(code, &pcs, false, |word| {
            words.push(word);
            Ok(())
        })?;
        Ok((Self::admitted(words.into(), code.len() as u32), pcs))
    }
    /// Validate wire headers without constructing an expanded instruction vector.
    #[cfg(test)]
    pub(crate) fn scan_words(
        words: usize,
        mut get: impl FnMut(usize) -> u32,
    ) -> Result<usize, Error> {
        Self::scan_words_checked(words, &mut get, |_| Ok(()))
    }
    #[cfg(test)]
    pub(crate) fn scan_words_checked(
        words: usize,
        mut get: impl FnMut(usize) -> u32,
        mut check: impl FnMut(&Instruction) -> Result<(), Error>,
    ) -> Result<usize, Error> {
        Self::try_scan_words_checked(
            words,
            |pc| Ok(get(pc)),
            |_, instruction, _| check(instruction),
        )
    }
    pub(crate) fn try_scan_words_checked(
        words: usize,
        mut get: impl FnMut(usize) -> Result<u32, Error>,
        mut check: impl FnMut(usize, &Instruction, &InstructionSpec) -> Result<(), Error>,
    ) -> Result<usize, Error> {
        let mut pc = 0;
        let mut count = 0;
        while pc < words {
            let head = get(pc)?;
            let spec = instruction_spec((head & 127) as u16)
                .ok_or_else(|| Error::new(ErrorKind::Opcode, "expected instruction head"))?;
            let extra = if head & EXTENDED == 0 {
                0
            } else {
                if pc + 1 >= words {
                    return Err(Error::new(ErrorKind::Truncated, "missing ExtraArg"));
                }
                let word = get(pc + 1)?;
                if word & 255 != EXTRA_ARG {
                    return Err(Error::new(ErrorKind::Encoding, "expected ExtraArg"));
                }
                word
            };
            let word = Word(head, extra);
            let i = word.instruction(pc as u32);
            let end = word.end(pc as u32);
            if extra != 0 {
                let high = extra >> 8;
                let valid = match FORMS[i.opcode as usize] {
                    Form::Abc => {
                        high != 0
                            && !matches!(
                                spec.operands[2],
                                OperandKind::Unused
                                    | OperandKind::ReadReg
                                    | OperandKind::WriteReg
                                    | OperandKind::ReadWriteReg
                                    | OperandKind::Imm8
                            )
                    }
                    Form::Abx | Form::AbxReversed => {
                        spec.operands[1] != OperandKind::Imm16 && (1..=65535).contains(&high)
                    }
                    Form::AbcBranch => ordinal_len(pc, &i)? == 2,
                    Form::Asbx => high <= 65535 && ordinal_len(pc, &i)? == 2,
                    Form::Sax => high <= 255 && ordinal_len(pc, &i)? == 2,
                };
                if !valid {
                    return Err(Error::new(ErrorKind::Encoding, "invalid ExtraArg payload"));
                }
            }
            for (kind, value) in spec.operands.iter().zip(i.operands) {
                if *kind == OperandKind::Unused && value != 0 {
                    return Err(Error::new(ErrorKind::Encoding, "unused operand"));
                }
            }
            check(pc, &i, spec)?;
            pc = end as usize;
            count += 1;
        }
        Ok(count)
    }
    #[inline(always)]
    pub(crate) fn word(&self, pc: usize) -> Word {
        let head = self.words[pc];
        Word(
            head,
            if head & EXTENDED != 0 {
                self.words[pc + 1]
            } else {
                0
            },
        )
    }

    /// Logical instruction count, excluding extensions.
    pub fn len(&self) -> usize {
        self.count as usize
    }
    /// Whether the function contains no code.
    pub fn is_empty(&self) -> bool {
        self.words.is_empty()
    }
    /// Exclusive upper bound in word PCs.
    pub fn end_pc(&self) -> usize {
        self.words.len()
    }
    /// True for a head word or the end of the function.
    pub fn is_boundary(&self, pc: usize) -> bool {
        pc == self.end_pc()
            || self
                .words
                .get(pc)
                .is_some_and(|head| head & 255 != EXTRA_ARG)
    }
    /// Decode a head word without touching any other function.
    pub fn instruction(&self, pc: usize) -> Option<Instruction> {
        (pc < self.end_pc() && self.is_boundary(pc)).then(|| self.word(pc).instruction(pc as u32))
    }
    /// Previous instruction head at a word boundary.
    pub fn previous_pc(&self, pc: usize) -> Option<usize> {
        if pc == 0 || pc > self.end_pc() {
            return None;
        }
        Some(pc - 1 - usize::from(!self.is_boundary(pc - 1)))
    }
    /// Following head or end of the function.
    pub fn next_pc(&self, pc: usize) -> Option<usize> {
        (pc < self.end_pc() && self.is_boundary(pc)).then(|| pc + word_len(self.words[pc]))
    }
    /// Walk instructions in either direction.
    pub fn iter(&self) -> CompactIter<'_> {
        CompactIter {
            code: self,
            front: 0,
            back: self.end_pc(),
            remaining: self.len(),
        }
    }
    /// Walk instructions with their word PCs.
    pub fn indexed_iter(&self) -> impl ExactSizeIterator<Item = (usize, Instruction)> {
        self.ranged_iter().map(|(range, i)| (range.start, i))
    }
    /// Physical instruction words in native byte order.
    pub fn words(&self) -> &[u32] {
        &self.words
    }
    /// Retained bytes of the shared word array and its reference counts.
    pub fn capacity_bytes(&self) -> usize {
        Self::allocation(std::mem::size_of_val(self.words()))
    }
}

impl InstructionSequence for CompactCode {
    fn len(&self) -> usize {
        self.len()
    }
    fn end_pc(&self) -> usize {
        self.end_pc()
    }
    fn is_boundary(&self, pc: usize) -> bool {
        self.is_boundary(pc)
    }
    fn instruction(&self, pc: usize) -> Option<Instruction> {
        self.instruction(pc)
    }
    fn next_pc(&self, pc: usize) -> Option<usize> {
        self.next_pc(pc)
    }
    fn iter(&self) -> impl ExactSizeIterator<Item = Instruction> {
        self.iter()
    }
    fn indexed_iter(&self) -> impl ExactSizeIterator<Item = (usize, Instruction)> {
        self.indexed_iter()
    }
    fn ranged_iter(&self) -> impl ExactSizeIterator<Item = (std::ops::Range<usize>, Instruction)> {
        let mut pc = 0;
        self.iter().map(move |i| {
            let start = pc;
            pc += word_len(self.words[pc]);
            (start..pc, i)
        })
    }
    fn previous_pc(&self, pc: usize) -> Option<usize> {
        self.previous_pc(pc)
    }
    fn runtime_words(&self) -> Option<&[u32]> {
        Some(self.words())
    }
    fn capacity_bytes(&self) -> usize {
        self.capacity_bytes()
    }
}

/// Bidirectional iterator over the instruction heads in a function.
pub struct CompactIter<'a> {
    code: &'a CompactCode,
    front: usize,
    back: usize,
    remaining: usize,
}

impl Iterator for CompactIter<'_> {
    type Item = Instruction;
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let pc = self.front as u32;
        let word = self.code.word(self.front);
        self.front = word.end(pc) as usize;
        self.remaining -= 1;
        Some(word.instruction(pc))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}
impl ExactSizeIterator for CompactIter<'_> {}
impl DoubleEndedIterator for CompactIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        self.back = self.code.previous_pc(self.back)?;
        self.remaining -= 1;
        Some(self.code.word(self.back).instruction(self.back as u32))
    }
}
impl<'a> IntoIterator for &'a CompactCode {
    type Item = Instruction;
    type IntoIter = CompactIter<'a>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Rebase every metadata PC with the same map used for branch operands.
pub(crate) fn map_metadata_pcs(
    regions: &mut [super::ExceptionRegion],
    source: &mut [super::SourceMapEntry],
    mut map: impl FnMut(super::Pc) -> Result<super::Pc, Error>,
) -> Result<(), Error> {
    fn range(
        range: &mut super::PcRange,
        map: &mut impl FnMut(super::Pc) -> Result<super::Pc, Error>,
    ) -> Result<(), Error> {
        range.start = map(range.start)?;
        range.end = map(range.end)?;
        Ok(())
    }
    for region in regions {
        range(&mut region.protected, &mut map)?;
        if let Some(catch) = &mut region.catch {
            range(&mut catch.range, &mut map)?;
        }
        if let Some(finally) = &mut region.finally {
            range(finally, &mut map)?;
        }
    }
    for entry in source {
        entry.pc = map(entry.pc)?;
    }
    Ok(())
}

impl super::RuntimePackage {
    pub(crate) fn to_unpacked(&self) -> Result<super::BytecodePackage, Error> {
        use super::*;
        let mut functions = Vec::new();
        functions
            .try_reserve_exact(self.functions.len())
            .map_err(|_| Error::new(ErrorKind::Allocation, "editable functions"))?;
        for f in &self.functions {
            let mut pcs: Vec<u32> = Vec::new();
            pcs.try_reserve_exact(f.code.len() + 1)
                .map_err(|_| Error::new(ErrorKind::Allocation, "editable PC map"))?;
            for item in f.code.indexed_iter() {
                pcs.push(item.0 as u32);
            }
            pcs.push(f.code.end_pc() as u32);
            let map = |pc: Pc| -> Result<Pc, Error> {
                pcs.binary_search(&pc.0)
                    .map(|index| Pc(index as u32))
                    .map_err(|_| Error::new(ErrorKind::Index, "word PC editing boundary"))
            };
            let mut code = Vec::new();
            code.try_reserve_exact(f.code.len())
                .map_err(|_| Error::new(ErrorKind::Allocation, "editable instructions"))?;
            for mut i in f.code.iter() {
                for (kind, value) in instruction_spec(i.opcode)
                    .ok_or_else(|| Error::new(ErrorKind::Opcode, "execution opcode"))?
                    .operands
                    .iter()
                    .zip(&mut i.operands)
                {
                    if *kind == OperandKind::Pc {
                        *value = map(Pc(*value))?.0;
                    }
                }
                code.push(i);
            }
            let mut regions = f.regions.clone();
            let mut source_map = Vec::new();
            source_map
                .try_reserve_exact(f.source_map.len())
                .map_err(|_| Error::new(ErrorKind::Allocation, "editable source runs"))?;
            source_map.extend(f.source_map.iter());
            map_metadata_pcs(&mut regions, &mut source_map, map)?;
            functions.push(FunctionDef {
                module: f.module,
                name: f.name,
                kind: f.kind,
                signature: f.signature,
                context: f.context,
                captures: f.captures.clone(),
                register_count: f.register_count,
                bindings: f.bindings.clone(),
                descriptors: f.descriptors.to_vec(),
                code,
                regions,
                source_map,
            });
        }
        Ok(BytecodePackage {
            format_version: self.format_version,
            language_version: self.language_version,
            host_abi_version: self.host_abi_version,
            content_version: self.content_version,
            text_pool: self.text_pool,
            symbols: self.symbols.clone(),
            types: self.types.clone(),
            constants: self.constants.clone(),
            signatures: self.signatures.clone(),
            natives: self.natives.clone(),
            modules: self.modules.clone(),
            functions,
            capabilities: self.capabilities.clone(),
            sources: self.sources.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::Opcode;
    #[test]
    fn extensions_are_part_of_the_preceding_instruction() {
        let code = [
            Instruction::new(Opcode::Add, 254, 2, 1),
            Instruction::new(Opcode::LoadConst, 1, 65535, 0),
            Instruction::new(Opcode::LoadConst, 2, 65536, 0),
            Instruction::new(Opcode::GetFieldIC, 3, 0, u32::MAX),
            Instruction::new(Opcode::BranchBool, 1, 0, 0),
            Instruction::new(Opcode::Return, 1, 0, 0),
        ];
        let (packed, pcs) = CompactCode::from_ordinal(&code).unwrap();
        assert_eq!(pcs, [0, 1, 2, 4, 6, 7, 8]);
        assert_eq!(packed.iter().collect::<Vec<_>>(), code);
        let words = packed.words();
        assert_eq!(words[0].to_le_bytes(), [Opcode::Add as u8, 254, 2, 1]);
        for tail in [3, 5] {
            assert_eq!(words[tail] & 255, EXTRA_ARG);
            assert_eq!(packed.instruction(tail), None);
            assert!(CompactCode::scan_words(tail, |pc| words[pc]).is_err());
            assert!(
                CompactCode::scan_words(words.len(), |pc| if pc == tail { 0 } else { words[pc] })
                    .is_err()
            );
        }
        assert!(CompactCode::scan_words(1, |_| EXTRA_ARG).is_err());
        assert_eq!(packed.previous_pc(6), Some(4));
    }
    #[test]
    fn far_branch_rebases_over_extended_constants_in_both_directions() {
        let mut code = vec![Instruction::new(Opcode::LoadConst, 0, 65536, 0); 16386];
        code[0] = Instruction::new(Opcode::BranchBool, 0, 16385, 0);
        code[16385] = Instruction::new(Opcode::BranchLt, 1, 0, 254);
        let (packed, pcs) = CompactCode::from_ordinal(&code).unwrap();
        assert_eq!(pcs[16385], 32770);
        assert_eq!(packed.instruction(0).unwrap().operands, [0, 32770, 0]);
        assert_eq!(packed.instruction(32770), Some(code[16385]));
        assert!(!packed.is_boundary(32771));
    }
}
