//! One independently readable range per script function.
use super::*;

/// Cross-function references needed to inspect a call graph without reading code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reference {
    /// A read or write to a module binding.
    Global(ModuleId, GlobalId),
    /// An explicit closure capture.
    Closure(FunctionId),
    /// A direct script call.
    Call(FunctionId),
}
pub(in crate::bytecode) fn references(
    items: &[Descriptor],
) -> impl Iterator<Item = Reference> + '_ {
    items.iter().filter_map(|d| {
        Some(match d {
            Descriptor::Global { module, global } => Reference::Global(*module, *global),
            Descriptor::Closure { function, .. } => Reference::Closure(*function),
            Descriptor::Call(CallDesc {
                target: CallTarget::Function(f),
                ..
            }) => Reference::Call(*f),
            _ => return None,
        })
    })
}

impl Wire for Reference {
    fn put(&self, w: &mut Writer) -> Result<(), Error> {
        match self {
            Self::Global(m, g) => {
                0u8.put(w)?;
                m.put(w)?;
                g.put(w)
            }
            Self::Closure(f) => {
                1u8.put(w)?;
                f.put(w)
            }
            Self::Call(f) => {
                2u8.put(w)?;
                f.put(w)
            }
        }
    }
    fn get(r: &mut Reader<'_>) -> Result<Self, Error> {
        match u8::get(r)? {
            0 => Ok(Self::Global(ModuleId::get(r)?, GlobalId(u32::get(r)?))),
            1 => Ok(Self::Closure(FunctionId::get(r)?)),
            2 => Ok(Self::Call(FunctionId::get(r)?)),
            _ => Err(r.error(ErrorKind::Encoding, "function reference")),
        }
    }
}

#[derive(Debug)]
pub(in crate::bytecode) struct Block {
    pub offset: u64,
    pub stored: u32,
    pub raw: u32,
    records: u32,
    pub words: u32,
    pub instructions: u32,
    pub descriptors: u32,
    pub refs: Vec<Reference>,
    digest: [u8; 32],
}

pub(super) fn seal(
    w: &mut Writer,
    start: usize,
    record_start: u64,
    words: u32,
    descriptors: &[Descriptor],
) -> Result<(), Error> {
    let records = (w.records - record_start) as u32;
    let refs = references(descriptors).count();
    w.capacity(refs, 0)?;
    let Some(bytes) = w.bytes.as_mut() else {
        return Ok(());
    };
    let data = &bytes[start..];
    let raw = data.len() as u32;
    let digest = blake3::hash(data);
    let compressed = if raw >= 64 {
        lz4_flex::block::compress(data)
    } else {
        Vec::new()
    };
    let encoded = if compressed.is_empty() || compressed.len() >= data.len() {
        data
    } else {
        &compressed
    };
    let offset = w.payload.len() as u64;
    let stored = encoded.len() as u32;
    w.payload.extend_from_slice(encoded);
    bytes.truncate(start);
    w.len = start;
    words.put(w)?;
    offset.put(w)?;
    stored.put(w)?;
    raw.put(w)?;
    records.put(w)?;
    w.write(digest.as_bytes())?;
    (refs as u32).put(w)?;
    for link in references(descriptors) {
        link.put(w)?;
    }
    Ok(())
}

impl Block {
    pub(super) fn read(r: &mut Reader<'_>, instructions: u32) -> Result<Self, Error> {
        let block = Self {
            offset: Wire::get(r)?,
            stored: Wire::get(r)?,
            raw: Wire::get(r)?,
            records: Wire::get(r)?,
            digest: r.take(32)?.try_into().unwrap(),
            words: r.code,
            instructions,
            descriptors: r.descriptors,
            refs: Wire::get(r)?,
        };
        r.charge(block.records, 0)?;
        if block.stored > block.raw
            || block.raw as usize > r.limits.max_bytes
            || block.raw < 8
            || block.words > (block.raw - 8) / 4
            || block.instructions > block.words
            || block.refs.len() > block.descriptors as usize
        {
            return Err(r.error(ErrorKind::Encoding, "function block lengths"));
        }
        Ok(block)
    }

    pub(in crate::bytecode) fn decode(
        &self,
        bytes: &[u8],
        counts: [u32; 9],
        f: &RuntimeFunction,
        limits: Limits,
    ) -> Result<(CompactCode, Vec<Descriptor>, usize), Error> {
        if bytes.len() != self.stored as usize {
            return Err(Error::new(ErrorKind::Truncated, "function block"));
        }
        let inflated;
        let data = if self.stored < self.raw {
            limits.allocation(Some(self.raw as usize), "function block")?;
            inflated = lz4_flex::block::decompress(bytes, self.raw as usize)
                .map_err(|_| Error::new(ErrorKind::Encoding, "function LZ4 data"))?;
            inflated.as_slice()
        } else {
            bytes
        };
        if data.len() != self.raw as usize || blake3::hash(data).as_bytes() != &self.digest {
            return Err(Error::new(ErrorKind::Encoding, "function block digest"));
        }
        let mut r = Reader::new(
            data,
            Limits {
                max_records: self.records,
                ..limits
            },
        );
        r.counts = counts;
        r.registers = f.register_count;
        r.bindings = f.bindings.len() as u32;
        r.captures = f.captures.len() as u32;
        r.descriptors = self.descriptors;
        r.code = self.instructions;
        r.regions = f.regions.len() as u32;
        let descriptors = r.expected::<Descriptor>(self.descriptors)?;
        let code = get_code(&mut r)?;
        if r.pos != data.len()
            || r.records != self.records
            || r.code != self.words
            || !references(&descriptors).eq(self.refs.iter().copied())
        {
            return Err(r.error(ErrorKind::Encoding, "function index mismatch"));
        }
        Ok((code, descriptors, r.allocation))
    }
}
