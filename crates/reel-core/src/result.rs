//! Rejection never transfers ownership; acceptance owes exactly one terminal event.

/// The caller decides whether a rejection can be resolved by the service it uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RejectCode {
    /// Capacity is exhausted. A queue can admit the request after capacity returns.
    Busy,
    /// The operation or queue is disabled or unsupported.
    Unsupported,
    /// The request violates a fixed constraint, including a queue's byte ceiling.
    InvalidRequest,
    /// The service cannot run. Only an explicit recovery path permits another attempt.
    Unavailable,
    /// Storage for the operation could not be allocated.
    OutOfMemory,
    /// The service encountered a fault while admitting the request.
    ServiceFault,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RejectReason {
    pub code: RejectCode,
    pub message: String,
}

impl RejectReason {
    /// Describe a request that cannot be admitted even after capacity returns.
    pub fn invalid(message: impl Into<String>) -> Self {
        Self::new(RejectCode::InvalidRequest, message)
    }

    pub fn new(code: RejectCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug)]
pub struct Rejected<T> {
    pub request: T,
    pub reason: RejectReason,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Terminal<T, E> {
    Completed(T),
    Cancelled,
    Failed(E),
}
