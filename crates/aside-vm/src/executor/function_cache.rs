//! Only the dispatcher can admit a body. Script steps borrow it until dispatch.
use super::*;

struct Entry {
    code: CompactCode,
    descriptors: Vec<Descriptor>,
    bytes: u64,
    touched: u64,
    pinned: bool,
}

pub(super) struct FunctionCache {
    program: Rc<CodeLease>,
    slots: Vec<Option<Box<Entry>>>,
    limit: u64,
    clock: u64,
    pub charge: Reservation,
    pub loads: u64,
    pub evictions: u64,
}

impl FunctionCache {
    pub fn new(
        program: Rc<CodeLease>,
        usage: &HeapBudgetUsage,
        limit: usize,
    ) -> Result<Self, VmError> {
        let count = if program.is_paged() {
            program.package().functions.len()
        } else {
            0
        };
        let bytes = count * size_of::<Option<Box<Entry>>>();
        if bytes > limit {
            return Err(VmError::Limit);
        }
        let charge = usage.reserve(bytes as u64)?;
        Ok(Self {
            program,
            slots: std::iter::repeat_with(|| None).take(count).collect(),
            limit: limit as u64,
            clock: 0,
            charge,
            loads: 0,
            evictions: 0,
        })
    }

    #[inline]
    pub fn paged(&self) -> bool {
        !self.slots.is_empty()
    }

    #[inline]
    pub fn code(&self, index: usize) -> &CompactCode {
        if self.paged() {
            &self.slots[index].as_ref().unwrap().code
        } else {
            &self.program.package().functions[index].code
        }
    }

    #[inline]
    pub fn descriptors(&self, index: usize) -> &[Descriptor] {
        if self.paged() {
            &self.slots[index].as_ref().unwrap().descriptors
        } else {
            &self.program.package().functions[index].descriptors
        }
    }

    #[inline]
    pub fn select(
        &mut self,
        id: FunctionId,
        active: &TaskState,
        tasks: &[Option<TaskState>],
    ) -> Result<(), VmError> {
        self.clock += 1;
        if let Some(entry) = &mut self.slots[id.index()] {
            entry.touched = self.clock;
            return Ok(());
        }
        self.load(id, active, tasks)
    }

    #[cold]
    fn load(
        &mut self,
        id: FunctionId,
        active: &TaskState,
        tasks: &[Option<TaskState>],
    ) -> Result<(), VmError> {
        let limit = self.limit as usize;
        let data = self
            .program
            .function_bytes(id, limit)
            .map_err(VmError::Source)?;
        let (code, descriptors, payload) = self.program.decode_function(id, &data, limit)?;
        let bytes = (size_of::<Entry>() + payload) as u64;
        let available = self
            .limit
            .min(self.charge.bytes() + self.charge.usage.remaining_bytes());
        if self.charge.bytes() + bytes > available {
            for slot in self.slots.iter_mut().flatten() {
                slot.pinned = false;
            }
            // Sleeping tasks may still need caller descriptors to bind arguments.
            for task in std::iter::once(active).chain(tasks.iter().flatten()) {
                for frame in &task.frames.data {
                    if let Frame::Script(s) = frame
                        && let Some(entry) = &mut self.slots[s.code.function.index()]
                    {
                        entry.pinned = true;
                    }
                }
            }
            while self.charge.bytes() + bytes > available {
                let victim = self
                    .slots
                    .iter_mut()
                    .filter(|s| s.as_ref().is_some_and(|e| !e.pinned))
                    .min_by_key(|s| s.as_ref().unwrap().touched)
                    .ok_or(VmError::Limit)?;
                self.charge
                    .resize(self.charge.bytes() - victim.take().unwrap().bytes)?;
                self.evictions += 1;
            }
        }
        self.charge.resize(self.charge.bytes() + bytes)?;
        self.slots[id.index()] = Some(Box::new(Entry {
            code,
            descriptors,
            bytes,
            touched: self.clock,
            pinned: false,
        }));
        self.loads += 1;
        Ok(())
    }
}
