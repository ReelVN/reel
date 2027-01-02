use super::{Error, ErrorKind, budget::Budget};
use crate::hir as h;
use aside_vm::bytecode::{MAX_REGISTERS, Opcode, OperandKind, Reg, RegWindow};

pub(crate) struct LocalSlots {
    pub pinned: u32,
    pub slots: Vec<Reg>,
    pub reused: [bool; MAX_REGISTERS as usize],
}

/// Assign local register slots using the lexical scope tree so disjoint sibling
/// scopes reuse registers while every nested scope stays strictly above all
/// enclosing scopes (preserving open-upvalue stack order).
pub(crate) fn assign_local_slots(
    prefix: u32,
    owner: Option<h::FunctionId>,
    owned: &[h::SymbolId],
    m: &h::AnalyzedModule,
    b: &mut Budget,
) -> Result<LocalSlots, Box<Error>> {
    let mut has_super = false;
    let mut body_count = 0usize;
    let mut scopes = Vec::new();
    b.work(owned.len() as u64)?;
    for &sym in owned {
        let symbol = &m.symbols()[sym.0 as usize];
        if !is_body_binding(symbol) {
            continue;
        }
        body_count += 1;
        if symbol.kind == h::SymbolKind::Super {
            has_super = true;
        } else {
            b.push(&mut scopes, symbol.scope)?;
        }
    }
    let root_base = prefix
        .checked_add(u32::from(has_super))
        .ok_or_else(|| b.error(ErrorKind::Limit, "fixed register slot count overflow"))?;

    b.work(scopes.len() as u64 * (usize::BITS as u64))?;
    scopes.sort_unstable();
    let mut scope_counts: Vec<(h::ScopeId, u32)> = Vec::new();
    for &scope in &scopes {
        if let Some(last) = scope_counts.last_mut()
            && last.0 == scope
        {
            last.1 += 1;
        } else {
            b.push(&mut scope_counts, (scope, 1))?;
        }
    }
    b.release(scopes);

    let mut scope_next: Vec<(h::ScopeId, u32)> = Vec::new();
    b.reserve(&mut scope_next, scope_counts.len())?;
    for &(scope, _) in &scope_counts {
        let mut base = root_base;
        let mut parent = m.scopes()[scope.0 as usize].parent;
        while let Some(anc) = parent {
            b.work(1)?;
            let anc_scope = &m.scopes()[anc.0 as usize];
            if anc_scope.owner != owner {
                break;
            }
            if let Ok(idx) = scope_counts.binary_search_by_key(&anc, |&(s, _)| s) {
                base = base.saturating_add(scope_counts[idx].1);
            }
            parent = anc_scope.parent;
        }
        scope_next.push((scope, base));
    }

    let mut pinned = root_base;
    let mut slots = Vec::new();
    b.reserve(&mut slots, body_count)?;
    let mut uses = [0u8; MAX_REGISTERS as usize];
    b.work(owned.len() as u64)?;
    for &sym in owned {
        let symbol = &m.symbols()[sym.0 as usize];
        if !is_body_binding(symbol) {
            continue;
        }
        b.span = symbol.declaration;
        let reg = if symbol.kind == h::SymbolKind::Super {
            prefix
        } else {
            let idx = scope_next
                .binary_search_by_key(&symbol.scope, |&(s, _)| s)
                .expect("counted body binding scope");
            let reg = scope_next[idx].1;
            scope_next[idx].1 = reg.saturating_add(1);
            reg
        };
        if reg >= b.limits.max_registers {
            b.release(scope_counts);
            b.release(scope_next);
            b.release(slots);
            return Err(b.error(
                ErrorKind::Limit,
                format!(
                    "parameters and locals need at least {} registers (limit {}). \
                     Group related data in a table or split the function",
                    reg + 1,
                    b.limits.max_registers,
                ),
            ));
        }
        pinned = pinned.max(reg + 1);
        uses[reg as usize] = uses[reg as usize].saturating_add(1);
        slots.push(Reg(reg as u8));
    }
    b.release(scope_counts);
    b.release(scope_next);

    Ok(LocalSlots {
        pinned,
        slots,
        reused: uses.map(|count| count > 1),
    })
}

pub(super) fn is_body_binding(symbol: &h::Symbol) -> bool {
    symbol.kind == h::SymbolKind::Super
        || !matches!(
            symbol.initialization,
            h::Initialization::Parameter | h::Initialization::External
        )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Slot {
    Free,
    Reserved,
    Live,
}

/// A call window is reserved before its arguments are evaluated. Slots
/// waiting for a value do not keep a previous iteration's arguments alive.
#[derive(Debug)]
pub(crate) struct Registers {
    pub high: u32,
    pinned: u32,
    slots: [Slot; MAX_REGISTERS as usize],
}

impl Registers {
    pub fn new(pinned: u32, b: &Budget) -> Result<Self, Box<Error>> {
        if pinned > b.limits.max_registers {
            return Err(b.error(
                ErrorKind::Limit,
                format!(
                    "parameters and locals need at least {pinned} registers (limit {}). \
                     Group related data in a table or split the function",
                    b.limits.max_registers,
                ),
            ));
        }
        let mut slots = [Slot::Free; MAX_REGISTERS as usize];
        slots[..pinned as usize].fill(Slot::Live);
        Ok(Self {
            high: pinned,
            pinned,
            slots,
        })
    }

    pub fn get(&mut self, len: u32, b: &mut Budget) -> Result<RegWindow, Box<Error>> {
        let mut start = self.pinned;
        for i in self.pinned..self.high {
            if i - start == len {
                break;
            }
            if self.slots[i as usize] != Slot::Free {
                start = i + 1;
            }
        }
        b.work((start - self.pinned + 1) as u64)?;
        if len > b.limits.max_registers - start {
            return Err(b.error(
                ErrorKind::Limit,
                format!(
                    "expression needs {len} consecutive temporary registers at slot {start} \
                     (limit {}, {} reserved for parameters and locals). \
                     Split the expression or reduce local bindings",
                    b.limits.max_registers, self.pinned,
                ),
            ));
        }
        let end = start + len;
        self.high = self.high.max(end);
        self.slots[start as usize..end as usize].fill(Slot::Reserved);
        Ok(RegWindow {
            start: Reg(start as u8),
            len,
        })
    }

    pub fn temp(&mut self, b: &mut Budget) -> Result<Reg, Box<Error>> {
        Ok(self.get(1, b)?.start)
    }

    pub fn release(&mut self, window: RegWindow) {
        let start = window.start.index();
        let slots = &mut self.slots[start..start + window.len as usize];
        debug_assert!(start >= self.pinned as usize && !slots.contains(&Slot::Free));
        slots.fill(Slot::Free);
    }

    pub fn written(&mut self, op: Opcode, a: u32, c: u32) {
        if op == Opcode::ForRangeInit {
            self.slots[a as usize..a as usize + 4].fill(Slot::Live);
        } else if op.spec().operands[0] == OperandKind::WriteReg {
            let dst = &mut self.slots[a as usize];
            if *dst == Slot::Reserved {
                *dst = Slot::Live;
            }
        }
        if matches!(op, Opcode::IterAdvance | Opcode::PatternField) {
            self.slots[c as usize] = Slot::Live;
        }
    }

    pub fn is_temp(&self, reg: Reg) -> bool {
        reg.index() >= self.pinned as usize
    }

    pub fn dead_slots(&self) -> [bool; MAX_REGISTERS as usize] {
        self.slots.map(|s| s != Slot::Live)
    }
}
