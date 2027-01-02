use super::*;
use std::collections::{BinaryHeap, hash_map::RandomState};
use std::fmt::Write;
use std::hash::BuildHasher;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackageStats {
    /// Wire extent on decode, uncompressed body estimate for compiler inputs.
    pub encoded_bytes: usize,
    /// Bytes retained by the package, including the shared owner after verification.
    pub owned_capacity_bytes: usize,
    /// Retained verifier-derived metadata, already included in owned_capacity_bytes.
    pub derived_capacity_bytes: usize,
    pub instruction_bytes: usize,
    pub records: u64,
    pub declared_registers: u64,
    pub validation_work: u64,
    /// Upper bound on transient bytes above the final retained size.
    pub validation_scratch_peak: usize,
}
/// Admission cost for an explicit clone into the compiler's ordinal-PC model.
/// Metadata spare capacities form a conservative retained bound; PC maps are
/// temporary and reused one function at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EditableCloneCost {
    pub retained_capacity_bytes: usize,
    pub scratch_peak_bytes: usize,
    pub work_units: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandlerKind {
    Catch,
    Finally,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HandlerTarget {
    pub region: RegionId,
    pub kind: HandlerKind,
    pub pc: Pc,
    pub exception: Option<Reg>,
}
/// Saved normal exit destination; this is query metadata, not a wire record.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CleanupDestination {
    Return,
    Leave(Pc),
}
/// Construction is restricted to the verifier. Accessors only borrow immutable data.
#[derive(Clone, Debug)]
pub struct VerifiedProgram(std::sync::Arc<VerifiedData>, Option<TextPool>);

#[derive(Debug)]
struct VerifiedData {
    package: RuntimePackage,
    stats: PackageStats,
    constant_slots: program::ConstantSlots,
    external: Option<paged::Functions>,
    external_uses_super: bool,
    limits: Limits,
    /// First bytecode function for each linked native declaration.
    native_functions: Vec<Option<FunctionId>>,
    parameter_modes: Vec<ParameterMode>,
    module_bindings: ModuleBindings,
    opcode_uses: Vec<OpcodeUse>,
    writes_linked_globals: bool,
    member_symbols: Vec<SymbolId>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlobalBinding {
    pub offset: u32,
    pub ty: TypeId,
    pub mutable: bool,
    pub imported: bool,
}
#[derive(Debug)]
struct ModuleBindings {
    offsets: Vec<u32>,
    values: Vec<GlobalBinding>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct OpcodeUse {
    pub(super) opcode: u16,
    pub(super) function: FunctionId,
    pub(super) pc: Pc,
}
struct InstructionUses {
    opcodes: Vec<OpcodeUse>,
    seen: [bool; 256],
    members: Vec<u32>,
    writes_linked_globals: bool,
}
struct DerivedLayouts {
    constant_slots: program::ConstantSlots,
    native_functions: Vec<Option<FunctionId>>,
    parameter_modes: Vec<ParameterMode>,
    modules: ModuleBindings,
    opcode_uses: Vec<OpcodeUse>,
    writes_linked_globals: bool,
    member_symbols: Vec<SymbolId>,
}
impl VerifiedProgram {
    /// Imports resolve to their original cell; access costs are independent of
    /// the number of source modules or the length of a reexport chain.
    pub fn global_binding(
        &self,
        module: ModuleId,
        global: GlobalId,
    ) -> Result<GlobalBinding, Error> {
        let start = *get(&self.0.module_bindings.offsets, module.0, "global module")?;
        let end = *get(
            &self.0.module_bindings.offsets,
            module.0 + 1,
            "global module",
        )?;
        check(global.0 < end - start, ErrorKind::Index, "global binding")?;
        Ok(self.0.module_bindings.values[(start + global.0) as usize])
    }
    pub fn package(&self) -> &RuntimePackage {
        &self.0.package
    }
    pub(super) fn opcode_uses(&self) -> &[OpcodeUse] {
        &self.0.opcode_uses
    }
    /// Whether any instruction initializes or writes a linked declaration global.
    pub fn writes_linked_globals(&self) -> bool {
        self.0.writes_linked_globals
    }
    /// Iterate the program's registrations in NativeId order, including natives
    /// with no callable function entry or direct call site.
    pub fn natives(&self) -> impl ExactSizeIterator<Item = (NativeId, &str, &NativeDef)> {
        let package = self.package();
        package
            .natives
            .iter()
            .enumerate()
            .map(move |(index, native)| {
                let symbol = package.symbols[native.symbol.index()].as_str();
                (NativeId(index as u32), symbol, native)
            })
    }
    /// Return the first function in this program's function table bound to `native`.
    /// A registration used only for direct calls or an unknown ID returns `None`.
    pub fn native_function(&self, native: NativeId) -> Option<FunctionId> {
        self.0
            .native_functions
            .get(native.index())
            .copied()
            .flatten()
    }
    /// Every statically named member, including operands in unreachable code.
    /// VM loading interns these names directly from verified metadata.
    pub(crate) fn member_symbols(&self) -> &[SymbolId] {
        &self.0.member_symbols
    }
    /// Copy this immutable package into the compiler's editable instruction model.
    /// Execution and serialization borrow compact storage without this expansion.
    pub fn to_unpacked(&self) -> Result<BytecodePackage, Error> {
        self.require_materialized()?;
        self.package().to_unpacked()
    }
    /// Query editable-clone capacity and work before expanding execution words.
    pub fn editable_clone_cost(&self) -> Result<EditableCloneCost, Error> {
        self.require_materialized()?;
        let p = self.package();
        let overflow = || Error::new(ErrorKind::Limit, "editable clone cost");
        let mut retained = self.0.stats.owned_capacity_bytes - self.0.stats.derived_capacity_bytes;
        retained = retained
            .checked_sub(p.functions.capacity() * size_of::<RuntimeFunction>())
            .ok_or_else(overflow)?;
        retained = retained
            .checked_add(p.functions.len() * size_of::<FunctionDef>())
            .ok_or_else(overflow)?;
        let mut scratch = 0;
        let mut work = self
            .0
            .stats
            .records
            .checked_add(self.0.stats.encoded_bytes as u64)
            .ok_or_else(overflow)?;
        for f in &p.functions {
            retained = retained
                .checked_sub(f.code.capacity_bytes())
                .and_then(|n| n.checked_add(f.code.len().checked_mul(size_of::<Instruction>())?))
                .and_then(|n| n.checked_sub(f.source_map.capacity_bytes()))
                .and_then(|n| {
                    n.checked_add(
                        f.source_map
                            .len()
                            .checked_mul(size_of::<SourceMapEntry>())?,
                    )
                })
                .ok_or_else(overflow)?;
            scratch = scratch.max((f.code.len() + 1).checked_mul(4).ok_or_else(overflow)?);
            let search = 1 + u64::from(usize::BITS - f.code.len().leading_zeros());
            let queries = (f.code.len() as u64)
                .checked_mul(3)
                .and_then(|n| n.checked_add(f.source_map.len() as u64))
                .and_then(|n| n.checked_add(f.regions.len() as u64 * 6))
                .ok_or_else(overflow)?;
            work = work
                .checked_add(queries.checked_mul(search).ok_or_else(overflow)?)
                .and_then(|n| n.checked_add(f.code.len() as u64))
                .ok_or_else(overflow)?;
        }
        Ok(EditableCloneCost {
            retained_capacity_bytes: retained,
            scratch_peak_bytes: scratch,
            work_units: work,
        })
    }
    /// Reserved capacity for the text pages and their LRU, included in program bytes.
    pub fn text_cache_bytes(&self) -> usize {
        self.1.as_ref().map_or(0, TextPool::capacity_bytes)
    }
    /// Retained bytes including the shared text pool.
    pub fn execution_capacity_bytes(&self) -> usize {
        self.stats().owned_capacity_bytes
    }
    /// Measure the retained program, including any bound text pool.
    pub fn stats(&self) -> PackageStats {
        let mut stats = self.0.stats;
        if let Some(pool) = &self.1 {
            stats.owned_capacity_bytes += pool.capacity_bytes();
        }
        stats
    }
    #[inline]
    pub(crate) fn parameter_mode(&self, function: FunctionId) -> ParameterMode {
        self.0.parameter_modes[function.index()]
    }

    #[inline]
    pub(crate) fn uses_super(&self, function: FunctionId) -> bool {
        self.0.external_uses_super || self.0.package.functions[function.index()].code.uses_super
    }

    pub fn source_at(&self, function: FunctionId, pc: Pc) -> Option<SourceSpan> {
        let f = self.0.package.functions.get(function.index())?;
        if !(self.0.external.as_ref().map_or_else(
            || pc.index() < f.code.end_pc() && f.code.is_boundary(pc.index()),
            |dir| pc.0 < dir.blocks[function.index()].words,
        ) || matches!(f.kind, FunctionKind::Native(_)) && pc.0 == 0)
        {
            return None;
        }
        source_span(&f.source_map, pc)
    }
    /// Decode and verify an owned program without retaining the input.
    pub fn decode(input: &[u8], limits: Limits) -> Result<Self, Error> {
        let dir = super::codec::decode_all(input, limits)?;
        let (mut stats, layouts) = validate_program(&dir.package, limits, false)?;
        check(
            layouts.opcode_uses == dir.ops
                && layouts.member_symbols == dir.members
                && layouts.writes_linked_globals == dir.writes
                && layouts
                    .parameter_modes
                    .iter()
                    .map(|mode| *mode == ParameterMode::Share)
                    .eq(dir.shares.iter().copied()),
            ErrorKind::Encoding,
            "function summary",
        )?;
        stats.encoded_bytes = input.len();
        stats.validation_scratch_peak += dir.scratch();
        drop((dir.blocks, dir.shares, dir.members, dir.ops));
        publish(dir.package, stats, layouts, limits, None)
    }
    pub(super) fn require_materialized(&self) -> Result<(), Error> {
        check(
            !self.is_paged(),
            ErrorKind::Encoding,
            "requires materialized functions",
        )
    }
    /// Match the admitted archive identity without reading text at startup.
    pub fn bind_text_pool(mut self, pool: TextPool) -> Result<Self, Error> {
        check(
            self.package().text_pool == Some(pool.descriptor()),
            ErrorKind::Encoding,
            "text pool identity does not match bytecode",
        )?;
        let unbound_capacity = self.0.stats.owned_capacity_bytes;
        self.0.limits.allocation(
            unbound_capacity.checked_add(pool.capacity_bytes()),
            "package/text pool allocation",
        )?;

        self.1 = Some(pool);
        Ok(self)
    }
    pub fn require_text_pool(&self) -> Result<(), Error> {
        check(
            self.package().text_pool.is_none() || self.1.is_some(),
            ErrorKind::Encoding,
            "bytecode requires an external text pool",
        )
    }
    pub(crate) fn read_text(&self, offset: u32, len: u32) -> std::io::Result<String> {
        self.1.as_ref().expect("bound text pool").text(offset, len)
    }
    /// Resolve a string literal from inline or page-backed storage.
    pub fn string_constant(
        &self,
        id: ConstId,
    ) -> std::io::Result<Option<std::borrow::Cow<'_, str>>> {
        Ok(Some(match self.package().constants.get(id.index()) {
            Some(Const::Utf8(text)) => std::borrow::Cow::Borrowed(text),
            Some(Const::Text { offset, len }) => {
                self.require_text_pool().map_err(std::io::Error::other)?;
                std::borrow::Cow::Owned(self.read_text(*offset, *len)?)
            }
            _ => return Ok(None),
        }))
    }
    /// Borrow an inline byte or string constant.
    pub fn constant_bytes(&self, id: ConstId) -> Option<&[u8]> {
        Some(match self.package().constants.get(id.index())? {
            Const::Utf8(text) => text.as_bytes(),
            Const::Bytes(bytes) => bytes,

            _ => return None,
        })
    }
    /// Execution loading includes the actual dispatch/native support check.
    pub fn load(input: &[u8], limits: Limits, support: &RuntimeSupport) -> Result<Self, Error> {
        let program = Self::decode(input, limits)?;
        program.require_runtime(support)?;
        Ok(program)
    }
    /// A dispatcher must check its actual implemented opcodes and native registry.
    /// This includes unreachable code: unsupported instructions are never no-ops.
    pub fn require_runtime(&self, support: &RuntimeSupport) -> Result<(), Error> {
        self.bind_runtime(support, &support.opcodes, |_, _| Ok(()))
    }

    pub(crate) fn bind_runtime(
        &self,
        support: &RuntimeSupport,
        opcodes: &[Opcode],
        mut bind_native: impl FnMut(NativeId, &NativeSupport) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let p = &self.0.package;
        let mut b = Budget::new(self.0.limits, self.execution_capacity_bytes());
        for c in &p.capabilities {
            if !contains_text(&support.capabilities, &p.symbols[c.index()], &mut b)? {
                return Err(Error::new(
                    ErrorKind::Capability,
                    format!("missing capability {}", p.symbols[c.index()]),
                ));
            }
        }
        if support.natives.len() != p.natives.len() {
            return Err(Error::new(
                ErrorKind::Capability,
                format!(
                    "program requires {} native registrations, host supplied {}",
                    p.natives.len(),
                    support.natives.len()
                ),
            ));
        }
        for ((id, name, native), registered) in self.natives().zip(&support.natives) {
            b.work(1)?;
            if !b.text_equal(&registered.symbol, name)?
                || registered.abi_version != native.abi_version
            {
                return Err(Error::new(
                    ErrorKind::Capability,
                    format!(
                        "native slot {} requires {name}@{}, host supplied {}@{}",
                        id.0, native.abi_version, registered.symbol, registered.abi_version
                    ),
                ));
            }
            // Parameters contain fixed-size fields. Charge before derived equality.
            let signature = &p.signatures[native.signature.index()];
            b.work(signature.parameters.len() as u64 + 1)?;
            if registered.signature != *signature {
                return Err(Error::new(
                    ErrorKind::Capability,
                    format!(
                        "signature mismatch for native {name}@{}",
                        native.abi_version
                    ),
                ));
            }
            if let Some(leaf) = registered.read_only_leaf {
                check(
                    leaf.work != 0 && registered.signature.effects.0 == 0,
                    ErrorKind::Capability,
                    "read-only leaf requires nonzero work and pure effects",
                )?;
            }
            b.work(registered.required_capabilities.len() as u64)?;
            for cap in &registered.required_capabilities {
                check(
                    contains_text(&support.capabilities, cap, &mut b)?,
                    ErrorKind::Capability,
                    "trusted native capability is not authorized",
                )?;
                check(
                    contains_symbol_text(p, &native.capabilities, cap, &mut b)?
                        && contains_symbol_text(p, &p.capabilities, cap, &mut b)?,
                    ErrorKind::Capability,
                    "package omitted a capability required by trusted native registration",
                )?;
            }
            bind_native(id, registered)?;
        }
        // Typed Opcode entries share the frozen u16 domain. Normalize once;
        // dispatch admission does not rescan the host list per instruction.
        let opcode_slots = INSTRUCTION_SPECS.last().expect("opcode table").opcode as usize + 1;
        let mut supported = [false; 256];
        b.work(opcode_slots as u64 + opcodes.len() as u64)?;
        for opcode in opcodes {
            supported[*opcode as usize] = true;
        }
        for used in &self.0.opcode_uses {
            b.work(1)?;
            if !supported[used.opcode as usize] {
                let opcode = instruction_spec(used.opcode)
                    .expect("verified opcode")
                    .opcode;
                return Err(located(
                    p,
                    used.function.index(),
                    used.pc.index(),
                    Error::new(
                        ErrorKind::Capability,
                        format!("runtime does not execute {opcode:?}"),
                    ),
                ));
            }
        }
        Ok(())
    }
}
/// A package admitted through the single shared verifier. Editable vectors are
/// rebased once; packages decoded as runtime words retain their storage directly.
pub trait VerifiablePackage {
    fn verified(self, limits: Limits) -> Result<VerifiedProgram, Error>;
}
impl VerifiablePackage for BytecodePackage {
    fn verified(self, limits: Limits) -> Result<VerifiedProgram, Error> {
        let (mut stats, mut layouts) = validate_program(&self, limits, false)?;
        let package = compact_package(self, &mut stats, &mut layouts.opcode_uses, limits)?;
        publish(package, stats, layouts, limits, None)
    }
}
impl VerifiablePackage for RuntimePackage {
    fn verified(self, limits: Limits) -> Result<VerifiedProgram, Error> {
        let (stats, layouts) = validate_program(&self, limits, false)?;
        publish(self, stats, layouts, limits, None)
    }
}
pub fn verify(package: impl VerifiablePackage, limits: Limits) -> Result<VerifiedProgram, Error> {
    package.verified(limits)
}
fn publish(
    package: RuntimePackage,
    mut stats: PackageStats,
    layouts: DerivedLayouts,
    limits: Limits,
    external: Option<paged::Functions>,
) -> Result<VerifiedProgram, Error> {
    // The wire measurement counted an inline RuntimePackage. Publishing
    // moves that package into the shared allocation, alongside its layouts
    // and the strong/weak reference counts.
    let extra = size_of::<VerifiedData>() + 2 * size_of::<usize>() - size_of::<RuntimePackage>();
    stats.owned_capacity_bytes = limits.allocation(
        stats.owned_capacity_bytes.checked_add(extra),
        "shared program storage",
    )?;
    stats.derived_capacity_bytes += extra;
    stats.validation_scratch_peak = stats.validation_scratch_peak.saturating_sub(extra);
    Ok(VerifiedProgram(
        std::sync::Arc::new(VerifiedData {
            package,
            stats,
            constant_slots: layouts.constant_slots,
            // Paged functions have no resident body. Retain the conservative
            // package-wide answer without rechecking every opcode at each call.
            external_uses_super: external.is_some()
                && layouts
                    .opcode_uses
                    .iter()
                    .any(|u| u.opcode == Opcode::SuperRef as u16),
            external,
            limits,
            native_functions: layouts.native_functions,
            parameter_modes: layouts.parameter_modes,
            module_bindings: layouts.modules,
            opcode_uses: layouts.opcode_uses,
            writes_linked_globals: layouts.writes_linked_globals,
            member_symbols: layouts.member_symbols,
        }),
        None,
    ))
}
fn compact_package(
    p: BytecodePackage,
    stats: &mut PackageStats,
    opcode_uses: &mut [OpcodeUse],
    limits: Limits,
) -> Result<RuntimePackage, Error> {
    let original_capacity = stats.owned_capacity_bytes;
    let original_peak = original_capacity + stats.validation_scratch_peak;
    let mut budget = Budget::new(limits, stats.owned_capacity_bytes);
    budget.work = stats.validation_work;
    let mut functions = budget.vec::<RuntimeFunction>(p.functions.len())?;
    let mut retained = stats.owned_capacity_bytes;
    let mut instruction_bytes = 0usize;
    let mut use_cursor = 0;
    for (fi, mut f) in p.functions.into_iter().enumerate() {
        budget.work(
            (f.code.len() as u64)
                .checked_mul(6)
                .ok_or_else(|| Error::new(ErrorKind::Limit, "compact work"))?,
        )?;
        // Four deltas of up to five bytes are measured, encoded and scanned;
        // the remaining units cover rebasing and checkpoint publication.
        budget.work(f.source_map.len() as u64 * 64)?;
        // Each delta occupies at most five bytes before PCs are rebased.
        let source_bound = CompactSourceMap::planned_capacity(
            f.source_map.len(),
            f.source_map
                .len()
                .checked_mul(20)
                .ok_or_else(|| Error::new(ErrorKind::Limit, "source map construction size"))?,
        )?;
        // Rebase in a temporary vector, then share the immutable words with release builds.
        let build_bound = f
            .code
            .len()
            .checked_mul(20)
            .and_then(|n| n.checked_add(4 + CompactCode::HEADER_BYTES))
            .ok_or_else(|| Error::new(ErrorKind::Limit, "function word capacity"))?;
        budget.admit_capacity(retained, build_bound + source_bound)?;
        let (code, pcs) = CompactCode::from_ordinal(&f.code)?;
        super::compact::map_metadata_pcs(&mut f.regions, &mut f.source_map, |pc| {
            pcs.get(pc.index())
                .copied()
                .map(Pc)
                .ok_or_else(|| Error::new(ErrorKind::Index, "metadata ordinal PC"))
        })?;
        let source_map = CompactSourceMap::from_entries(&f.source_map)?;
        while let Some(used) = opcode_uses
            .get_mut(use_cursor)
            .filter(|used| used.function.index() == fi)
        {
            used.pc = Pc(pcs[used.pc.index()]);
            use_cursor += 1;
        }
        drop(pcs);
        instruction_bytes += code.capacity_bytes();
        retained = retained - f.code.capacity_bytes() + code.capacity_bytes();
        retained = retained - f.source_map.capacity_bytes() + source_map.capacity_bytes();
        drop(f.code);
        drop(f.source_map);
        functions.push(FunctionDef {
            module: f.module,
            name: f.name,
            kind: f.kind,
            signature: f.signature,
            context: f.context,
            captures: f.captures,
            register_count: f.register_count,
            bindings: f.bindings,
            classes: f.classes,
            descriptors: f.descriptors,
            code,
            regions: f.regions,
            source_map,
        });
    }
    let package = BytecodePackage {
        format_version: p.format_version,
        language_version: p.language_version,
        host_abi_version: p.host_abi_version,
        content_version: p.content_version,
        text_pool: p.text_pool,
        symbols: p.symbols,
        types: p.types,
        constants: p.constants,
        signatures: p.signatures,
        natives: p.natives,
        modules: p.modules,
        functions,
        capabilities: p.capabilities,
        sources: p.sources,
    };
    stats.instruction_bytes = instruction_bytes;
    // The layouts stay live during the final source-size measurement.
    let measured = super::codec::measure(
        &package,
        Limits {
            max_allocation_bytes: limits.max_allocation_bytes - stats.derived_capacity_bytes,
            ..limits
        },
    )?;
    stats.encoded_bytes = measured.0;
    stats.owned_capacity_bytes = measured.1 + stats.derived_capacity_bytes;
    stats.records = measured.2;
    stats.validation_work = budget.work;
    stats.validation_scratch_peak = original_peak
        .max(original_capacity + budget.peak)
        .saturating_sub(stats.owned_capacity_bytes);
    Ok(package)
}
#[derive(Clone, Copy)]
struct Budget {
    limits: Limits,
    work: u64,
    owned: usize,
    scratch: usize,
    peak: usize,
}
impl Budget {
    fn new(limits: Limits, owned: usize) -> Self {
        Self {
            limits,
            work: 0,
            owned,
            scratch: 0,
            peak: 0,
        }
    }
    fn work(&mut self, n: u64) -> Result<(), Error> {
        self.work = self
            .work
            .checked_add(n)
            .ok_or_else(|| Error::new(ErrorKind::Limit, "verification work overflow"))?;
        if self.work > self.limits.max_work {
            return Err(Error::new(ErrorKind::Limit, "verification work limit"));
        }
        Ok(())
    }
    fn text_equal(&mut self, a: &str, b: &str) -> Result<bool, Error> {
        self.work(a.len().max(b.len()) as u64 + 1)?;
        Ok(a == b)
    }
    fn admit_capacity(&mut self, owned: usize, temporary: usize) -> Result<(), Error> {
        let total = self.limits.allocation(
            owned
                .checked_add(self.scratch)
                .and_then(|bytes| bytes.checked_add(temporary)),
            "compact allocation",
        )?;
        self.peak = self.peak.max(total.saturating_sub(self.owned));
        Ok(())
    }
    fn vec<T>(&mut self, n: usize) -> Result<Vec<T>, Error> {
        self.work(n as u64)?;
        let bytes = n
            .checked_mul(std::mem::size_of::<T>())
            .ok_or_else(|| Error::new(ErrorKind::Limit, "scratch size"))?;
        self.limits.allocation(
            self.owned
                .checked_add(self.scratch)
                .and_then(|b| b.checked_add(bytes)),
            "validation scratch",
        )?;
        let mut v = Vec::new();
        v.try_reserve_exact(n)
            .map_err(|_| Error::new(ErrorKind::Allocation, "validation scratch"))?;
        let bytes = v.capacity() * std::mem::size_of::<T>();
        self.scratch = self
            .scratch
            .checked_add(bytes)
            .ok_or_else(|| Error::new(ErrorKind::Limit, "scratch overflow"))?;
        self.peak = self.peak.max(self.scratch);
        self.limits.allocation(
            self.owned.checked_add(self.scratch),
            "validation scratch capacity",
        )?;
        Ok(v)
    }
    fn release<T>(&mut self, v: Vec<T>) {
        let bytes = v.capacity() * std::mem::size_of::<T>();
        drop(v);
        self.scratch -= bytes;
    }
}
fn contains_text(items: &[String], text: &str, b: &mut Budget) -> Result<bool, Error> {
    b.work(items.len() as u64)?;
    for item in items {
        if b.text_equal(item, text)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn contains_symbol_text(
    p: &BytecodePackage<impl InstructionSequence, impl SourceMapSequence>,
    items: &[SymbolId],
    text: &str,
    b: &mut Budget,
) -> Result<bool, Error> {
    b.work(items.len() as u64)?;
    for item in items {
        if b.text_equal(&p.symbols[item.index()], text)? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn check(ok: bool, kind: ErrorKind, detail: &str) -> Result<(), Error> {
    if ok {
        Ok(())
    } else {
        Err(Error::new(kind, detail))
    }
}
fn get<'a, T>(table: &'a [T], id: u32, label: &str) -> Result<&'a T, Error> {
    table
        .get(id as usize)
        .ok_or_else(|| Error::new(ErrorKind::Index, label))
}
fn symbol(
    p: &BytecodePackage<impl InstructionSequence, impl SourceMapSequence>,
    id: SymbolId,
) -> Result<&str, Error> {
    Ok(get(&p.symbols, id.0, "symbol")?.as_str())
}
fn ty(
    p: &BytecodePackage<impl InstructionSequence, impl SourceMapSequence>,
    id: TypeId,
) -> Result<(), Error> {
    get(&p.types, id.0, "type")?;
    Ok(())
}
fn reg(
    f: &FunctionDef<impl InstructionSequence, impl SourceMapSequence>,
    r: Reg,
) -> Result<(), Error> {
    check(r.operand() < f.register_count, ErrorKind::Index, "register")
}
fn window(
    f: &FunctionDef<impl InstructionSequence, impl SourceMapSequence>,
    w: RegWindow,
) -> Result<(), Error> {
    check(
        w.start
            .operand()
            .checked_add(w.len)
            .is_some_and(|end| end <= f.register_count),
        ErrorKind::Window,
        "register window",
    )
}
fn unique_slice<T, K: Ord>(
    items: &[T],
    key: impl Fn(&T) -> K,
    b: &mut Budget,
    label: &str,
) -> Result<(), Error> {
    if items.len() <= 8 {
        for (index, item) in items.iter().enumerate().skip(1) {
            b.work(index as u64)?;
            let current = key(item);
            check(
                items[..index]
                    .iter()
                    .all(|previous| key(previous) != current),
                ErrorKind::Signature,
                label,
            )?;
        }
        return Ok(());
    }
    let sorted = sorted_keys(items.iter().map(key), 1, b)?;
    b.work(sorted.len() as u64)?;
    for pair in sorted.windows(2) {
        check(pair[0] != pair[1], ErrorKind::Signature, label)?;
    }
    b.release(sorted);
    Ok(())
}

/// Rust 1.96 BinaryHeap keeps the reserved Vec allocation: push sifts upward
/// through at most floor(log2(len)) parents, and into_sorted_vec compares at
/// most twice per downward level. Charge those bounds before each operation.
/// Keys are fixed-size scalars or borrowed strings with a byte-comparison bound.
fn sorted_keys<K: Ord>(
    keys: impl ExactSizeIterator<Item = K>,
    comparison_work: u64,
    b: &mut Budget,
) -> Result<Vec<K>, Error> {
    let mut heap = BinaryHeap::from(b.vec(keys.len())?);
    for key in keys {
        let height = (heap.len() + 1).ilog2() as u64;
        b.work((height + 1) * comparison_work)?;
        heap.push(key);
    }
    let height = heap.len().checked_ilog2().unwrap_or(0) as u64;
    let work = (heap.len() as u64)
        .checked_mul(2 * height + 1)
        .and_then(|work| work.checked_mul(comparison_work))
        .ok_or_else(|| Error::new(ErrorKind::Limit, "sort work overflow"))?;
    b.work(work)?;
    Ok(heap.into_sorted_vec())
}

fn validate_symbols(
    p: &BytecodePackage<impl InstructionSequence, impl SourceMapSequence>,
    b: &mut Budget,
) -> Result<(), Error> {
    let hashes = RandomState::new();
    validate_symbols_with_hash(p, b, |text| hashes.hash_one(text))
}

fn validate_symbols_with_hash(
    p: &BytecodePackage<impl InstructionSequence, impl SourceMapSequence>,
    b: &mut Budget,
    hash: impl Fn(&str) -> u64,
) -> Result<(), Error> {
    for s in &p.symbols {
        b.work(s.len() as u64 + 1)?;
        check(
            !s.is_empty() && !s.contains('\0'),
            ErrorKind::Encoding,
            "symbol text",
        )?;
    }
    // Hash bytes are charged once, before the iterator hashes any string.
    // Hashes only partition the sort: equal hashes always undergo exact byte
    // comparison, including a sorted fallback for an adversarial collision group.
    for s in &p.symbols {
        b.work(s.len() as u64 + 1)?;
    }
    let sorted = sorted_keys(
        p.symbols
            .iter()
            .enumerate()
            .map(|(i, s)| (hash(s), i as u32)),
        2,
        b,
    )?;
    b.work(2 * sorted.len() as u64)?;
    let mut start = 0;
    while start < sorted.len() {
        let mut end = start + 1;
        while end < sorted.len() && sorted[end].0 == sorted[start].0 {
            end += 1;
        }
        let group = &sorted[start..end];
        if group.len() > 1 {
            b.work(group.len() as u64)?;
            let comparison_work = group
                .iter()
                .map(|(_, i)| p.symbols[*i as usize].len() as u64 + 1)
                .max()
                .expect("nonempty collision group");
            let texts = sorted_keys(
                group.iter().map(|(_, i)| p.symbols[*i as usize].as_str()),
                comparison_work,
                b,
            )?;
            for pair in texts.windows(2) {
                check(
                    !b.text_equal(pair[0], pair[1])?,
                    ErrorKind::Encoding,
                    "duplicate interned symbol",
                )?;
            }
            b.release(texts);
        }
        start = end;
    }
    b.release(sorted);
    Ok(())
}
fn version(
    p: &BytecodePackage<impl InstructionSequence, impl SourceMapSequence>,
) -> Result<(), Error> {
    check(
        (p.format_version, p.language_version, p.host_abi_version)
            == (FORMAT_VERSION, LANGUAGE_VERSION, HOST_ABI_VERSION),
        ErrorKind::Version,
        "format/language/host ABI version",
    )
}

mod paged;
mod program;
use program::validate_program;

/// Resolve binding aliases iteratively before execution. No runtime object is
/// copied for an import, and malformed alias cycles cannot hang module loading.
fn module_bindings(
    p: &BytecodePackage<impl InstructionSequence, impl SourceMapSequence>,
    b: &mut Budget,
) -> Result<ModuleBindings, Error> {
    let mut offsets = b.vec::<u32>(p.modules.len() + 1)?;
    let mut count = 0u32;
    for module in &p.modules {
        offsets.push(count);
        count = count
            .checked_add(
                u32::try_from(module.globals.len() + module.imports.len())
                    .map_err(|_| Error::new(ErrorKind::Limit, "module binding count"))?,
            )
            .ok_or_else(|| Error::new(ErrorKind::Limit, "module binding count"))?;
    }
    offsets.push(count);
    enum Slot {
        Ready(GlobalBinding),
        Import(u32),
        Resolving,
    }
    let mut slots = b.vec(count as usize)?;
    let mut root_offset = 0u32;
    for module in &p.modules {
        for global in &module.globals {
            slots.push(Slot::Ready(GlobalBinding {
                offset: root_offset,
                ty: global.ty,
                mutable: global.mutable,
                imported: false,
            }));
            root_offset += 1;
        }
        for import in &module.imports {
            let target = get(&p.modules, import.module.0, "import module")?;
            b.work(target.exports.len() as u64 + 1)?;
            let export = target
                .exports
                .iter()
                .find(|e| e.name == import.export)
                .ok_or_else(|| Error::new(ErrorKind::Index, "import missing export"))?;
            slots.push(Slot::Import(
                offsets[import.module.index()] + export.global.0,
            ));
        }
    }
    let mut path = b.vec((count - root_offset) as usize)?;
    for source in 0..count {
        let mut at = source;
        let target = loop {
            match slots[at as usize] {
                Slot::Ready(binding) => break binding,
                Slot::Import(next) => {
                    b.work(1)?;
                    slots[at as usize] = Slot::Resolving;
                    path.push(at);
                    at = next;
                }
                Slot::Resolving => {
                    return Err(Error::new(
                        ErrorKind::Index,
                        "import binding cycle has no declaration",
                    ));
                }
            }
        };
        while let Some(at) = path.pop() {
            b.work(1)?;
            slots[at as usize] = Slot::Ready(GlobalBinding {
                imported: true,
                ..target
            });
        }
    }
    b.release(path);
    let mut resolved = b.vec(count as usize)?;
    resolved.extend(slots.iter().map(|slot| match slot {
        Slot::Ready(binding) => *binding,
        _ => unreachable!("all import paths resolved"),
    }));
    b.release(slots);
    Ok(ModuleBindings {
        offsets,
        values: resolved,
    })
}

mod functions;
use functions::validate_function;

mod control_flow;
pub(crate) use control_flow::unwind_target;
use control_flow::{validate_instruction, validate_regions};
fn located(
    p: &BytecodePackage<impl InstructionSequence, impl SourceMapSequence>,
    fi: usize,
    pc: usize,
    mut e: Error,
) -> Error {
    e.function = Some(FunctionId(fi as u32));
    e.pc = Some(Pc(pc as u32));
    // All callers reach this after the source map's strict PC order is checked.
    let map = &p.functions[fi].source_map;
    e.source = source_span(map, Pc(pc as u32));
    e
}

fn source_span(map: &impl SourceMapSequence, pc: Pc) -> Option<SourceSpan> {
    map.source_at(pc)
}

mod disassembly;
pub use disassembly::disassemble;
