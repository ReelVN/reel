use super::{BytecodePackage, Const, Error, ErrorKind, ParameterDefault, TextPoolDescriptor};
use std::{
    io,
    sync::{Arc, Mutex},
};

/// An admitted, immutable source. Return the exact range or signal WouldBlock to retry.
pub type ReadAt = dyn Fn(u64, usize) -> io::Result<Vec<u8>> + Send + Sync;
// Story code alternates dialogue with short literals from distant modules.
// Keep the 128 KiB budget spread over more independently reusable pages.
const PAGE: usize = 2 * 1024;
const SLOTS: usize = 64;

struct Pages {
    read: Box<ReadAt>,
    recent: [(usize, Box<[u8]>); SLOTS],
}

/// Raw UTF-8 source with a bounded LRU shared by clones of one program.
#[derive(Clone)]
pub struct TextPool {
    descriptor: TextPoolDescriptor,
    pages: Arc<Mutex<Pages>>,
}

impl std::fmt::Debug for TextPool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.descriptor.fmt(f)
    }
}

impl TextPool {
    /// Bind the identity from the archive index and a reader relative to the pool.
    pub fn new(
        descriptor: TextPoolDescriptor,
        read: impl Fn(u64, usize) -> io::Result<Vec<u8>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            descriptor,
            pages: Arc::new(Mutex::new(Pages {
                read: Box::new(read),
                recent: std::array::from_fn(|_| (usize::MAX, Box::default())),
            })),
        }
    }

    pub(crate) fn descriptor(&self) -> TextPoolDescriptor {
        self.descriptor
    }

    pub(crate) fn capacity_bytes(&self) -> usize {
        (SLOTS * PAGE).min(self.descriptor.byte_len as usize)
            + std::mem::size_of::<Mutex<Pages>>()
            + 2 * std::mem::size_of::<usize>()
    }

    pub(crate) fn text(&self, offset: u32, len: u32) -> io::Result<String> {
        let pages = &mut *self.pages.lock().unwrap();
        let mut bytes;
        if len as usize > PAGE {
            bytes = (pages.read)(offset.into(), len as usize)?;
        } else {
            bytes = Vec::with_capacity(len as usize);
            let mut pos = offset as usize;
            while bytes.len() < len as usize {
                let base = pos / PAGE * PAGE;
                if let Some(i) = pages.recent.iter().position(|(start, _)| *start == base) {
                    pages.recent[..=i].rotate_right(1);
                } else {
                    let n = PAGE.min(self.descriptor.byte_len as usize - base);
                    let data = (pages.read)(base as u64, n)?;
                    pages.recent[SLOTS - 1] = (base, data.into_boxed_slice());
                    pages.recent.rotate_right(1);
                }
                let n = (len as usize - bytes.len()).min(PAGE - pos % PAGE);
                bytes.extend_from_slice(&pages.recent[0].1[pos - base..pos - base + n]);
                pos += n;
            }
        }
        String::from_utf8(bytes).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid UTF-8 in text constant")
        })
    }
}

impl<C, S> BytecodePackage<C, S> {
    /// Constant slots reserved for native ABI defaults.
    pub fn native_defaults(&self) -> impl Iterator<Item = usize> + '_ {
        self.natives
            .iter()
            .flat_map(|n| &self.signatures[n.signature.index()].parameters)
            .filter_map(|p| match p.default {
                Some(ParameterDefault::Constant(id)) => Some(id.index()),
                _ => None,
            })
    }
}

/// Move executable strings to a raw pool. Native defaults are part of the host ABI.
pub fn externalize_text(
    package: &mut BytecodePackage<impl super::InstructionSequence, impl super::SourceMapSequence>,
) -> Result<Vec<u8>, Error> {
    if package.text_pool.is_some()
        || package
            .constants
            .iter()
            .any(|c| matches!(c, Const::Text { .. }))
    {
        return Err(Error::new(
            ErrorKind::Encoding,
            "package already uses an external text pool",
        ));
    }
    let inline = hashbrown::HashSet::<_>::from_iter(package.native_defaults());
    let mut bytes = Vec::new();
    // A module can reuse literals first seen in distant story functions.
    // Pack startup loads together, preserving constant IDs and storing each string once.
    let startup = package
        .modules
        .iter()
        .filter_map(|module| module.initializer)
        .filter_map(|id| package.functions.get(id.index()))
        .flat_map(|init| {
            let loads = init
                .code
                .iter()
                .filter(|op| op.opcode == super::Opcode::LoadConst as u16)
                .map(|op| op.operands[1] as usize);
            let literals = init.descriptors.iter().filter_map(|desc| match desc {
                super::Descriptor::Literal { keys, values, .. } => Some(keys.iter().chain(values)),
                _ => None,
            });
            loads.chain(literals.flatten().map(|id| id.index()))
        });
    for i in startup.chain(0..package.constants.len()) {
        if let Some(constant) = package.constants.get_mut(i)
            && let Const::Utf8(text) = constant
            && !inline.contains(&i)
        {
            let offset = bytes.len() as u32;
            let len = u32::try_from(text.len())
                .ok()
                .filter(|n| offset.checked_add(*n).is_some())
                .ok_or_else(|| Error::new(ErrorKind::Limit, "text pool exceeds u32"))?;
            bytes.extend_from_slice(text.as_bytes());
            *constant = Const::Text { offset, len };
        }
    }
    package.text_pool = Some(TextPoolDescriptor {
        byte_len: bytes.len() as u32,
        digest: *blake3::hash(&bytes).as_bytes(),
    });
    Ok(bytes)
}
