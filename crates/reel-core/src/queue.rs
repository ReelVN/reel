use crate::{
    budget::QueueLimits,
    identity::Priority,
    io::ReadDeadline,
    result::{RejectCode, RejectReason, Rejected},
};
use std::{cmp::Reverse, collections::VecDeque};

/// Occupancy includes work in flight and results awaiting delivery.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QueueUsage {
    pub requests: u32,
    pub bytes: u64,
    pub pending: usize,
    pub completed: usize,
}

/// Result of one bounded step of asynchronous work.
pub enum Step<R, E> {
    /// Resume with this payload on the next dispatch.
    Continue(R),
    /// Deliver this terminal to the requesting consumer.
    Complete(E),
}

struct Job<R, E> {
    id: u64,
    priority: Priority,
    deadline: Option<ReadDeadline>,
    bytes: u64,
    step: Option<Step<R, E>>,
}

/// One bounded queue holds each request from admission through delivery.
pub struct Queue<R, E> {
    limits: QueueLimits,
    ordinary: usize,
    jobs: VecDeque<Job<R, E>>,
    bytes: u64,
}

impl<R, E> Queue<R, E> {
    /// Leave at least one ordinary place when reserving capacity for streaming.
    pub fn new(limits: QueueLimits, realtime: u32) -> Self {
        let ordinary = limits.max_requests - realtime.min(limits.max_requests.saturating_sub(1));
        Self {
            limits,
            ordinary: ordinary as usize,
            jobs: VecDeque::new(),
            bytes: 0,
        }
    }

    /// Admit a unique service ID or return its unchanged payload.
    pub fn accept<T>(
        &mut self,
        id: u64,
        request: T,
        bytes: u64,
        priority: Priority,
        deadline: Option<ReadDeadline>,
        prepare: impl FnOnce(T) -> R,
    ) -> Result<(), Rejected<T>> {
        let ordinary = |p| p != Priority::Realtime;
        let queued = self.jobs.iter().filter(|job| ordinary(job.priority));
        let reason = if self.limits.max_requests == 0 {
            RejectReason::new(RejectCode::Unsupported, "queue is disabled")
        } else if bytes > self.limits.max_bytes {
            RejectReason::invalid("request exceeds queue byte limit")
        } else if self.jobs.len() == self.limits.max_requests as usize
            || bytes > self.limits.max_bytes - self.bytes
            || ordinary(priority)
                && self.jobs.len() >= self.ordinary
                && queued.count() >= self.ordinary
        {
            RejectReason::new(RejectCode::Busy, "request queue full")
        } else {
            self.jobs.push_back(Job {
                id,
                priority,
                deadline,
                bytes,
                step: Some(Step::Continue(prepare(request))),
            });
            self.bytes += bytes;
            return Ok(());
        };
        Err(Rejected { request, reason })
    }

    /// Start a specific pending request for cancellation or dispatch by priority, deadline, then FIFO.
    pub fn pop(&mut self, id: Option<u64>) -> Option<(u64, R)> {
        self.pop_if(|key, _| id.is_none_or(|id| id == key))
    }

    /// Dispatch the highest priority job this worker can run. Other pending
    /// jobs retain their reservations, deadlines and ordering.
    pub fn pop_if(&mut self, eligible: impl Fn(u64, &R) -> bool) -> Option<(u64, R)> {
        let job = self
            .jobs
            .iter_mut()
            .filter(|j| matches!(&j.step, Some(Step::Continue(r)) if eligible(j.id, r)))
            .min_by_key(|j| {
                let due = j.deadline.as_ref().and_then(ReadDeadline::get);
                (Reverse(j.priority), due.is_none(), due)
            })?;
        let Step::Continue(request) = job.step.take()? else {
            unreachable!()
        };
        Some((job.id, request))
    }

    /// Queue another step or release a request whose consumer closed.
    pub fn settle(&mut self, id: u64, step: Option<Step<R, E>>) {
        let index = self.jobs.iter().position(|j| j.id == id).unwrap();
        let mut job = self.jobs.remove(index).unwrap();
        if let Some(next) = step {
            if matches!(next, Step::Complete(_)) {
                job.deadline = None;
            }
            job.step = Some(next);
            self.jobs.push_back(job);
        } else {
            self.bytes -= job.bytes;
        }
    }

    /// Release the first completed result belonging to this consumer.
    pub fn take_finished(&mut self, owns: impl Fn(&E) -> bool) -> Option<E> {
        let index = self
            .jobs
            .iter()
            .position(|j| matches!(&j.step, Some(Step::Complete(e)) if owns(e)))?;
        let job = self.jobs.remove(index)?;
        self.bytes -= job.bytes;
        let Step::Complete(event) = job.step? else {
            unreachable!()
        };
        Some(event)
    }

    /// Current request and terminal counts.
    pub fn usage(&self) -> QueueUsage {
        let mut usage = QueueUsage::default();
        usage.bytes = self.bytes;
        for job in &self.jobs {
            usage.requests += 1;
            match job.step {
                Some(Step::Continue(_)) => usage.pending += 1,
                Some(Step::Complete(_)) => usage.completed += 1,
                None => {}
            }
        }
        usage
    }
}
