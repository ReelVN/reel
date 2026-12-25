use super::code_residency::{CodeStore, CodeWindow};
use super::{Error, ErrorKind, Instruction, InstructionSpec, OperandKind, Pc, instruction_spec};
use std::sync::Arc;

/// PCs address entries in editable vectors and words in runtime code.
/// Code reads propagate storage failures; an iterator always yields one result
/// per declared instruction, including when a read fails.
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
    fn instruction(&self, pc: usize) -> Result<Option<Instruction>, Error>;
    fn next_pc(&self, pc: usize) -> Result<Option<usize>, Error> {
        Ok((pc < self.end_pc()).then_some(pc + 1))
    }
    fn iter(&self) -> impl ExactSizeIterator<Item = Result<Instruction, Error>>;
    fn indexed_iter(&self) -> impl ExactSizeIterator<Item = Result<(usize, Instruction), Error>> {
        self.iter()
            .enumerate()
            .map(|(pc, value)| value.map(|value| (pc, value)))
    }
    /// Decode each instruction and its PC range in one sequential pass.
    fn ranged_iter(
        &self,
    ) -> impl ExactSizeIterator<Item = Result<(std::ops::Range<usize>, Instruction), Error>> {
        self.iter()
            .enumerate()
            .map(|(pc, value)| value.map(|value| (pc..pc + 1, value)))
    }
    fn previous_pc(&self, pc: usize) -> Option<usize> {
        (pc > 0 && pc <= self.end_pc()).then(|| pc - 1)
    }
    fn editable(&self) -> Option<&[Instruction]> {
        None
    }
    fn runtime_words(&self) -> Option<impl ExactSizeIterator<Item = Result<u32, Error>>> {
        None::<std::iter::Empty<Result<u32, Error>>>
    }
    fn runtime_store(&self) -> Option<&Arc<CodeStore>> {
        None
    }
    fn runtime_start(&self) -> u32 {
        0
    }
    /// Retained allocation capacity, excluding the inline storage handle.
    fn capacity_bytes(&self) -> usize;
}
impl InstructionSequence for Vec<Instruction> {
    fn len(&self) -> usize {
        Vec::len(self)
    }
    fn instruction(&self, pc: usize) -> Result<Option<Instruction>, Error> {
        Ok(self.get(pc).copied())
    }
    fn iter(&self) -> impl ExactSizeIterator<Item = Result<Instruction, Error>> {
        self.as_slice().iter().copied().map(Ok)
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
            [_, Pc, _] => Form::Asbx,
            [Binding | BindingInit | BindingWrite | Region, _, _] => Form::AbxReversed,
            [
                _,
                Const | Descriptor(_) | Capture | Type | BindingRead | Symbol | Imm16,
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
    pub(crate) fn read(pair: &[u8; 8]) -> Self {
        let raw = u64::from_le_bytes(*pair);
        Self(raw as u32, (raw >> 32) as u32)
    }

    pub(crate) fn cached(i: Instruction, pc: u32, end: u32) -> Self {
        let (head, extra) = pack(i, pc, end - pc == 2);
        Self(head, extra.unwrap_or(0))
    }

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
            Form::Abx => [a, self.bx(), 0],
            Form::AbxReversed => [self.bx(), a, 0],
            Form::Asbx => [a, self.branch(pc), 0],
            Form::Sax => [self.jump(pc), 0, 0],
        };
        Instruction { opcode, operands }
    }
}

/// A function range in the program's shared compressed words and boundary bitmap.
#[derive(Clone, Debug, Default)]
pub struct CompactCode {
    store: Option<Arc<CodeStore>>,
    start: u32,
    words: u32,
    count: u32,
}

/// Inspect executable instructions already in memory. Successive reads share
/// one cache window. A missing page ends the query without allocating or
/// evicting execution pages on behalf of an optional consumer.
#[derive(Default)]
pub struct ResidentCodeReader {
    window: CodeWindow,
}

impl ResidentCodeReader {
    /// Return the instruction and its following word PC, when resident.
    pub fn read(
        &mut self,
        code: &CompactCode,
        pc: usize,
    ) -> Result<Option<(Instruction, usize)>, Error> {
        if pc >= code.end_pc() || !code.is_boundary(pc) {
            return Ok(None);
        }
        code.fetch_budgeted(pc, &mut self.window, &mut |_, _| false)
    }
}
impl PartialEq for CompactCode {
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.words().eq(other.words())
    }
}
impl Eq for CompactCode {}
impl CompactCode {
    pub(crate) fn from_store(
        store: Arc<CodeStore>,
        start: u32,
        words: u32,
        count: u32,
    ) -> Result<Self, Error> {
        let end = start
            .checked_add(words)
            .ok_or_else(|| Error::new(ErrorKind::Index, "execution function range"))?;
        if end > store.words_len()
            || !store.is_boundary(start as usize)
            || !store.is_boundary(end as usize)
        {
            return Err(Error::new(
                ErrorKind::Index,
                "execution function boundaries",
            ));
        }
        Ok(Self {
            store: Some(store),
            start,
            words,
            count,
        })
    }
    pub(crate) fn store(&self) -> Option<&Arc<CodeStore>> {
        self.store.as_ref()
    }
    pub(crate) fn start(&self) -> u32 {
        self.start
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

    #[cfg(test)]
    pub(crate) fn from_ordinal(code: &[Instruction]) -> Result<(Self, Vec<u32>), Error> {
        use super::code_residency::{CodeLayout, CodeStoreBuilder};
        let mut pcs = Vec::new();
        Self::ordinal_pcs(code, &mut pcs)?;
        let layout = CodeLayout::new(pcs[code.len()] as usize, pcs.len())?;
        let mut builder = CodeStoreBuilder::new(layout)?;
        builder.append_ordinal(code, false)?;
        let words = builder.words_len();
        let compact = Self::from_store(builder.finish()?, 0, words, code.len() as u32)?;
        Ok((compact, pcs))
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
    /// Fetch at an admitted runtime PC. No boundary-table load is needed here.
    #[inline]
    pub(crate) fn fetch_cached(
        &self,
        pc: usize,
        window: &mut CodeWindow,
    ) -> Result<(Instruction, usize), Error> {
        self.fetch_budgeted(pc, window, &mut |_, _| true)?
            .ok_or_else(|| Error::new(ErrorKind::Limit, "execution code budget"))
    }
    pub(crate) fn fetch(&self, pc: usize) -> Result<(Instruction, usize), Error> {
        self.fetch_cached(pc, &mut CodeWindow::default())
    }
    #[inline]
    pub(crate) fn fetch_budgeted(
        &self,
        pc: usize,
        window: &mut CodeWindow,
        admit: &mut impl FnMut(u64, u64) -> bool,
    ) -> Result<Option<(Instruction, usize)>, Error> {
        Ok(self
            .fetch_word(pc, window, admit)?
            .map(|word| (word.instruction(pc as u32), word.end(pc as u32) as usize)))
    }
    pub(crate) fn fetch_word(
        &self,
        pc: usize,
        window: &mut CodeWindow,
        admit: &mut impl FnMut(u64, u64) -> bool,
    ) -> Result<Option<Word>, Error> {
        let store = self.store.as_ref().expect("admitted instruction");
        let global = self.start as usize + pc;
        let word = if let Some(bytes) = window.hot_pair(store, global) {
            Word::read(bytes)
        } else {
            let Some(head) = store.word_budgeted(global, window, admit)? else {
                return Ok(None);
            };
            let extra = if head & EXTENDED != 0 {
                let Some(word) = store.word_budgeted(global + 1, window, admit)? else {
                    return Ok(None);
                };
                word
            } else {
                0
            };
            Word(head, extra)
        };
        Ok(Some(word))
    }
    #[inline]
    pub fn len(&self) -> usize {
        self.count as usize
    }
    pub fn is_empty(&self) -> bool {
        self.words == 0
    }
    #[inline]
    pub fn end_pc(&self) -> usize {
        self.words as usize
    }
    pub fn is_boundary(&self, pc: usize) -> bool {
        pc == self.end_pc()
            || (pc < self.end_pc()
                && self
                    .store
                    .as_ref()
                    .expect("nonempty code")
                    .is_boundary(self.start as usize + pc))
    }
    pub fn instruction(&self, pc: usize) -> Result<Option<Instruction>, Error> {
        if pc >= self.end_pc() || !self.is_boundary(pc) {
            return Ok(None);
        }
        self.fetch(pc).map(|value| Some(value.0))
    }
    pub fn previous_pc(&self, pc: usize) -> Option<usize> {
        if pc == 0 || pc > self.end_pc() {
            return None;
        }
        let mut p = pc - 1;
        while !self.is_boundary(p) {
            p -= 1;
        }
        Some(p)
    }
    pub fn next_pc(&self, pc: usize) -> Result<Option<usize>, Error> {
        if pc >= self.end_pc() || !self.is_boundary(pc) {
            return Ok(None);
        }
        self.fetch(pc).map(|value| Some(value.1))
    }
    pub fn iter(&self) -> CompactIter<'_> {
        CompactIter {
            code: self,
            front: 0,
            back: self.end_pc(),
            remaining: self.len(),
            window: CodeWindow::default(),
        }
    }
    pub fn indexed_iter(
        &self,
    ) -> impl ExactSizeIterator<Item = Result<(usize, Instruction), Error>> {
        CompactIndexed(self.iter())
    }
    pub fn words(&self) -> impl ExactSizeIterator<Item = Result<u32, Error>> {
        let mut window = CodeWindow::default();
        (self.start..self.start + self.words).map(move |pc| {
            self.store
                .as_ref()
                .expect("nonempty code")
                .word(pc as usize, &mut window)
        })
    }
    /// The package accounts for the shared store once, outside function records.
    pub fn capacity_bytes(&self) -> usize {
        0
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
    fn instruction(&self, pc: usize) -> Result<Option<Instruction>, Error> {
        self.instruction(pc)
    }
    fn next_pc(&self, pc: usize) -> Result<Option<usize>, Error> {
        self.next_pc(pc)
    }
    fn iter(&self) -> impl ExactSizeIterator<Item = Result<Instruction, Error>> {
        self.iter()
    }
    fn indexed_iter(&self) -> impl ExactSizeIterator<Item = Result<(usize, Instruction), Error>> {
        self.indexed_iter()
    }
    fn ranged_iter(
        &self,
    ) -> impl ExactSizeIterator<Item = Result<(std::ops::Range<usize>, Instruction), Error>> {
        let mut cursor = self.iter();
        (0..self.len()).map(move |_| {
            let start = cursor.front;
            cursor
                .next()
                .expect("declared instruction count")
                .map(|value| (start..cursor.front, value))
        })
    }
    fn previous_pc(&self, pc: usize) -> Option<usize> {
        self.previous_pc(pc)
    }
    fn runtime_words(&self) -> Option<impl ExactSizeIterator<Item = Result<u32, Error>>> {
        Some(self.words())
    }
    fn runtime_store(&self) -> Option<&Arc<CodeStore>> {
        self.store()
    }
    fn runtime_start(&self) -> u32 {
        self.start()
    }
    fn capacity_bytes(&self) -> usize {
        self.capacity_bytes()
    }
}
/// Sequential execution words, with bounded reverse boundary lookup for tools.
pub struct CompactIter<'a> {
    code: &'a CompactCode,
    front: usize,
    back: usize,
    remaining: usize,
    window: CodeWindow,
}
impl Iterator for CompactIter<'_> {
    type Item = Result<Instruction, Error>;
    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        let result = self.code.fetch_cached(self.front, &mut self.window);
        self.remaining -= 1;
        Some(result.map(|(i, next)| {
            self.front = next;
            i
        }))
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
        self.back -= 1;
        while !self.code.is_boundary(self.back) {
            self.back -= 1;
        }
        self.remaining -= 1;
        Some(
            self.code
                .fetch_cached(self.back, &mut self.window)
                .map(|value| value.0),
        )
    }
}
struct CompactIndexed<'a>(CompactIter<'a>);
impl Iterator for CompactIndexed<'_> {
    type Item = Result<(usize, Instruction), Error>;
    fn next(&mut self) -> Option<Self::Item> {
        let pc = self.0.front;
        self.0.next().map(|i| i.map(|i| (pc, i)))
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        self.0.size_hint()
    }
}
impl ExactSizeIterator for CompactIndexed<'_> {}
impl<'a> IntoIterator for &'a CompactCode {
    type Item = Result<Instruction, Error>;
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
                pcs.push(item?.0 as u32);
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
            for i in f.code.iter() {
                let mut i = i?;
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
        assert_eq!(packed.iter().collect::<Result<Vec<_>, _>>().unwrap(), code);
        let words = packed.words().collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(words[0].to_le_bytes(), [Opcode::Add as u8, 254, 2, 1]);
        for tail in [3, 5] {
            assert_eq!(words[tail] & 255, EXTRA_ARG);
            assert_eq!(packed.instruction(tail).unwrap(), None);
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
        code[16385] = Instruction::new(Opcode::BranchBool, 0, 0, 0);
        let (packed, pcs) = CompactCode::from_ordinal(&code).unwrap();
        assert_eq!(pcs[16385], 32770);
        assert_eq!(
            packed.instruction(0).unwrap().unwrap().operands,
            [0, 32770, 0]
        );
        assert_eq!(packed.instruction(32770).unwrap(), Some(code[16385]));
        assert!(!packed.is_boundary(32771));
    }
}
