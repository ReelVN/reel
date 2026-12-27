use super::{
    CodePackage, EffectProducts, Error, ErrorKind, Limits, Metadata, distribution::Distribution,
    require,
};
use crate::archive::VolumeId;
use aside_vm::bytecode as bc;
use std::borrow::Cow;
use std::io::{self, Read, Seek, SeekFrom};

pub const MAGIC: &[u8; 8] = b"REELASB\0";
/// ASB container major version, independent of the engine release.
pub const VERSION: u16 = 1;
const MINOR: u16 = 0;
pub const HEADER_LEN: usize = 72 + crate::distribution::GAME_ID_BYTES;
pub const INDEX_ENTRY_LEN: usize = 56;
const BYTECODE: u32 = 1;
const METADATA: u32 = 2;
const DISTRIBUTION: u32 = 3;
const EFFECTS: u32 = 4;
const REQUIRED: u32 = 1;

/// Write the ASB startup directory followed by individually addressed B01 bodies.
/// Reuses the serialization's verified program for metadata validation.
pub fn encode(
    encoded: &bc::EncodedProgram,
    metadata: &Metadata,
    distribution: Option<&Distribution>,
    effects: &EffectProducts,
    limits: Limits,
) -> Result<Vec<u8>, Error> {
    let bytecode = encoded.directory();
    let bodies = &encoded.as_bytes()[bytecode.len()..];
    require(
        encoded.as_bytes().len() <= limits.bytecode.max_bytes,
        ErrorKind::Limit,
        "B01 byte budget exceeded",
    )?;
    metadata.validate(encoded.program())?;
    effects.validate(encoded.program(), limits)?;
    let effect_bytes = if effects.is_empty() {
        Vec::new()
    } else {
        effects.encode(limits)?
    };
    let metadata = section_bytes(metadata, limits)?;
    let volumes = distribution.map_or(&[][..], |d| d.volumes.as_slice());
    let game_id = distribution.map_or("", |d| d.game_id.as_str());
    let distribution = distribution
        .map(|distribution| {
            distribution
                .validate()
                .map_err(|e| Error::new(ErrorKind::Metadata, e.to_string()))?;
            section_bytes(distribution, limits)
        })
        .transpose()?;
    let distribution_bytes = distribution.as_deref().unwrap_or_default();
    let sections = [
        (METADATA, metadata.as_slice()),
        (DISTRIBUTION, distribution_bytes),
        (EFFECTS, effect_bytes.as_slice()),
        (BYTECODE, bytecode),
    ]
    .into_iter()
    .filter(|(_, bytes)| !bytes.is_empty());
    let section_count = sections.clone().count();
    require(
        limits.max_sections >= section_count,
        ErrorKind::Limit,
        "section count budget exceeded",
    )?;
    let records = volumes.as_flattened();
    require(
        records.len() <= limits.max_metadata_bytes,
        ErrorKind::Limit,
        "volume table too large",
    )?;
    let index_len = records.len() + section_count * INDEX_ENTRY_LEN;
    let total = sections
        .clone()
        .try_fold(
            HEADER_LEN + index_len + bodies.len(),
            |offset, (_, bytes)| offset.checked_add(bytes.len()),
        )
        .ok_or_else(|| Error::new(ErrorKind::Limit, "container size overflow"))?;
    require(
        total <= limits.max_file_bytes,
        ErrorKind::Limit,
        "container byte budget exceeded",
    )?;
    let mut out = Vec::new();
    out.try_reserve_exact(total)
        .map_err(|e| Error::new(ErrorKind::Limit, e.to_string()))?;
    out.resize(HEADER_LEN, 0);
    out.extend_from_slice(records);
    let mut offset = HEADER_LEN + index_len;
    for (kind, bytes) in sections.clone() {
        index_entry(&mut out, kind, offset, bytes.len(), blake3::hash(bytes));
        offset += bytes.len();
    }
    out[..8].copy_from_slice(MAGIC);
    out[8..10].copy_from_slice(&VERSION.to_le_bytes());
    out[10..12].copy_from_slice(&MINOR.to_le_bytes());
    out[12..16].copy_from_slice(&(volumes.len() as u32).to_le_bytes());
    out[16..24].copy_from_slice(&(total as u64).to_le_bytes());
    out[24..32].copy_from_slice(&(HEADER_LEN as u64).to_le_bytes());
    out[32..40].copy_from_slice(&(index_len as u64).to_le_bytes());
    out[72..72 + game_id.len()].copy_from_slice(game_id.as_bytes());
    let index_hash = blake3::hash(&out[72..]);
    out[40..72].copy_from_slice(index_hash.as_bytes());
    for (_, bytes) in sections {
        out.extend_from_slice(bytes);
    }
    out.extend_from_slice(bodies);
    Ok(out)
}

fn section_bytes(value: &impl serde::Serialize, limits: Limits) -> Result<Vec<u8>, Error> {
    let bytes =
        postcard::to_allocvec(value).map_err(|e| Error::new(ErrorKind::Metadata, e.to_string()))?;
    require(
        bytes.len() <= limits.max_metadata_bytes,
        ErrorKind::Limit,
        "metadata byte limit exceeded",
    )?;
    Ok(bytes)
}

fn index_entry(out: &mut Vec<u8>, kind: u32, offset: usize, length: usize, hash: blake3::Hash) {
    out.extend_from_slice(&kind.to_le_bytes());
    out.extend_from_slice(&REQUIRED.to_le_bytes());
    out.extend_from_slice(&(offset as u64).to_le_bytes());
    out.extend_from_slice(&(length as u64).to_le_bytes());
    out.extend_from_slice(hash.as_bytes());
}

/// Bounded static validation only. Unknown optional sections are hash-checked
/// and ignored; they cannot affect entry, linking, or host authorization.
pub fn decode(input: &[u8], limits: Limits) -> Result<CodePackage, Error> {
    decode_bytes(input, input.len(), limits, None)
}

/// Admit the startup bytes. The reader addresses the entire ASB, including its header.
pub fn decode_directory(
    prefix: &[u8],
    total: usize,
    limits: Limits,
    read: impl Fn(u64, usize) -> io::Result<Vec<u8>> + Send + Sync + 'static,
) -> Result<CodePackage, Error> {
    decode_bytes(prefix, total, limits, Some(Box::new(read)))
}

fn decode_bytes(
    input: &[u8],
    total: usize,
    limits: Limits,
    read: Option<Box<bc::ReadAt>>,
) -> Result<CodePackage, Error> {
    let index = parse_header(input, total, limits)?;
    let bytes = input
        .get(index.clone())
        .ok_or_else(|| Error::new(ErrorKind::Encoding, "truncated index"))?;
    let directory = parse_index(input, bytes, index, total, limits)?;
    let end = directory.sections.last().unwrap().range.end;
    require(
        read.is_none() || input.len() == end,
        ErrorKind::Encoding,
        "ASB startup length",
    )?;
    decode_sections(
        directory,
        limits,
        |section| Ok(Cow::Borrowed(&input[section.range.clone()])),
        |section, bytes| {
            let start = section.range.start;
            if let Some(read) = read {
                bc::VerifiedProgram::decode_directory(
                    bytes,
                    total - start,
                    limits.bytecode,
                    move |at, len| read(start as u64 + at, len),
                )
            } else {
                bc::VerifiedProgram::decode(&input[start..], limits.bytecode)
            }
        },
    )
}

/// Take ownership of the admitted file so subsequent reads keep its identity.
pub fn decode_reader(
    mut reader: impl Read + Seek + Send + 'static,
    limits: Limits,
) -> io::Result<CodePackage> {
    let (total, directory) = read_index(&mut reader, limits)?;
    let file = std::sync::Arc::new(std::sync::Mutex::new(reader));
    let body = file.clone();
    decode_sections(
        directory,
        limits,
        |section| {
            read_range(&mut *file.lock().unwrap(), section.range.clone())
                .map(Cow::Owned)
                .map_err(|error| Error::new(ErrorKind::Encoding, error.to_string()))
        },
        |section, bytes| {
            let start = section.range.start;
            bc::VerifiedProgram::decode_directory(
                bytes,
                total - start,
                limits.bytecode,
                move |at, len| {
                    let offset = start + at as usize;
                    read_range(&mut *body.lock().unwrap(), offset..offset + len)
                },
            )
        },
    )
    .map_err(io::Error::other)
}

struct Directory {
    sections: Vec<Section>,
    game_id: String,
    volumes: Vec<VolumeId>,
}

fn decode_sections<'a>(
    mut directory: Directory,
    limits: Limits,
    mut read: impl FnMut(&Section) -> Result<Cow<'a, [u8]>, Error>,
    code: impl FnOnce(&Section, &[u8]) -> Result<bc::VerifiedProgram, bc::Error>,
) -> Result<CodePackage, Error> {
    let bytecode = directory.sections.pop().unwrap();
    let mut metadata: Option<Metadata> = None;
    let mut distribution = None;
    let mut effects = EffectProducts::default();
    for section in &directory.sections {
        let bytes = read(section)?;
        check_digest(&bytes, &section.digest)?;
        match section.kind {
            METADATA => metadata = Some(unpack(&bytes)?),
            DISTRIBUTION => {
                distribution = Some(decode_distribution(
                    &bytes,
                    std::mem::take(&mut directory.game_id),
                    std::mem::take(&mut directory.volumes),
                )?)
            }
            EFFECTS => effects = EffectProducts::decode(&bytes, limits)?,
            _ => (),
        }
    }
    let bytes = read(&bytecode)?;
    check_digest(&bytes, &bytecode.digest)?;
    let program =
        code(&bytecode, &bytes).map_err(|e| Error::new(ErrorKind::Bytecode, e.to_string()))?;
    let metadata = metadata.expect("required metadata");
    metadata.validate(&program)?;
    effects.validate(&program, limits)?;
    Ok(CodePackage {
        metadata,
        distribution,
        effects,
        program,
    })
}

/// Read only the embedded distribution, without decoding bytecode or reading resources.
pub fn read_distribution(
    reader: &mut (impl Read + Seek),
    limits: Limits,
) -> io::Result<Option<Distribution>> {
    let (_, directory) = read_index(reader, limits)?;
    let Some(section) = directory
        .sections
        .iter()
        .find(|section| section.kind == DISTRIBUTION)
    else {
        return Ok(None);
    };
    let bytes = read_range(reader, section.range.clone())?;
    check_digest(&bytes, &section.digest).map_err(io::Error::other)?;
    decode_distribution(&bytes, directory.game_id, directory.volumes)
        .map(Some)
        .map_err(io::Error::other)
}

fn read_index(reader: &mut (impl Read + Seek), limits: Limits) -> io::Result<(usize, Directory)> {
    let total = usize::try_from(reader.seek(SeekFrom::End(0))?).map_err(io::Error::other)?;
    reader.seek(SeekFrom::Start(0))?;
    let mut header = [0; HEADER_LEN];
    reader.read_exact(&mut header)?;
    let index_range = parse_header(&header, total, limits).map_err(io::Error::other)?;
    let index = read_range(reader, index_range.clone())?;
    parse_index(&header, &index, index_range, total, limits)
        .map(|directory| (total, directory))
        .map_err(io::Error::other)
}

fn read_range(
    reader: &mut (impl Read + Seek),
    range: std::ops::Range<usize>,
) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(range.len())
        .map_err(io::Error::other)?;
    reader.seek(SeekFrom::Start(range.start as u64))?;
    reader.take(range.len() as u64).read_to_end(&mut bytes)?;
    if bytes.len() != range.len() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(bytes)
}

struct Section {
    kind: u32,
    range: std::ops::Range<usize>,
    digest: [u8; 32],
}

fn parse_header(
    input: &[u8],
    total: usize,
    limits: Limits,
) -> Result<std::ops::Range<usize>, Error> {
    use ErrorKind::{Encoding, Limit, Version};
    require(
        total <= limits.max_file_bytes,
        Limit,
        "container byte budget exceeded",
    )?;
    require(input.len() >= HEADER_LEN, Encoding, "truncated ASB header")?;
    require(&input[..8] == MAGIC, Encoding, "invalid ASB magic")?;
    require(
        input[8..10] == VERSION.to_le_bytes() && input[10..12] == MINOR.to_le_bytes(),
        Version,
        "unsupported ASB version",
    )?;
    require(
        u64_at(input, 16) == total as u64,
        Encoding,
        "total length mismatch",
    )?;
    let index = range(u64_at(input, 24), u64_at(input, 32), total)?;
    let ids = u64::from(u32_at(input, 12)) * size_of::<VolumeId>() as u64;
    require(
        ids <= limits.max_metadata_bytes as u64,
        Limit,
        "volume table too large",
    )?;
    require(
        index.start == HEADER_LEN && ids < index.len() as u64,
        Encoding,
        "invalid index range",
    )?;
    let section_bytes = index.len() - ids as usize;
    require(
        section_bytes.is_multiple_of(INDEX_ENTRY_LEN),
        Encoding,
        "invalid index alignment",
    )?;
    let count = section_bytes / INDEX_ENTRY_LEN;
    require(
        count <= limits.max_sections,
        Limit,
        "section count budget exceeded",
    )?;
    Ok(index)
}

fn parse_index(
    header: &[u8],
    bytes: &[u8],
    index: std::ops::Range<usize>,
    total: usize,
    limits: Limits,
) -> Result<Directory, Error> {
    use ErrorKind::{Encoding, Integrity, Limit, Version};
    require(
        blake3::Hasher::new()
            .update(&header[72..HEADER_LEN])
            .update(bytes)
            .finalize()
            .as_bytes()
            == &header[40..72],
        Integrity,
        "index digest mismatch",
    )?;
    let (ids, bytes) = bytes.split_at(u32_at(header, 12) as usize * size_of::<VolumeId>());
    let count = bytes.len() / INDEX_ENTRY_LEN;
    let mut sections: Vec<Section> = Vec::new();
    sections
        .try_reserve_exact(count)
        .map_err(|e| Error::new(Limit, e.to_string()))?;
    let mut kinds = std::collections::BTreeSet::new();
    for entry in bytes.as_chunks::<INDEX_ENTRY_LEN>().0 {
        let kind = u32_at(entry, 0);
        let flags = u32_at(entry, 4);
        require(kinds.insert(kind), Encoding, "duplicate section kind")?;
        require(flags & !REQUIRED == 0, Version, "unknown section flags")?;
        if matches!(kind, BYTECODE | METADATA | DISTRIBUTION | EFFECTS) {
            require(flags == REQUIRED, Encoding, "core section must be required")?;
        } else {
            require(flags == 0, Version, "unknown required section")?;
        }
        let section = range(u64_at(entry, 8), u64_at(entry, 16), total)?;
        require(!section.is_empty(), Encoding, "empty section")?;
        if kind == BYTECODE {
            require(
                total - section.start <= limits.bytecode.max_bytes,
                Limit,
                "B01 byte budget exceeded",
            )?;
        } else if matches!(kind, METADATA | DISTRIBUTION | EFFECTS) {
            require(
                section.len() <= limits.max_metadata_bytes,
                Limit,
                "metadata byte budget exceeded",
            )?;
        }
        sections.push(Section {
            kind,
            range: section,
            digest: entry[24..56].try_into().unwrap(),
        });
    }
    require(kinds.contains(&BYTECODE), Encoding, "missing B01 section")?;
    require(
        kinds.contains(&METADATA),
        Encoding,
        "missing metadata section",
    )?;
    require(
        ids.is_empty() || kinds.contains(&DISTRIBUTION),
        Encoding,
        "orphan volume records",
    )?;
    sections.sort_unstable_by_key(|section| section.range.start);
    let mut end = index.end;
    for section in &sections {
        require(section.range.start >= end, Encoding, "overlapping sections")?;
        end = section.range.end;
    }
    require(
        sections.last().unwrap().kind == BYTECODE,
        Encoding,
        "B01 must end the directory",
    )?;
    Ok(Directory {
        game_id: std::str::from_utf8(&header[72..HEADER_LEN])
            .map_err(|_| Error::new(Encoding, "invalid ASB game_id"))?
            .trim_end_matches('\0')
            .to_owned(),
        sections,
        volumes: ids.as_chunks::<41>().0.to_vec(),
    })
}

fn check_digest(bytes: &[u8], digest: &[u8; 32]) -> Result<(), Error> {
    require(
        blake3::hash(bytes).as_bytes() == digest,
        ErrorKind::Integrity,
        "section digest mismatch",
    )
}

fn unpack<T: serde::de::DeserializeOwned>(bytes: &[u8]) -> Result<T, Error> {
    let (value, rest) = postcard::take_from_bytes(bytes)
        .map_err(|e| Error::new(ErrorKind::Metadata, e.to_string()))?;
    require(
        rest.is_empty(),
        ErrorKind::Metadata,
        "trailing section data",
    )?;
    Ok(value)
}

fn decode_distribution(
    bytes: &[u8],
    game_id: String,
    volumes: Vec<VolumeId>,
) -> Result<Distribution, Error> {
    let mut distribution: Distribution = unpack(bytes)?;
    distribution.game_id = game_id;
    distribution.volumes = volumes;
    distribution
        .validate()
        .map_err(|e| Error::new(ErrorKind::Metadata, e.to_string()))?;
    Ok(distribution)
}
fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
fn u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}
fn range(offset: u64, len: u64, total: usize) -> Result<std::ops::Range<usize>, Error> {
    let end = offset
        .checked_add(len)
        .ok_or_else(|| Error::new(ErrorKind::Encoding, "offset/length overflow"))?;
    require(
        end <= total as u64,
        ErrorKind::Encoding,
        "section/index out of bounds",
    )?;
    let start = usize::try_from(offset)
        .map_err(|_| Error::new(ErrorKind::Encoding, "offset does not fit usize"))?;
    let end = usize::try_from(end)
        .map_err(|_| Error::new(ErrorKind::Encoding, "end does not fit usize"))?;
    Ok(start..end)
}
