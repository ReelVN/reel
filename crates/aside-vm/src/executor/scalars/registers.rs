//! Register window access for bounded scalar execution.
use super::*;

pub(super) struct Registers<'a>(pub(super) RegisterWindow<'a>);

impl Registers<'_> {
    #[cfg(any(test, feature = "vm-validation-oracle"))]
    pub(super) fn write_suffix(
        &mut self,
        destination: u32,
        value: Value,
        clears: &[u32],
        dead: bool,
        admit: impl FnOnce(),
    ) -> Result<(), HeapError> {
        self.0.write_suffix(destination, value, clears, dead, admit)
    }
    pub(super) fn heap_read(&self) -> &Heap {
        self.0.heap_read()
    }
    pub(super) fn cell_initialize(&mut self, cell: Value, value: Value) -> Result<(), HeapError> {
        self.0.cell_initialize(cell, value)
    }
    pub(super) fn cell_write(&mut self, cell: Value, value: Value) -> Result<(), HeapError> {
        self.0.cell_write(cell, value)
    }
    pub(super) fn observed_cell_value(&mut self, cell: Value) -> Result<Option<Value>, HeapError> {
        self.0.observed_cell_value(cell)
    }
    pub(super) fn environment(
        &self,
        environment: &crate::frame_slots::EnvironmentWindow<'_>,
        index: u32,
    ) -> Result<Value, HeapError> {
        self.0.read_environment(environment, index)
    }
    pub(super) fn peek(&self, register: u32) -> Result<Value, HeapError> {
        self.0.peek(register)
    }
    pub(super) fn count_peek_read(&self) {
        self.0.count_peek_read()
    }
    pub(super) fn count_peek_pair(&self) {
        self.0.count_peek_pair()
    }
    pub(super) fn read(&self, register: u32) -> Result<Value, HeapError> {
        self.0.read(register)
    }
    pub(super) fn read_pair(&self, first: u32, second: u32) -> Result<(Value, Value), HeapError> {
        self.0.read_pair(first, second)
    }
    pub(super) fn cell_read(&self, value: Value) -> Result<Value, HeapError> {
        self.0.cell_read(value)
    }
    pub(super) fn write(&mut self, register: u32, value: Value) -> Result<(), HeapError> {
        self.0.write(register, value)
    }
    pub(super) fn clear<const N: usize>(&mut self, registers: [u32; N]) -> Result<(), HeapError> {
        self.0.clear(registers)
    }
}
