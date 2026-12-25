//! File-backed program admission. Only cross-function facts are resident.
use super::*;
use crate::bytecode::codec::{self, Block};
use std::io;

pub(super) struct Functions {
    pub blocks: Vec<Block>,
    read: Box<ReadAt>,
    counts: [u32; 9],
}
impl std::fmt::Debug for Functions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Functions")
            .field("count", &self.blocks.len())
            .finish()
    }
}

impl VerifiedProgram {
    /// Admit a B02 prefix. Reads are relative to byte zero of the same B02 image.
    pub fn decode_directory(
        prefix: &[u8],
        total: usize,
        limits: Limits,
        read: impl Fn(u64, usize) -> io::Result<Vec<u8>> + Send + Sync + 'static,
    ) -> Result<Self, Error> {
        let dir = codec::directory(prefix, total, limits)?;
        let (mut stats, mut layouts) = validate_program(&dir.package, limits, true)?;
        let extra = dir.table_bytes();
        for (&share, mode) in dir.shares.iter().zip(&mut layouts.parameter_modes) {
            if share && *mode != ParameterMode::Share {
                return Err(Error::new(
                    ErrorKind::Signature,
                    "invalid parameter sharing",
                ));
            }
            if !share && *mode == ParameterMode::Share {
                *mode = ParameterMode::Copy;
            }
        }
        check(
            dir.members.windows(2).all(|p| p[0] < p[1]),
            ErrorKind::Index,
            "member index order",
        )?;
        stats.encoded_bytes = total;
        stats.records = dir.records as u64;
        // Empty directory headers share Arc's static empty word slice.
        stats.owned_capacity_bytes -= stats.instruction_bytes;
        stats.instruction_bytes = 0;
        stats.owned_capacity_bytes += extra;
        stats.derived_capacity_bytes += extra;
        layouts.opcode_uses = dir.ops;
        layouts.member_symbols = dir.members;
        layouts.writes_linked_globals = dir.writes;
        let functions = Functions {
            blocks: dir.blocks,
            counts: dir.counts,
            read: Box::new(read),
        };
        publish(dir.package, stats, layouts, limits, Some(functions))
    }

    /// True when executable words and descriptors must be loaded by the VM.
    pub fn is_paged(&self) -> bool {
        self.0.external.is_some()
    }

    /// Inspect the cross-function graph in descriptor order without loading code.
    pub fn references(&self, id: FunctionId) -> impl Iterator<Item = Reference> + '_ {
        self.0
            .external
            .iter()
            .flat_map(move |d| d.blocks[id.index()].refs.iter().copied())
            .chain(codec::references(
                &self.package().functions[id.index()].descriptors,
            ))
    }

    /// Logical instructions and local descriptors in the requested function.
    pub fn function_counts(&self, id: FunctionId) -> (usize, usize) {
        if let Some(dir) = &self.0.external {
            let b = &dir.blocks[id.index()];
            (b.instructions as usize, b.descriptors as usize)
        } else {
            let f = &self.package().functions[id.index()];
            (f.code.len(), f.descriptors.len())
        }
    }

    /// Inspect one verified function, reading its block only when the package is paged.
    pub fn inspect_function<T>(
        &self,
        id: FunctionId,
        visit: impl FnOnce(&CompactCode, &[Descriptor]) -> io::Result<T>,
    ) -> io::Result<T> {
        let f = self
            .package()
            .functions
            .get(id.index())
            .ok_or_else(|| io::Error::other("unknown function"))?;
        if !self.is_paged() || matches!(f.kind, FunctionKind::Native(_)) {
            return visit(&f.code, &f.descriptors);
        }
        let limit = self.0.limits.max_allocation_bytes;
        let bytes = self.function_bytes(id, limit)?;
        let (code, descriptors, _) = self
            .decode_function(id, &bytes, limit)
            .map_err(io::Error::other)?;
        visit(&code, &descriptors)
    }

    pub(crate) fn function_bytes(&self, id: FunctionId, limit: usize) -> io::Result<Vec<u8>> {
        let dir = self.0.external.as_ref().unwrap();
        let b = &dir.blocks[id.index()];
        if b.raw as usize > limit {
            return Err(io::Error::other("function exceeds cache limit"));
        }
        (dir.read)(b.offset, b.stored as usize)
    }

    pub(crate) fn decode_function(
        &self,
        id: FunctionId,
        data: &[u8],
        limit: usize,
    ) -> Result<(CompactCode, Vec<Descriptor>, usize), Error> {
        let dir = self.0.external.as_ref().unwrap();
        let p = self.package();
        let mut f = p.functions[id.index()].clone();
        let limits = Limits {
            max_allocation_bytes: limit.min(self.0.limits.max_allocation_bytes),
            ..self.0.limits
        };
        let (code, descriptors, bytes) =
            dir.blocks[id.index()].decode(data, dir.counts, &f, limits)?;
        f.code = code;
        f.descriptors = descriptors;
        let mut budget = Budget::new(self.0.limits, bytes);
        let mut uses = InstructionUses {
            opcodes: Vec::new(),
            seen: [false; 256],
            members: vec![0; p.symbols.len().div_ceil(32)],
            writes_linked_globals: false,
        };
        let mode = self.parameter_mode(id);
        let verified = functions::validate_body(p, id.index(), &f, &mut uses, &mut budget, mode)?;
        check(
            mode == verified && (!uses.writes_linked_globals || self.writes_linked_globals()),
            ErrorKind::Signature,
            "function summary",
        )?;
        for used in self.opcode_uses() {
            uses.seen[used.opcode as usize] = false;
        }
        check(
            !uses.seen.contains(&true),
            ErrorKind::Opcode,
            "undeclared function opcode",
        )?;
        for symbol in self.member_symbols() {
            uses.members[symbol.index() / 32] &= !(1 << (symbol.index() % 32));
        }
        check(
            uses.members.iter().all(|&bits| bits == 0),
            ErrorKind::Index,
            "undeclared member",
        )?;
        Ok((f.code, f.descriptors, bytes))
    }
}
