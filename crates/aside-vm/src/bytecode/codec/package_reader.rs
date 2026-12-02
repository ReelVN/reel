//! Package envelope, shape scan and fallible materialization.
use super::*;

fn get_package(r: &mut Reader<'_>) -> Result<(RuntimePackage, usize), Error> {
    let mut package = RuntimePackage {
        text_pool: Wire::get(r)?,
        symbols: r.expected(r.counts[0])?,
        types: r.expected(r.counts[1])?,
        constants: r.expected(r.counts[2])?,
        signatures: r.expected(r.counts[3])?,
        natives: r.expected(r.counts[4])?,
        modules: r.expected(r.counts[5])?,
        functions: {
            get_code_store(r)?;
            let functions = r.expected(r.counts[6])?;
            if r.function_word != r.code_store.as_ref().expect("code store").words_len() {
                return Err(r.error(ErrorKind::Encoding, "unreferenced execution words"));
            }
            functions
        },
        capabilities: r.expected(r.counts[7])?,
        ..RuntimePackage::default()
    };
    let sources_start = r.pos;
    package.sources = r.expected(r.counts[8])?;
    Ok((package, r.pos - sources_start))
}

/// Complete allocation-bounded shape/index scan, then fallible materialization.
/// Semantic verification and runtime capability checks are explicit next steps.
pub fn decode(input: &[u8], limits: Limits) -> Result<RuntimePackage, Error> {
    decode_with_source_extent(input, limits).map(|(package, _)| package)
}

/// Decode and measure the original source section, including its count prefix.
pub(in crate::bytecode) fn decode_with_source_extent(
    input: &[u8],
    limits: Limits,
) -> Result<(RuntimePackage, usize), Error> {
    if input.len() > limits.max_bytes {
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
    if len as usize != input.len() {
        return Err(r.error(ErrorKind::Encoding, "declared total byte length"));
    }
    for i in 0..9 {
        r.counts[i] = u32::get(&mut r)?;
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
    let directory = (r.counts[5] as usize)
        .checked_mul(size_of::<u32>())
        .ok_or_else(|| r.error(ErrorKind::Limit, "module directory size"))?;
    if directory > limits.max_allocation_bytes {
        return Err(r.error(ErrorKind::Limit, "module directory allocation"));
    }
    r.globals
        .try_reserve_exact(r.counts[5] as usize)
        .map_err(|_| r.error(ErrorKind::Allocation, "module count directory"))?;
    r.charge(0, r.globals.capacity() * size_of::<u32>())?;
    let allocation_base = r.allocation;
    let _scan = get_package(&mut r)?;
    if r.pos != input.len() {
        return Err(r.error(ErrorKind::Encoding, "trailing bytes"));
    }
    // Reuse the count directory; materialization admits each unique payload.
    let scanned_work = r.work;
    r.pos = HEADER_BYTES;
    r.materialize = true;
    r.records = 0;
    r.allocation = allocation_base;
    r.work = scanned_work;
    r.globals.clear();
    r.function_word = 0;
    let (mut package, source_extent) = get_package(&mut r)?;
    if counts(&package)? != r.counts {
        return Err(r.error(ErrorKind::Encoding, "section count mismatch"));
    }
    package.format_version = format;
    package.language_version = language;
    package.host_abi_version = abi;
    package.content_version = content;
    Ok((package, source_extent))
}
