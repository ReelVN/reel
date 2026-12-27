//! Bounded, non-owning positions for named member lookups. A hint never owns a
//! value. A full object generation and structural version can reuse a proven
//! key position or an absent member at the dictionary's length. Absence requires the
//! same receiver and structure; other receivers validate existing key positions.
//! Instance members use the full class identity, symbol and layout version.
//! Neither table roots objects or changes the work charged for class access.
use super::*;
use std::cell::Cell;
// Mix the object index with the site so alternating shapes can coexist.
// The complete generational identity is still part of every hit.
#[inline]
pub(super) fn slot<const N: usize>(function: FunctionId, pc: Pc, identity: u64) -> usize {
    let site = function.0.wrapping_mul(0x9e37_79b9) ^ pc.0.wrapping_mul(0x85eb_ca6b);
    (site ^ (identity as u32).wrapping_mul(0xc2b2_ae35)) as usize & (N - 1)
}

const SLOTS: usize = 256;
const CLASS_IC_SLOTS: usize = 256;
pub(super) const MAX_KEY_BYTES: usize = 64;

// All reads of a given instance member share the same layout, including
// calls from different functions. The receiver and field value are never cached.
#[derive(Clone, Copy)]
pub(super) enum Binding {
    Field {
        offset: u32,
        contract: (bool, BuiltinType, Option<TypeId>),
    },
    Method {
        closure: Value,
        owner: Value,
    },
}

#[derive(Clone, Copy)]
struct Member {
    class: u64,
    version: u64,
    name: SymbolId,
    binding: Binding,
    work: u32,
}

pub(super) struct ClassMembers {
    entries: Box<[Cell<Option<Member>>]>,
}
impl Default for ClassMembers {
    fn default() -> Self {
        Self {
            entries: std::iter::repeat_with(|| Cell::new(None))
                .take(CLASS_IC_SLOTS)
                .collect(),
        }
    }
}
impl ClassMembers {
    pub(super) const BYTES: usize = CLASS_IC_SLOTS * size_of::<Cell<Option<Member>>>();
    #[inline]
    fn slot(&self, class: u64, name: SymbolId) -> &Cell<Option<Member>> {
        let hash = (class as u32).wrapping_mul(0x9e37_79b9) ^ name.0.wrapping_mul(0x85eb_ca6b);
        &self.entries[(hash as usize) & (CLASS_IC_SLOTS - 1)]
    }

    #[inline]
    pub(super) fn get(&self, class: u64, version: u64, name: SymbolId) -> Option<(Binding, u64)> {
        let entry = self.slot(class, name).get()?;
        (entry.class == class && entry.version == version && entry.name == name)
            .then_some((entry.binding, u64::from(entry.work)))
    }

    #[inline]
    pub(super) fn remember(
        &self,
        class: u64,
        version: u64,
        name: SymbolId,
        binding: Binding,
        work: u64,
    ) {
        self.slot(class, name).set(Some(Member {
            class,
            version,
            name,
            binding,
            work: work as u32,
        }));
    }
}

#[derive(Clone, Copy)]
struct Hint {
    function: u32,
    pc: u32,
    entry: u32,
    dict: u64,
    version: u64,
}

pub(super) struct MemberHints {
    entries: [Cell<Hint>; SLOTS],
}

impl Default for MemberHints {
    fn default() -> Self {
        Self {
            entries: std::array::from_fn(|_| {
                Cell::new(Hint {
                    function: u32::MAX,
                    pc: 0,
                    entry: 0,
                    dict: 0,
                    version: 0,
                })
            }),
        }
    }
}

impl MemberHints {
    pub(super) fn get(
        &self,
        function: FunctionId,
        pc: Pc,
        dict: Value,
        version: u64,
    ) -> Option<(u32, bool)> {
        let identity = dict.object_key()?;
        let hint = self.entries[slot::<SLOTS>(function, pc, identity)].get();
        let trusted = hint.dict == identity && hint.version == version;
        (hint.function == function.0 && hint.pc == pc.0).then_some((hint.entry, trusted))
    }

    pub(super) fn remember(
        &self,
        function: FunctionId,
        pc: Pc,
        entry: u32,
        dict: Value,
        version: u64,
    ) {
        let identity = dict.object_key().unwrap();
        self.entries[slot::<SLOTS>(function, pc, identity)].set(Hint {
            function: function.0,
            pc: pc.0,
            entry,
            dict: identity,
            version,
        });
    }
}

impl Vm {
    pub(super) fn member_hint_matches(
        &self,
        dict: Value,
        entry: u32,
        symbol: SymbolId,
    ) -> Result<bool, VmError> {
        let name = self.program.package().symbols[symbol.index()].as_bytes();
        let key = self.heap.dict_key(dict, entry)?;
        if key.tag() != ValueTag::Object {
            return Ok(false);
        }
        let info = self.heap.info(key)?;
        if info.kind != ObjectKind::String || info.len as usize != name.len() {
            return Ok(false);
        }
        let mut bytes = [0; MAX_KEY_BYTES];
        self.heap.read_bytes(key, 0, &mut bytes[..name.len()])?;
        Ok(&bytes[..name.len()] == name)
    }
}

// This fixed storage is included by Vm's existing control-size reservation.
const _: () = assert!(SLOTS.is_power_of_two() && CLASS_IC_SLOTS.is_power_of_two());
const _: () = assert!(std::mem::size_of::<[Cell<Hint>; SLOTS]>() == 8_192);
