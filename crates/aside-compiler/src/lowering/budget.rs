use super::{Error, ErrorKind, Limits, Stats, bc};
use crate::{TextRange, TextSize};
use std::mem::size_of;

#[derive(Debug)]
pub(crate) struct Budget {
    pub limits: Limits,
    pub stats: Stats,
    pub span: TextRange,
    pub source: Option<aside_vm::bytecode::SourceId>,
}
impl Budget {
    pub fn new(mut limits: Limits) -> Self {
        limits.max_registers = limits.max_registers.min(bc::MAX_REGISTERS);
        Self {
            limits,
            stats: Stats::default(),
            span: TextRange::empty(TextSize::from(0)),
            source: None,
        }
    }
    pub fn error(&self, kind: ErrorKind, detail: impl Into<String>) -> Box<Error> {
        Box::new(Error {
            kind,
            span: self.span,
            detail: detail.into(),
            stats: self.stats,
        })
    }
    pub(super) fn verify(
        &self,
        package: bc::BytecodePackage,
        mut limits: bc::Limits,
        metadata_bytes: usize,
    ) -> Result<bc::VerifiedProgram, Box<Error>> {
        let package_limit = limits.max_allocation_bytes;
        // The verifier counts the inline package. Lowering counts only its heap
        // allocations, and must also leave room for the retained source metadata.
        let available = self
            .limits
            .max_capacity_bytes
            .saturating_sub(metadata_bytes)
            .saturating_add(size_of::<bc::BytecodePackage>());
        limits.max_allocation_bytes = available.min(package_limit);
        bc::verify(package, limits).map_err(|cause| {
            let kind = if cause.allocation_limit_exceeded && available < package_limit {
                ErrorKind::Limit
            } else {
                ErrorKind::Bytecode
            };
            let mut error = self.error(kind, cause.to_string());
            if let Some(source) = cause.source {
                error.span = TextRange::new(source.start.into(), source.end.into());
            }
            error
        })
    }
    pub(super) fn verified_stats(
        &mut self,
        program: &bc::VerifiedProgram,
        metadata_bytes: usize,
    ) -> Result<Stats, Box<Error>> {
        let stats = program.stats();
        // Scratch overlaps the verifier's derived metadata, then goes away.
        let retained =
            stats.owned_capacity_bytes - size_of::<bc::BytecodePackage>() + metadata_bytes;
        let peak = retained + stats.validation_scratch_peak;
        self.capacity(peak.saturating_sub(self.stats.capacity_bytes))?;
        self.stats.capacity_bytes = retained;
        Ok(self.stats)
    }
    pub fn work(&mut self, n: u64) -> Result<(), Box<Error>> {
        let next = self
            .stats
            .work_units
            .checked_add(n)
            .filter(|&n| n <= self.limits.max_work)
            .ok_or_else(|| self.error(ErrorKind::Limit, "lowering work budget exceeded"))?;
        self.stats.work_units = next;
        Ok(())
    }
    pub fn record(&mut self) -> Result<(), Box<Error>> {
        if self.stats.records >= self.limits.max_records.min(u32::MAX as usize) {
            return Err(self.error(ErrorKind::Limit, "lowering record budget exceeded"));
        }
        self.stats.records += 1;
        self.work(1)
    }
    pub fn capacity(&mut self, bytes: usize) -> Result<(), Box<Error>> {
        let next = self
            .stats
            .capacity_bytes
            .checked_add(bytes)
            .filter(|&n| n <= self.limits.max_capacity_bytes)
            .ok_or_else(|| self.error(ErrorKind::Limit, "lowering capacity budget exceeded"))?;
        self.stats.capacity_bytes = next;
        self.stats.capacity_peak_bytes = self.stats.capacity_peak_bytes.max(next);
        Ok(())
    }
    pub fn release_bytes(&mut self, bytes: usize) {
        self.stats.capacity_bytes -= bytes;
    }
    /// Charge the complete replacement allocation while the old allocation still
    /// exists. try_reserve_exact may realloc in place; the peak is conservative.
    pub fn reserve<T>(&mut self, v: &mut Vec<T>, additional: usize) -> Result<(), Box<Error>> {
        let needed = v
            .len()
            .checked_add(additional)
            .ok_or_else(|| self.error(ErrorKind::Limit, "vector length overflow"))?;
        if needed <= v.capacity() {
            return Ok(());
        }
        let desired = needed.checked_next_power_of_two().unwrap_or(needed);
        let new_bytes = desired
            .checked_mul(size_of::<T>())
            .ok_or_else(|| self.error(ErrorKind::Limit, "vector capacity overflow"))?;
        self.work(desired as u64)?;
        self.capacity(new_bytes)?;
        let old = v.capacity() * size_of::<T>();
        v.try_reserve_exact(desired - v.len())
            .map_err(|_| self.error(ErrorKind::Allocation, "lowering vector reservation failed"))?;
        let actual = v.capacity() * size_of::<T>();
        if actual > new_bytes {
            self.capacity(actual - new_bytes)?;
        } else {
            self.release_bytes(new_bytes - actual);
        }
        self.release_bytes(old);
        Ok(())
    }
    pub fn push<T>(&mut self, v: &mut Vec<T>, value: T) -> Result<(), Box<Error>> {
        self.record()?;
        self.reserve(v, 1)?;
        v.push(value);
        Ok(())
    }
    pub fn filled<T: Clone>(&mut self, len: usize, value: T) -> Result<Vec<T>, Box<Error>> {
        self.work(len as u64)?;
        let mut v = Vec::new();
        self.reserve(&mut v, len)?;
        v.resize(len, value);
        Ok(v)
    }
    pub fn release<T>(&mut self, v: Vec<T>) {
        self.release_bytes(v.capacity() * size_of::<T>());
    }
    pub fn string(&mut self, text: &str) -> Result<String, Box<Error>> {
        self.work(text.len() as u64)?;
        self.capacity(text.len())?;
        let mut value = String::new();
        value
            .try_reserve_exact(text.len())
            .map_err(|_| self.error(ErrorKind::Allocation, "lowering string reservation failed"))?;
        self.capacity(value.capacity() - text.len())?;
        value.push_str(text);
        Ok(value)
    }
    pub fn compare(&mut self, a: &str, b: &str) -> Result<std::cmp::Ordering, Box<Error>> {
        self.work(1 + a.len().min(b.len()) as u64)?;
        Ok(a.cmp(b))
    }
}
