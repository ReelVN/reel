//! Read the package envelope and decode each section once.
use super::*;

fn get_package(r: &mut Reader<'_>) -> Result<RuntimePackage, Error> {
    Ok(RuntimePackage {
        text_pool: Wire::get(r)?,
        symbols: r.expected(r.counts[0])?,
        types: r.expected(r.counts[1])?,
        constants: r.expected(r.counts[2])?,
        signatures: r.expected(r.counts[3])?,
        natives: r.expected(r.counts[4])?,
        modules: r.expected(r.counts[5])?,
        functions: r.expected(r.counts[6])?,
        capabilities: r.expected(r.counts[7])?,
        sources: r.expected(r.counts[8])?,
        ..RuntimePackage::default()
    })
}

pub(in crate::bytecode) fn decode_all(input: &[u8], limits: Limits) -> Result<Directory, Error> {
    let mut dir = directory(input, input.len(), limits)?;
    let mut capacity = dir.allocation;
    for (f, block) in dir.package.functions.iter_mut().zip(&dir.blocks) {
        let start = block.offset as usize;
        let (code, descriptors, bytes) = block.decode(
            &input[start..start + block.stored as usize],
            dir.counts,
            f,
            Limits {
                max_allocation_bytes: limits.max_allocation_bytes - capacity,
                ..limits
            },
        )?;
        f.descriptors = descriptors;
        f.code = code;
        capacity += bytes;
    }
    Ok(dir)
}

pub(in crate::bytecode) struct Directory {
    pub package: RuntimePackage,
    pub blocks: Vec<Block>,
    pub counts: [u32; 9],
    pub members: Vec<SymbolId>,
    pub ops: Vec<super::super::verify::OpcodeUse>,
    pub writes: bool,
    pub shares: Vec<bool>,
    allocation: usize,
    pub records: u32,
}

impl Directory {
    pub fn table_bytes(&self) -> usize {
        self.blocks.capacity() * size_of::<Block>()
            + self.members.capacity() * size_of::<SymbolId>()
            + self.ops.capacity() * size_of::<super::super::verify::OpcodeUse>()
            + self
                .blocks
                .iter()
                .map(|b| b.refs.capacity() * size_of::<Reference>())
                .sum::<usize>()
    }

    pub fn scratch(&self) -> usize {
        let largest = self
            .blocks
            .iter()
            .filter(|b| b.stored != b.raw)
            .map(|b| b.raw as usize)
            .max()
            .unwrap_or_default();
        self.table_bytes() + self.shares.capacity() + largest
    }
}

pub(in crate::bytecode) fn directory(
    input: &[u8],
    total: usize,
    limits: Limits,
) -> Result<Directory, Error> {
    if total > limits.max_bytes {
        return Err(Error::new(ErrorKind::Limit, "input bytes"));
    }
    let mut r = Reader::new(input, limits);
    if r.take(8)? != MAGIC {
        return Err(r.error(ErrorKind::Encoding, "magic"));
    }
    let format = u32::get(&mut r)?;
    let language = u32::get(&mut r)?;
    let abi = u32::get(&mut r)?;
    let content = u64::get(&mut r)?;
    let len = u32::get(&mut r)?;
    if (format, language, abi) != (FORMAT_VERSION, LANGUAGE_VERSION, HOST_ABI_VERSION) {
        return Err(r.error(ErrorKind::Version, "unsupported package/language/host ABI"));
    }
    if len as usize != total {
        return Err(r.error(ErrorKind::Encoding, "declared total byte length"));
    }
    for i in 0..9 {
        r.counts[i] = u32::get(&mut r)?;
    }
    let prefix = u32::get(&mut r)? as usize;
    if prefix > input.len()
        || (prefix != input.len() && total != input.len())
        || prefix < HEADER_BYTES
    {
        return Err(r.error(ErrorKind::Encoding, "bytecode directory length"));
    }
    let records = r
        .counts
        .iter()
        .try_fold(0u32, |a, b| a.checked_add(*b))
        .ok_or_else(|| r.error(ErrorKind::Limit, "section count overflow"))?;
    if records > limits.max_records {
        return Err(r.error(ErrorKind::Limit, "section counts"));
    }
    if records as usize > input.len() - HEADER_BYTES {
        return Err(r.error(ErrorKind::Truncated, "section counts exceed input"));
    }
    let n = r.counts[6] as usize;
    r.charge(
        0,
        n.checked_mul(size_of::<Block>())
            .ok_or_else(|| r.error(ErrorKind::Limit, "function index"))?,
    )?;
    r.blocks
        .try_reserve_exact(n)
        .map_err(|_| r.error(ErrorKind::Allocation, "function index"))?;
    let mut package = get_package(&mut r)?;
    let writes = bool::get(&mut r)?;
    let members = Vec::<SymbolId>::get(&mut r)?;
    let count = u32::get(&mut r)? as usize;
    if count > INSTRUCTION_SPECS.len() {
        return Err(r.error(ErrorKind::Opcode, "opcode directory"));
    }
    r.charge(0, count * size_of::<super::super::verify::OpcodeUse>() + n)?;
    let mut ops = Vec::with_capacity(count);
    for _ in 0..count {
        let opcode = u16::get(&mut r)?;
        let function = FunctionId::get(&mut r)?;
        let pc = Pc(u32::get(&mut r)?);
        if instruction_spec(opcode).is_none() || pc.0 >= r.blocks[function.index()].words {
            return Err(r.error(ErrorKind::Opcode, "opcode use"));
        }
        ops.push(super::super::verify::OpcodeUse {
            opcode,
            function,
            pc,
        });
    }
    let shares = (0..n)
        .map(|_| bool::get(&mut r))
        .collect::<Result<_, _>>()?;
    let mut end = prefix as u64;
    let mut expanded = prefix as u64;
    for (block, f) in r.blocks.iter_mut().zip(&package.functions) {
        if block.offset != end - prefix as u64 {
            return Err(Error::new(ErrorKind::Encoding, "function block offset"));
        }
        if matches!(f.kind, FunctionKind::Native(_)) && (block.words != 0 || block.descriptors != 0)
        {
            return Err(Error::new(ErrorKind::Signature, "native entry has code"));
        }
        block.offset = end;
        end += u64::from(block.stored);
        expanded += u64::from(block.raw);
    }
    if r.pos != prefix || end != total as u64 {
        return Err(r.error(ErrorKind::Encoding, "function ranges do not cover bytecode"));
    }
    if expanded > limits.max_work {
        return Err(r.error(ErrorKind::Limit, "function decode work"));
    }
    package.format_version = format;
    package.language_version = language;
    package.host_abi_version = abi;
    package.content_version = content;
    Ok(Directory {
        package,
        counts: r.counts,
        blocks: r.blocks,
        members,
        ops,
        writes,
        shares,
        allocation: r.allocation,
        records: r.records,
    })
}
