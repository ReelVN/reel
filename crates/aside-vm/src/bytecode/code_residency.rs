//! Immutable compressed execution words and a program-shared bounded page cache.
//! Frames retain logical PCs. Only a VM's current fetch window pins a hot page;
//! eviction never removes the reservation of a page still owned by a reader.

use super::{
    CompactCode, Error, ErrorKind, Instruction, InstructionSequence, OperandKind, Pc, compression,
    instruction_spec,
};
use miniz_oxide::inflate::{
    TINFLStatus,
    core::{DecompressorOxide, decompress, inflate_flags},
};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};

pub(crate) const PAGE_BYTES: usize = 32 * 1024;
pub(crate) const PAGE_WORDS: usize = PAGE_BYTES / 4;
pub(crate) const HOT_BYTES: usize = 8 * 1024 * 1024;
const HOT_PAGES: usize = HOT_BYTES / PAGE_BYTES;
pub(super) const INFLATE_WORKSPACE_BYTES: usize = size_of::<DecompressorOxide>();

/// Retained code ownership and the independent upper bound of the shared cache.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodeCacheStats {
    /// Immutable compressed bytes, boundaries, directories and cache slots.
    pub cold_capacity_bytes: usize,
    /// Pages owned by the cache or a VM/iterator fetch window.
    pub resident_capacity_bytes: usize,
    /// Largest simultaneous owned page allocation since admission.
    pub peak_resident_capacity_bytes: usize,
    /// Page ownership limit, including page objects and Arc allocations.
    pub hot_limit_bytes: usize,
    /// One validation page used while unpacking compressed pages.
    pub construction_scratch_bytes: usize,
    /// Cold storage, the full hot limit and bounded inflate workspace.
    pub capacity_ceiling_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CodeBlock {
    pub offset: u32,
    pub len: u32,
}

/// Immutable, independently compressed execution pages shared by all VMs using
/// a verified program. Runtime readers share a fixed eight-MiB hot-page budget.
#[derive(Debug)]
pub struct CodeStore {
    words: u32,
    packed: Box<[u8]>,
    blocks: Box<[CodeBlock]>,
    boundaries: Box<[u32]>,
    cache: Mutex<PageCache>,
    residency: Arc<Residency>,
}

#[derive(Debug, Default)]
struct Residency {
    current: AtomicUsize,
    peak: AtomicUsize,
}

struct PageCache {
    pages: Vec<Option<Arc<CodePage>>>,
    slots: Box<[u32]>,
    cursor: usize,
    inflater: Inflater,
}
impl std::fmt::Debug for PageCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PageCache")
            .field("pages", &self.pages)
            .field("slots", &self.slots)
            .field("cursor", &self.cursor)
            .finish()
    }
}

#[derive(Debug)]
pub(crate) struct CodePage {
    index: u32,
    bytes: Box<[u8]>,
    residency: Arc<Residency>,
}
impl Drop for CodePage {
    fn drop(&mut self) {
        self.residency
            .current
            .fetch_sub(self.capacity_bytes(), Ordering::Relaxed);
    }
}
impl CodePage {
    fn capacity_bytes(&self) -> usize {
        self.bytes.len() + size_of::<Self>() + 2 * size_of::<usize>()
    }
    fn word(&self, index: usize) -> u32 {
        let start = index * 4;
        u32::from_le_bytes(
            self.bytes[start..start + 4]
                .try_into()
                .expect("admitted page word"),
        )
    }
}

fn allocation() -> Error {
    Error::new(ErrorKind::Allocation, "execution code page allocation")
}
fn encoding(detail: &'static str) -> Error {
    Error::new(ErrorKind::Encoding, detail)
}
fn bytes(length: usize) -> Result<Vec<u8>, Error> {
    let mut value = Vec::new();
    value.try_reserve_exact(length).map_err(|_| allocation())?;
    value.resize(length, 0);
    Ok(value)
}

/// Sequential reader for the wire shape pass. Functions partition the same
/// word stream, so a page stays available across function boundaries.
pub(super) struct CodeScan {
    words: u32,
    packed: Vec<u8>,
    blocks: Vec<CodeBlock>,
    boundaries: Vec<u32>,
    page: Vec<u8>,
    loaded: Option<usize>,
    inflater: Inflater,
}

impl CodeScan {
    pub(super) fn new(words: u32, packed: Vec<u8>, blocks: Vec<CodeBlock>) -> Result<Self, Error> {
        let mut offset = 0;
        for block in &blocks {
            if block.offset as usize != offset || block.len as usize > packed.len() - offset {
                return Err(encoding("execution code page extent"));
            }
            offset += block.len as usize;
        }
        if offset != packed.len() {
            return Err(encoding("execution code compressed extent"));
        }
        let mut boundaries = Vec::new();
        let len = (words as usize).div_ceil(32);
        boundaries
            .try_reserve_exact(len)
            .map_err(|_| allocation())?;
        boundaries.resize(len, 0);
        Ok(Self {
            words,
            packed,
            blocks,
            boundaries,
            page: bytes(if words == 0 { 0 } else { PAGE_BYTES })?,
            loaded: None,
            inflater: Inflater::default(),
        })
    }

    pub(super) fn function(
        &mut self,
        start: u32,
        end: u32,
        mut check: impl FnMut(&super::Instruction, &super::InstructionSpec) -> Result<(), Error>,
    ) -> Result<usize, Error> {
        if end > self.words {
            return Err(Error::new(ErrorKind::Index, "execution function range"));
        }
        let start = start as usize;
        super::CompactCode::try_scan_words_checked(
            end as usize - start,
            |pc| {
                let word = start + pc;
                let index = word / PAGE_WORDS;
                if self.loaded != Some(index) {
                    let block = self.blocks[index];
                    let offset = block.offset as usize;
                    let packed = &self.packed[offset..offset + block.len as usize];
                    let len = (self.words as usize - index * PAGE_WORDS).min(PAGE_WORDS) * 4;
                    if !self.inflater.decode_exact(packed, &mut self.page[..len]) {
                        return Err(encoding("invalid compressed execution code"));
                    }
                    self.loaded = Some(index);
                }
                Ok(u32::from_le_bytes(
                    self.page.as_chunks::<4>().0[word % PAGE_WORDS],
                ))
            },
            |pc, instruction, spec| {
                let word = start + pc;
                self.boundaries[word / 32] |= 1 << (word % 32);
                check(instruction, spec)
            },
        )
    }

    pub(super) fn finish(self, scanned: u32) -> Result<Arc<CodeStore>, Error> {
        if scanned != self.words {
            return Err(encoding("unreferenced execution words"));
        }
        CodeStore::indexed(
            self.words,
            self.packed,
            self.blocks,
            self.boundaries,
            self.inflater,
        )
    }
}

impl CodeStore {
    pub(crate) fn planned_capacity_bytes(
        words: u32,
        packed_len: usize,
        block_count: usize,
    ) -> Result<usize, Error> {
        let hot = HOT_PAGES.min(block_count);
        let inflater = if words == 0 {
            0
        } else {
            INFLATE_WORKSPACE_BYTES
        };
        let fixed = size_of::<Self>()
            + 2 * size_of::<usize>()
            + size_of::<Residency>()
            + 2 * size_of::<usize>()
            + inflater;
        fixed
            .checked_add(packed_len)
            .and_then(|value| {
                value.checked_add(block_count.checked_mul(size_of::<CodeBlock>() + 4)?)
            })
            .and_then(|value| value.checked_add((words as usize).div_ceil(32).checked_mul(4)?))
            .and_then(|value| {
                value.checked_add(
                    hot.checked_mul(PAGE_BYTES + size_of::<CodePage>() + 4 * size_of::<usize>())?,
                )
            })
            .ok_or_else(|| Error::new(ErrorKind::Limit, "execution code allocation size"))
    }
    pub(crate) fn construction_scratch_bytes() -> usize {
        PAGE_BYTES
    }
    fn indexed(
        words: u32,
        packed: Vec<u8>,
        blocks: Vec<CodeBlock>,
        boundaries: Vec<u32>,
        inflater: Inflater,
    ) -> Result<Arc<Self>, Error> {
        let mut pages = Vec::new();
        pages
            .try_reserve_exact(HOT_PAGES.min(blocks.len()))
            .map_err(|_| allocation())?;
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(blocks.len())
            .map_err(|_| allocation())?;
        slots.resize(blocks.len(), u32::MAX);
        Ok(Arc::new(Self {
            words,
            packed: packed.into_boxed_slice(),
            blocks: blocks.into_boxed_slice(),
            boundaries: boundaries.into_boxed_slice(),
            cache: Mutex::new(PageCache {
                pages,
                slots: slots.into_boxed_slice(),
                cursor: 0,
                inflater,
            }),
            residency: Arc::new(Residency::default()),
        }))
    }
    pub(crate) fn words_len(&self) -> u32 {
        self.words
    }
    /// Source records materialize after the nonempty code store is admitted.
    pub(super) fn inflate_source(&self, source: &[u8], output: &mut [u8]) -> Result<bool, Error> {
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| encoding("execution code cache lock"))?;
        Ok(cache.inflater.decode_exact(source, output))
    }
    pub(crate) fn blocks(&self) -> &[CodeBlock] {
        &self.blocks
    }
    pub(crate) fn packed(&self) -> &[u8] {
        &self.packed
    }
    pub(crate) fn is_boundary(&self, pc: usize) -> bool {
        pc == self.words as usize
            || (pc < self.words as usize && self.boundaries[pc / 32] & (1 << (pc % 32)) != 0)
    }
    /// Actual retained storage, including pages still pinned by any reader.
    pub(crate) fn capacity_bytes(&self) -> usize {
        let stats = self.cache_stats();
        stats.cold_capacity_bytes + stats.resident_capacity_bytes
    }
    pub fn cache_stats(&self) -> CodeCacheStats {
        let pages = HOT_PAGES.min(self.blocks.len());
        let inflater = if self.words == 0 {
            0
        } else {
            INFLATE_WORKSPACE_BYTES
        };
        let cold = size_of::<Self>()
            + 2 * size_of::<usize>()
            + self.packed.len()
            + self.blocks.len() * (size_of::<CodeBlock>() + 4)
            + self.boundaries.len() * 4
            + pages * size_of::<Option<Arc<CodePage>>>()
            + size_of::<Residency>()
            + 2 * size_of::<usize>()
            + inflater;
        let hot = pages * (PAGE_BYTES + size_of::<CodePage>() + 2 * size_of::<usize>());
        let scratch = if self.words == 0 {
            0
        } else {
            Self::construction_scratch_bytes()
        };
        CodeCacheStats {
            cold_capacity_bytes: cold,
            resident_capacity_bytes: self.residency.current.load(Ordering::Relaxed),
            peak_resident_capacity_bytes: self.residency.peak.load(Ordering::Relaxed),
            hot_limit_bytes: hot,
            construction_scratch_bytes: scratch,
            capacity_ceiling_bytes: cold + hot + scratch,
        }
    }
    pub(crate) fn word(self: &Arc<Self>, pc: usize, window: &mut CodeWindow) -> Result<u32, Error> {
        self.word_budgeted(pc, window, &mut |_, _| true)?
            .ok_or_else(|| Error::new(ErrorKind::Limit, "execution code budget"))
    }
    pub(crate) fn word_budgeted(
        self: &Arc<Self>,
        pc: usize,
        window: &mut CodeWindow,
        admit: &mut impl FnMut(u64, u64) -> bool,
    ) -> Result<Option<u32>, Error> {
        if pc >= self.words as usize {
            return Err(Error::new(ErrorKind::Index, "execution code word"));
        }
        let page = pc / PAGE_WORDS;
        let matches = window
            .page
            .as_ref()
            .is_some_and(|current| current.index as usize == page)
            && window
                .store
                .as_ref()
                .is_some_and(|store| Arc::ptr_eq(store, self));
        if !matches {
            // Release our old pin before asking the bounded cache for a page.
            window.page = None;
            window.store = None;
            let Some(page) = self.page(page, admit)? else {
                return Ok(None);
            };
            window.page = Some(page);
            window.store = Some(self.clone());
        }
        Ok(Some(
            window
                .page
                .as_ref()
                .expect("loaded code page")
                .word(pc % PAGE_WORDS),
        ))
    }
    fn page(
        &self,
        index: usize,
        admit: &mut impl FnMut(u64, u64) -> bool,
    ) -> Result<Option<Arc<CodePage>>, Error> {
        let mut cache = self
            .cache
            .lock()
            .map_err(|_| encoding("execution code cache lock"))?;
        if cache.slots[index] != u32::MAX
            && let Some(page) = &cache.pages[cache.slots[index] as usize]
        {
            return Ok(Some(page.clone()));
        }
        let block = self.blocks[index];
        let length = ((self.words as usize - index * PAGE_WORDS).min(PAGE_WORDS)) * 4;
        let allocation = length + size_of::<CodePage>() + 2 * size_of::<usize>();
        if !admit(
            (length + block.len as usize / 4 + 1) as u64,
            allocation as u64,
        ) {
            return Ok(None);
        }
        let limit = HOT_PAGES.min(self.blocks.len());
        let slot = if cache.pages.len() < limit {
            cache.pages.push(None);
            cache.pages.len() - 1
        } else {
            let mut available = None;
            for delta in 0..limit {
                let slot = (cache.cursor + delta) % limit;
                if cache.pages[slot]
                    .as_ref()
                    .is_none_or(|page| Arc::strong_count(page) == 1)
                {
                    available = Some(slot);
                    break;
                }
            }
            available.ok_or_else(|| {
                Error::new(ErrorKind::Limit, "execution code cache pages are pinned")
            })?
        };
        if let Some(previous) = cache.pages[slot].take() {
            cache.slots[previous.index as usize] = u32::MAX;
        }
        cache.cursor = (slot + 1) % limit;
        let mut output = bytes(length)?;
        let PageCache {
            pages,
            slots,
            inflater,
            ..
        } = &mut *cache;
        if !inflater.decode_exact(
            &self.packed[block.offset as usize..block.offset as usize + block.len as usize],
            &mut output,
        ) {
            return Err(encoding("invalid compressed execution code"));
        }
        let page = CodePage {
            index: index as u32,
            bytes: output.into_boxed_slice(),
            residency: self.residency.clone(),
        };
        let current = self
            .residency
            .current
            .fetch_add(page.capacity_bytes(), Ordering::Relaxed)
            + page.capacity_bytes();
        self.residency.peak.fetch_max(current, Ordering::Relaxed);
        let page = Arc::new(page);
        slots[index] = slot as u32;
        pages[slot] = Some(page.clone());
        Ok(Some(page))
    }
}

#[cold]
#[inline(never)]
fn allocate_inflater() -> Box<DecompressorOxide> {
    // miniz constructs the state by value. Isolate that stack frame from the
    // callers which reuse the initialized state.
    Box::new(DecompressorOxide::new())
}

#[derive(Default)]
pub(super) struct Inflater(Option<Box<DecompressorOxide>>);

impl Inflater {
    pub(super) fn decode_exact(&mut self, source: &[u8], output: &mut [u8]) -> bool {
        let state = match &mut self.0 {
            Some(existing) => {
                existing.init();
                existing.as_mut()
            }
            None => self.0.insert(allocate_inflater()).as_mut(),
        };
        let flags = inflate_flags::TINFL_FLAG_PARSE_ZLIB_HEADER
            | inflate_flags::TINFL_FLAG_USING_NON_WRAPPING_OUTPUT_BUF;
        let (status, consumed, written) = decompress(state, source, output, 0, flags);
        status == TINFLStatus::Done && consumed == source.len() && written == output.len()
    }
}

/// One current page per VM or sequential reader. The hot hit only reads this
/// immutable page; it does not acquire a mutex or borrow an interior cell.
#[derive(Default, Debug)]
pub(crate) struct CodeWindow {
    store: Option<Arc<CodeStore>>,
    page: Option<Arc<CodePage>>,
}
impl CodeWindow {
    /// Return `(page_base_word, page_bytes)` for the currently resident code page.
    /// A VM always executes against one verified `CodeStore`, so callers within
    /// one VM slice can index this page slice directly without per-instruction Arc checks.
    #[inline(always)]
    pub(crate) fn page_bytes(&self) -> Option<(usize, &[u8])> {
        let page = self.page.as_ref()?;
        Some((page.index as usize * PAGE_WORDS, &page.bytes))
    }

    /// One identity/page check admits the maximum four-word instruction window.
    /// The final three words of a page use the fallible cross-page path.
    #[inline]
    pub(crate) fn hot_quad(&self, store: &Arc<CodeStore>, pc: usize) -> Option<&[u8; 16]> {
        let page = self.page.as_ref()?;
        if page.index as usize != pc / PAGE_WORDS || !Arc::ptr_eq(self.store.as_ref()?, store) {
            return None;
        }
        let start = (pc % PAGE_WORDS) * 4;
        page.bytes.get(start..start + 16)?.try_into().ok()
    }
}

/// Size the one shared store and its largest per-function PC map before packing.
pub(super) struct CodeLayout {
    pub words: u32,
    pub blocks: usize,
    pub packed_bound: usize,
    pc_count: usize,
}

impl CodeLayout {
    pub fn measure<'a, C: InstructionSequence + 'a>(
        functions: impl Iterator<Item = &'a C>,
    ) -> Result<Self, Error> {
        let mut words = 0usize;
        let mut pc_count = 0;
        for code in functions {
            if code.editable().is_some() {
                pc_count = pc_count.max(code.len() + 1);
            }
            words = words
                .checked_add(Self::word_count(code)?)
                .ok_or_else(|| Error::new(ErrorKind::Limit, "code words"))?;
        }
        Self::new(words, pc_count)
    }

    pub fn word_count(code: &impl InstructionSequence) -> Result<usize, Error> {
        if code.runtime_words().is_some() {
            return Ok(code.end_pc());
        }
        code.iter().try_fold(0usize, |n, i| {
            n.checked_add(1 + CompactCode::shape(&i?)?.3)
                .ok_or_else(|| Error::new(ErrorKind::Limit, "code words"))
        })
    }

    pub fn new(words: usize, pc_count: usize) -> Result<Self, Error> {
        let blocks = words.div_ceil(PAGE_WORDS);
        let packed_bound = words
            .checked_mul(4)
            .and_then(|n| n.checked_add(words / 250 + blocks * 128))
            .ok_or_else(|| Error::new(ErrorKind::Limit, "code packing capacity"))?;
        Ok(Self {
            words: u32::try_from(words).map_err(|_| Error::new(ErrorKind::Limit, "code words"))?,
            blocks,
            packed_bound,
            pc_count,
        })
    }

    pub fn capacity_bytes(&self) -> Result<usize, Error> {
        let scratch = if self.words == 0 {
            0
        } else {
            compression::COMPRESSION_SCRATCH + PAGE_BYTES
        };
        CodeStore::planned_capacity_bytes(self.words, self.packed_bound, self.blocks)?
            .checked_add(scratch + size_of::<CodeStoreBuilder>())
            .and_then(|n| n.checked_add(self.pc_count.checked_mul(4)?))
            .ok_or_else(|| Error::new(ErrorKind::Limit, "code packing capacity"))
    }
}

pub(crate) struct CodeStoreBuilder {
    pending: Vec<u8>,
    boundaries: Vec<u32>,
    next_head: usize,
    packed: Vec<u8>,
    packed_bound: usize,
    blocks: Vec<CodeBlock>,
    words: u32,
    pcs: Vec<u32>,
    compressor: Option<Box<miniz_oxide::deflate::core::CompressorOxide>>,
}

impl CodeStoreBuilder {
    pub(super) fn new(layout: CodeLayout) -> Result<Self, Error> {
        let mut boundaries = Vec::new();
        boundaries
            .try_reserve_exact((layout.words as usize).div_ceil(32))
            .map_err(|_| allocation())?;
        let mut blocks = Vec::new();
        blocks
            .try_reserve_exact(layout.blocks)
            .map_err(|_| allocation())?;
        let mut pcs = Vec::new();
        pcs.try_reserve_exact(layout.pc_count)
            .map_err(|_| allocation())?;
        let mut pending = Vec::new();
        if layout.words != 0 {
            pending
                .try_reserve_exact(PAGE_BYTES)
                .map_err(|_| allocation())?;
        }
        Ok(Self {
            pending,
            boundaries,
            next_head: 0,
            packed: Vec::new(),
            packed_bound: layout.packed_bound,
            blocks,
            words: 0,
            pcs,
            compressor: None,
        })
    }

    pub(super) fn append_ordinal(
        &mut self,
        code: &[Instruction],
        unverified: bool,
    ) -> Result<&[u32], Error> {
        CompactCode::ordinal_pcs(code, &mut self.pcs)?;
        for &original in code {
            let mut i = original;
            let spec = instruction_spec(i.opcode).expect("mapped opcode");
            for (kind, value) in spec.operands.iter().zip(&mut i.operands) {
                if *kind == OperandKind::Pc {
                    *value = super::compact::encode_pc(&self.pcs, Pc(*value), unverified)?.0;
                }
            }
            let (head, wide, packed, tail) = CompactCode::shape_for(&i, spec);
            self.push(head)?;
            if wide {
                self.push(i.operands[0])?;
            }
            if packed {
                self.push(i.operands[1] | i.operands[2] << 16)?;
            } else {
                for &operand in &i.operands[1..1 + tail - usize::from(wide)] {
                    self.push(operand)?;
                }
            }
        }
        Ok(&self.pcs)
    }

    pub(crate) fn append(
        &mut self,
        words: impl IntoIterator<Item = Result<u32, Error>>,
    ) -> Result<(), Error> {
        for word in words {
            self.push(word?)?;
        }
        Ok(())
    }

    fn push(&mut self, word: u32) -> Result<(), Error> {
        self.words = self
            .words
            .checked_add(1)
            .ok_or_else(|| Error::new(ErrorKind::Limit, "execution code word count"))?;
        self.pending.extend_from_slice(&word.to_le_bytes());
        if self.pending.len() == PAGE_BYTES {
            self.flush()?;
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<(), Error> {
        if self.pending.is_empty() {
            return Ok(());
        }
        // Index the uncompressed words while they are still available. A tail
        // may cross the page boundary and push the next head into the next page.
        let words = self.pending.as_chunks::<4>().0;
        let end = self.words as usize;
        let start = end - words.len();
        let len = end.div_ceil(32);
        self.boundaries.resize(len, 0);
        while self.next_head < end {
            self.boundaries[self.next_head / 32] |= 1 << (self.next_head % 32);
            let head = u32::from_le_bytes(words[self.next_head - start]);
            self.next_head = self
                .next_head
                .checked_add(1 + ((head >> 8) & 3) as usize)
                .ok_or_else(|| encoding("execution word extent"))?;
        }
        let offset = u32::try_from(self.packed.len())
            .map_err(|_| Error::new(ErrorKind::Limit, "compressed code offset"))?;
        let compressor = match &mut self.compressor {
            Some(compressor) => {
                compressor.reset();
                compressor
            }
            None => self.compressor.insert(Box::new(compression::compressor(6))),
        };
        let len = compression::compress(compressor, &self.pending, |part| {
            let packed = &mut self.packed;
            if packed.capacity() - packed.len() < part.len() {
                // Grow geometrically, never reserving beyond the admitted wire bound.
                let target =
                    (packed.len() + part.len()).max(packed.capacity() + packed.capacity() / 4);
                let target = target.min(self.packed_bound);
                if target - packed.len() < part.len() {
                    return Err(encoding("compressed code bound"));
                }
                packed
                    .try_reserve_exact(target - packed.len())
                    .map_err(|_| allocation())?;
            }
            packed.extend_from_slice(part);
            Ok(())
        })?;
        self.blocks.push(CodeBlock {
            offset,
            len: len as u32,
        });
        self.pending.clear();
        Ok(())
    }
    pub(crate) fn words_len(&self) -> u32 {
        self.words
    }
    pub(crate) fn capacity_bytes(&self) -> usize {
        self.pending.capacity()
            + self.boundaries.capacity() * size_of::<u32>()
            + self.packed.capacity()
            + self.blocks.capacity() * size_of::<CodeBlock>()
            + self.pcs.capacity() * size_of::<u32>()
            + size_of::<Self>()
            + if self.compressor.is_some() {
                compression::COMPRESSION_SCRATCH
            } else {
                0
            }
    }
    pub(crate) fn finish(mut self) -> Result<Arc<CodeStore>, Error> {
        self.flush()?;
        if self.next_head != self.words as usize {
            return Err(encoding("execution code word extent"));
        }
        drop(self.compressor);
        drop(self.pcs);
        drop(self.pending);
        CodeStore::indexed(
            self.words,
            self.packed,
            self.blocks,
            self.boundaries,
            Inflater::default(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bytecode::{CompactCode, Instruction, Opcode};

    fn store(pages: usize) -> Arc<CodeStore> {
        let layout = CodeLayout::new(pages * PAGE_WORDS, 0).unwrap();
        let mut builder = CodeStoreBuilder::new(layout).unwrap();
        builder
            .append(std::iter::repeat_n(
                Ok(Opcode::Return as u32),
                pages * PAGE_WORDS,
            ))
            .unwrap();
        builder.finish().unwrap()
    }

    #[test]
    fn miss_is_prepaid_and_shared_hits_keep_the_same_page_ownership() {
        let code = store(2);
        assert_eq!(code.cache_stats().resident_capacity_bytes, 0);
        let mut first = CodeWindow::default();
        assert_eq!(
            code.word_budgeted(0, &mut first, &mut |_, _| false)
                .unwrap(),
            None
        );
        assert_eq!(code.cache_stats().resident_capacity_bytes, 0);
        let mut cost = (0, 0);
        assert_eq!(
            code.word_budgeted(0, &mut first, &mut |work, allocation| {
                cost = (work, allocation);
                true
            })
            .unwrap(),
            Some(Opcode::Return as u32)
        );
        assert!(cost.0 >= PAGE_BYTES as u64);
        assert!(cost.1 >= PAGE_BYTES as u64);
        let resident = code.cache_stats().resident_capacity_bytes;
        let mut second = CodeWindow::default();
        assert_eq!(
            code.word_budgeted(1, &mut second, &mut |_, _| panic!(
                "shared hot hit is covered by instruction work"
            ))
            .unwrap(),
            Some(Opcode::Return as u32)
        );
        assert_eq!(code.cache_stats().resident_capacity_bytes, resident);
        code.word_budgeted(2, &mut first, &mut |_, _| {
            panic!("hot window bypasses cache admission")
        })
        .unwrap();
    }

    #[test]
    fn pinned_windows_are_bounded_and_fallible_exports_preserve_errors() {
        let code = store(HOT_PAGES + 1);
        let mut windows = Vec::new();
        for index in 0..HOT_PAGES {
            let mut window = CodeWindow::default();
            code.word(index * PAGE_WORDS, &mut window).unwrap();
            windows.push(window);
        }
        let stats = code.cache_stats();
        assert_eq!(stats.resident_capacity_bytes, stats.hot_limit_bytes);
        let mut extra = CodeWindow::default();
        assert_eq!(
            code.word(HOT_PAGES * PAGE_WORDS, &mut extra)
                .unwrap_err()
                .kind,
            ErrorKind::Limit
        );
        let function =
            CompactCode::from_store(code.clone(), (HOT_PAGES * PAGE_WORDS) as u32, 2, 2).unwrap();
        let mut words = function.words();
        assert_eq!(words.len(), 2);
        assert_eq!(words.next().unwrap().unwrap_err().kind, ErrorKind::Limit);
        assert_eq!(words.len(), 1);
        assert_eq!(words.next().unwrap().unwrap_err().kind, ErrorKind::Limit);
        assert_eq!(words.len(), 0);
        drop(windows.remove(0));
        code.word(HOT_PAGES * PAGE_WORDS, &mut extra).unwrap();
        assert!(code.cache_stats().peak_resident_capacity_bytes <= stats.hot_limit_bytes);
    }

    #[test]
    fn a_compact_instruction_can_cross_the_compressed_page_boundary() {
        let mut raw = vec![Instruction::new(Opcode::Return, 0, 0, 0); PAGE_WORDS - 1];
        raw.push(Instruction::new(Opcode::Add, 1, 70000, 80000));
        raw.push(Instruction::new(Opcode::Return, 0, 0, 0));
        let (shared, pcs) = CompactCode::from_ordinal(&raw).unwrap();
        let store = shared.store().unwrap();
        let mut scan =
            CodeScan::new(store.words, store.packed.to_vec(), store.blocks.to_vec()).unwrap();
        let start = pcs[PAGE_WORDS - 1];
        assert_eq!(
            scan.function(0, start, |_, _| Ok(())).unwrap(),
            PAGE_WORDS - 1
        );
        assert_eq!(scan.function(start, store.words, |_, _| Ok(())).unwrap(), 2);
        let scanned = scan.finish(store.words).unwrap();
        assert_eq!(scanned.boundaries, store.boundaries);
        let pc = pcs[PAGE_WORDS - 1] as usize;
        assert_eq!(pc, PAGE_WORDS - 1);
        assert_eq!(
            shared
                .fetch_cached(pc, &mut CodeWindow::default())
                .unwrap()
                .0,
            raw[PAGE_WORDS - 1]
        );
        assert_eq!(shared.iter().collect::<Result<Vec<_>, _>>().unwrap(), raw);
    }

    #[test]
    fn corrupt_or_trailing_compressed_data_is_rejected_before_publication() {
        let code = store(1);
        let mut packed = code.packed.to_vec();
        let blocks = code.blocks.to_vec();
        packed[3] ^= 0x80;
        assert_eq!(
            CodeScan::new(code.words, packed, blocks)
                .unwrap()
                .function(0, code.words, |_, _| Ok(()))
                .unwrap_err()
                .kind,
            ErrorKind::Encoding
        );
        let mut packed = code.packed.to_vec();
        packed.push(0);
        let mut blocks = code.blocks.to_vec();
        blocks[0].len += 1;
        assert_eq!(
            CodeScan::new(code.words, packed, blocks)
                .unwrap()
                .function(0, code.words, |_, _| Ok(()))
                .unwrap_err()
                .kind,
            ErrorKind::Encoding
        );
    }

    #[test]
    fn poisoned_cache_is_a_fallible_read_and_keeps_iterator_length_honest() {
        let code = store(1);
        let thread = code.clone();
        let _ = std::thread::spawn(move || {
            let _guard = thread.cache.lock().unwrap();
            panic!("poison test");
        })
        .join();
        let function = CompactCode::from_store(code, 0, 2, 2).unwrap();
        let mut words = function.words();
        assert_eq!(words.next().unwrap().unwrap_err().kind, ErrorKind::Encoding);
        assert_eq!(words.len(), 1);
    }
}
