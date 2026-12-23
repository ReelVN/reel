//! Requests and events for the bounded cooperative copy and verification fixture.
use crate::{
    budget::{BudgetTicket, OwnedBytes},
    clock::MonoTime,
    identity::{Priority, Scope, WorkId},
    result::Terminal,
};

/// The operation performed by a cooperative test job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkOperation {
    Encode,
    Verify,
}

/// Registration selects both stable operation identity and its input format version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkKind {
    pub name: String,
    pub version: u32,
    pub operation: WorkOperation,
}

/// Output, scratch and completion reservations paid before submission.
#[derive(Debug)]
pub struct WorkReservations {
    pub output: BudgetTicket,
    pub temporary: BudgetTicket,
    pub completion: BudgetTicket,
}

/// A fixture request whose buffers are returned intact on rejection.
#[derive(Debug)]
pub struct WorkRequest {
    pub kind: WorkKind,
    pub input: std::sync::Arc<OwnedBytes>,
    pub scope: Scope,
    pub priority: Priority,
    pub reservations: WorkReservations,
}

/// Maximum units and input bytes for one cooperative turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkBudget {
    pub max_units: u32,
    pub max_bytes: u64,
    pub deadline: Option<MonoTime>,
}

/// Work completed in a single turn and whether a continuation is due.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WorkProgress {
    pub units: u32,
    /// Logical input bytes handled this slice, counted once despite scratch/output
    /// copies. Maximum output and temporary residency are reserved separately.
    pub bytes: u64,
    pub has_work: bool,
}

/// Category of a terminal fixture failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkErrorCode {
    InvalidInput,
    OutOfMemory,
    OperationFailed,
}

/// Failure returned with its original request identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkError {
    pub code: WorkErrorCode,
    pub message: String,
}

/// One terminal result that owns its reserved slot until drained.
#[derive(Debug)]
pub struct WorkEvent {
    pub id: WorkId,
    pub scope: Scope,
    pub result: Terminal<OwnedBytes, WorkError>,
    pub completion: BudgetTicket,
}
