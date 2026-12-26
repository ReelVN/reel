use super::{Error, ErrorKind, budget::Budget};
use aside_vm::bytecode::{MAX_REGISTERS, Opcode, OperandKind, Reg, RegWindow};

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

    pub fn dead_slots(&self) -> [bool; MAX_REGISTERS as usize] {
        self.slots.map(|s| s != Slot::Live)
    }
}
